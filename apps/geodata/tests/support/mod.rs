// Each test binary compiles this module separately, so a helper one suite does not use is
// dead code in that binary and alive in the other. Allowing it here is more honest than
// trimming the shared harness to whatever the smaller suite happens to need.
#![allow(dead_code)]

//! Shared test scaffolding: a real router over a real PostGIS, with `core` and Silo stood in
//! for by two small servers on loopback.
//!
//! ## Why the two fakes
//!
//! `geodata` verifies tokens against `core`'s published keys and asks `core` for every
//! authorisation decision; it signs S3 requests with a credential. A test that mocked those
//! at the Rust call site would stop exercising the parts most likely to be wrong — the JWS
//! verification, the SigV4 canonicalisation, the multipart conversation. So the two fakes
//! speak HTTP:
//!
//!   * `FakeCore` publishes a JWKS, mints tokens with a key it holds, answers
//!     `/internal/token` and `/internal/authorize`, and serves `/v1/categories` and
//!     `/v1/programmes`.
//!   * `FakeS3` implements the four S3 calls the pipeline makes: create, upload a part,
//!     complete, read.
//!
//! Neither verifies the other's signatures. What that leaves uncovered — Silo checking a
//! SigV4 signature — is covered by `s3::sigv4`'s test against AWS's published example.
//!
//! ## It needs a database with PostGIS
//!
//! Set `GEODATA_TEST_DATABASE_URL` to a PostgreSQL that has `deploy/myota/db/shared/*.sql`
//! and `deploy/myota/db/geo/*.sql` applied. Without it the suite says why it was skipped and
//! passes, the same rule the ops suite follows.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use http_body_util::BodyExt as _;
use myota_geodata::config::Config;
use myota_geodata::http::{router, AppState};
use myota_geodata::worker::Worker;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt as _;
use uuid::Uuid;

/// A signed-in administrator's token and the account it belongs to.
pub struct Admin {
    pub account_id: Uuid,
    pub session_id: Uuid,
    pub token: String,
}

/// Everything a test needs to drive the service.
///
/// Holding `_serial` is what keeps the tests from truncating each other's rows: they share
/// one database, and cargo runs test functions in parallel by default. Serialising is the
/// honest alternative to a database per test, which a single PostGIS container cannot give.
pub struct Harness {
    pub app: Router,
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub core: FakeCore,
    pub s3: FakeS3,
    _serial: tokio::sync::OwnedMutexGuard<()>,
}

/// One lock for every harness in the binary.
static SERIAL: std::sync::OnceLock<Arc<tokio::sync::Mutex<()>>> = std::sync::OnceLock::new();

fn serial() -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(SERIAL.get_or_init(|| Arc::new(tokio::sync::Mutex::new(()))))
}

impl Harness {
    /// Builds the router over the test database, or `None` when there is none.
    pub async fn new() -> Option<Self> {
        let database_url = match std::env::var("GEODATA_TEST_DATABASE_URL") {
            Ok(url) if !url.trim().is_empty() => url,
            _ => {
                eprintln!(
                    "skipping: GEODATA_TEST_DATABASE_URL is not set, so the import flow was not \
                     exercised against a database"
                );
                return None;
            }
        };

        // Taken before anything is read or truncated: two tests sharing one database must
        // not interleave, and the guard lives as long as the harness.
        let guard = serial().lock_owned().await;

        // Handler and worker errors go through `tracing`; without a subscriber a failing
        // test says "500" and nothing else. `--nocapture` shows the reason.
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_test_writer()
            .try_init();

        let core = FakeCore::start().await;
        let s3 = FakeS3::start().await;

        let config = Arc::new(
            Config::from_lookup(|name| match name {
                "GEODATA_DATABASE_URL" => Some(database_url.clone()),
                "GEODATA_CORE_URL" => Some(core.url.clone()),
                "GEODATA_SERVICE_NAME" => Some("geodata".to_string()),
                "GEODATA_SERVICE_SECRET" => {
                    Some("test-service-secret-at-least-32-characters".to_string())
                }
                "GEODATA_TOKEN_ISSUER" => Some("myota-core".to_string()),
                "GEODATA_JWKS_TTL_SECONDS" => Some("60".to_string()),
                "GEODATA_S3_ENDPOINT" => Some(s3.url.clone()),
                "GEODATA_S3_SIGNING_ENDPOINT" => Some(s3.url.clone()),
                "GEODATA_S3_BUCKET_IMPORTS" => Some("myota-test-imports".to_string()),
                // Attachments (A18) go to their own bucket, as in the deployment.
                "GEODATA_S3_BUCKET_CONTENT" => Some("myota-test-content".to_string()),
                "GEODATA_S3_ACCESS_KEY" => Some("test-access-key".to_string()),
                "GEODATA_S3_SECRET_KEY" => Some("test-secret-key".to_string()),
                "GEODATA_S3_PRESIGN_TTL_SECONDS" => Some("900".to_string()),
                _ => None,
            })
            .expect("the test configuration is valid"),
        );

        let pool = myota_geodata::db::connect(&config.database_url)
            .await
            .expect("the test database is reachable");

        reset(&pool).await;

        let state = AppState::new(pool.clone(), Arc::clone(&config));
        let app = router(state);

        Some(Self {
            app,
            pool,
            config,
            core,
            s3,
            _serial: guard,
        })
    }

    /// A token for an administrator holding `geodata.import` and `geodata.review`.
    pub fn admin(&self) -> Admin {
        let account_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let token = self.core.token(
            account_id,
            session_id,
            "admin",
            &["geodata.import", "geodata.review"],
        );
        Admin {
            account_id,
            session_id,
            token,
        }
    }

    /// A participant token, which every administrator route must refuse.
    pub fn participant(&self) -> String {
        self.core
            .token(Uuid::new_v4(), Uuid::new_v4(), "participant", &[])
    }

    /// A worker over the same database and the same fakes.
    pub fn worker(&self) -> Worker {
        Worker::new(self.pool.clone(), Arc::clone(&self.config))
    }

    /// Sends a request with a bearer token.
    pub async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = match body {
            Some(value) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&value).expect("serialising the body"))
            }
            None => Body::empty(),
        };

        let response = self
            .app
            .clone()
            .oneshot(request.body(body).expect("building the request"))
            .await
            .expect("the router answers");

        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("reading the body")
            .to_bytes();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
        };
        (status, headers, json)
    }

    /// Sends a request and returns the body's **bytes**.
    ///
    /// `send` parses JSON, which is wrong for a vector tile: the bytes are the point, and a
    /// lossy UTF-8 round trip would compare two different corruptions and call them equal.
    pub async fn send_bytes(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::empty()).expect("building the request"))
            .await
            .expect("the router answers");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("reading the body")
            .to_bytes()
            .to_vec();
        (status, headers, bytes)
    }

    /// Sends a request with a raw body and an explicit content type.
    ///
    /// `send` builds a JSON body from a `Value`; this exists for the case a `Value` cannot
    /// express — an **empty** body with `Content-Type: application/json`, which is what
    /// `curl -X POST -H` sends and what an optional body must tolerate.
    pub async fn send_raw(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        content_type: Option<&str>,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = self
            .app
            .clone()
            .oneshot(
                request
                    .body(Body::from(body.to_vec()))
                    .expect("building the request"),
            )
            .await
            .expect("the router answers");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("reading the body")
            .to_bytes();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
        };
        (status, json)
    }

    /// Inserts a data source and returns its id.
    pub async fn source(&self, format: &str) -> Uuid {
        self.source_with_category(format, None).await
    }

    /// A source whose records default to `category`, which a format with no category field
    /// (KML, GPX, shapefile, PBF) needs for any candidate to be valid.
    pub async fn source_with_category(&self, format: &str, category: Option<&str>) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO source
                 (id, name, adapter, default_format, licence, attribution, default_category)
             VALUES ($1, $2, 'GOVERNMENT_GIS', $3, 'CC-BY-4.0', 'The test fixture', $4)",
        )
        .bind(id)
        .bind(format!("Source {id}"))
        .bind(format)
        .bind(category)
        .execute(&self.pool)
        .await
        .expect("inserting a source");
        id
    }

    /// The count of outbox rows of one type, for the "nothing was published" assertions.
    pub async fn outbox_count(&self, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM ops.outbox_event WHERE type = $1")
            .bind(event_type)
            .fetch_one(&self.pool)
            .await
            .expect("counting the outbox")
    }
}

/// Empties the tables a test writes, so tests can share one database.
async fn reset(pool: &PgPool) {
    sqlx::query(
        "TRUNCATE entity, entity_category, entity_provenance, entity_attachment, entity_review,
                  source, source_snapshot, import_run, import_candidate, import_error,
                  conflation_candidate, upload_session, upload_part, import_schedule,
                  geodata_audit_event
         CASCADE",
    )
    .execute(pool)
    .await
    .expect("truncating the catalogue");
    sqlx::query("TRUNCATE ops.job, ops.outbox_event, ops.dead_letter, ops.event_ack CASCADE")
        .execute(pool)
        .await
        .expect("truncating the ops tables");
}

// ── fake core ────────────────────────────────────────────────────────────────

/// A stand-in for `core`: keys, tokens, authorisation, the category catalogue.
pub struct FakeCore {
    /// The base URL.
    pub url: String,
    signing: SigningKey,
    /// Whether `/internal/authorize` says yes. A test flips it to check a refusal.
    pub allow: Arc<AtomicBool>,
    /// Scopes per account, for the tests that need a *narrowed* administrator. An account with
    /// no entry is allowed everything the global switch allows, which is what every test that
    /// mints a token with a random account id relies on.
    grants: Arc<Mutex<HashMap<Uuid, Vec<String>>>>,
    /// The programmes this stand-in knows, so `?programme=<slug>` resolves.
    programmes: Arc<Mutex<Vec<ProgrammeFixture>>>,
}

/// One programme, as `core` would serve it.
#[derive(Clone)]
pub struct ProgrammeFixture {
    /// Its slug, for `?programme=`.
    pub slug: String,
    /// Its id.
    pub id: Uuid,
    /// The category a new place arrives as.
    pub default_entity_type: Option<String>,
    /// The geometry types each accepted category allows here.
    pub geometry: Vec<(String, Vec<String>)>,
}

impl FakeCore {
    /// Serves on a loopback port until the process ends.
    pub async fn start() -> Self {
        let signing = SigningKey::from_bytes(&[7_u8; 32]);
        let allow = Arc::new(AtomicBool::new(true));

        let programmes = Arc::new(Mutex::new(Vec::new()));
        let grants = Arc::new(Mutex::new(HashMap::new()));
        let state = CoreState {
            signing: signing.clone(),
            allow: Arc::clone(&allow),
            grants: Arc::clone(&grants),
            programmes: Arc::clone(&programmes),
        };
        let app = Router::new()
            .route("/internal/auth/jwks", get(jwks))
            .route("/internal/token", post(token_exchange))
            .route("/internal/authorize", post(authorize))
            .route("/v1/categories", get(categories))
            .route("/v1/programmes", get(programme_list))
            .route("/v1/programmes/{programme_id}", get(programme_detail))
            .with_state(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binding a port for the fake core");
        let address = listener.local_addr().expect("the bound address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        Self {
            url: format!("http://{address}"),
            signing,
            allow,
            grants,
            programmes,
        }
    }

    /// Records the scopes one account holds, so `/internal/authorize` can answer per scope.
    pub fn grant(&self, account_id: Uuid, scopes: &[&str]) {
        self.grants.lock().expect("the grant map").insert(
            account_id,
            scopes.iter().map(|scope| (*scope).to_string()).collect(),
        );
    }

    /// Makes `slug` resolve to `id`, as `core` would.
    pub fn register_programme(&self, slug: &str, id: Uuid) {
        self.register_programme_with(slug, id, Some("summit"), &[("summit", &["Point"][..])]);
    }

    /// The same, with the default entity type and the per-category geometry policies a
    /// proposal is validated against.
    pub fn register_programme_with(
        &self,
        slug: &str,
        id: Uuid,
        default_entity_type: Option<&str>,
        geometry: &[(&str, &[&str])],
    ) {
        self.programmes
            .lock()
            .expect("the programme list")
            .push(ProgrammeFixture {
                slug: slug.to_string(),
                id,
                default_entity_type: default_entity_type.map(str::to_string),
                geometry: geometry
                    .iter()
                    .map(|(code, allowed)| {
                        (
                            (*code).to_string(),
                            allowed.iter().map(|kind| (*kind).to_string()).collect(),
                        )
                    })
                    .collect(),
            });
    }

    /// Mints an access token the way `core` does.
    pub fn token(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        audience: &str,
        scopes: &[&str],
    ) -> String {
        let header = json!({"alg": "EdDSA", "typ": "JWT", "kid": "geodata-test"});
        let claims = json!({
            "iss": "myota-core",
            "aud": audience,
            "sub": account_id,
            "sid": session_id,
            "scp": scopes,
            "iat": chrono::Utc::now().timestamp(),
            "exp": chrono::Utc::now().timestamp() + 600,
        });
        let encode = |value: &Value| {
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).expect("serialising a claim"))
        };
        let signing_input = format!("{}.{}", encode(&header), encode(&claims));
        let signature = self.signing.sign(signing_input.as_bytes());
        format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        )
    }
}

#[derive(Clone)]
struct CoreState {
    signing: SigningKey,
    allow: Arc<AtomicBool>,
    /// The programmes this stand-in says exist.
    programmes: Arc<Mutex<Vec<ProgrammeFixture>>>,
    /// Scopes per account, as `core` would have computed them.
    grants: Arc<Mutex<HashMap<Uuid, Vec<String>>>>,
}

async fn programme_list(State(state): State<CoreState>) -> Json<Value> {
    let entries = state.programmes.lock().expect("the programme list").clone();
    Json(json!({
        "items": entries
            .into_iter()
            .map(|programme| json!({
                "id": programme.id,
                "slug": programme.slug,
                "name": programme.slug,
                "status": "active",
                "defaultEntityType": programme.default_entity_type,
                "entityTypes": programme
                    .geometry
                    .iter()
                    .map(|(code, allowed)| json!({
                        "code": code,
                        "geometryPolicy": { "allowed": allowed },
                    }))
                    .collect::<Vec<_>>(),
            }))
            .collect::<Vec<_>>(),
        "nextCursor": null,
    }))
}

async fn programme_detail(
    State(state): State<CoreState>,
    axum::extract::Path(programme_id): axum::extract::Path<Uuid>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let entries = state.programmes.lock().expect("the programme list").clone();
    match entries
        .into_iter()
        .find(|programme| programme.id == programme_id)
    {
        Some(programme) => Json(json!({
            "id": programme.id,
            "slug": programme.slug,
            "name": programme.slug,
            "status": "active",
            "defaultEntityType": programme.default_entity_type,
            "entityTypes": programme
                .geometry
                .iter()
                .map(|(code, allowed)| json!({
                    "code": code,
                    "geometryPolicy": { "allowed": allowed },
                }))
                .collect::<Vec<_>>(),
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "type": "about:blank#not-found", "status": 404 })),
        )
            .into_response(),
    }
}

async fn jwks(State(state): State<CoreState>) -> Json<Value> {
    let public = state.signing.verifying_key().to_bytes();
    Json(json!({
        "keys": [{
            "kty": "OKP",
            "crv": "Ed25519",
            "kid": "geodata-test",
            "use": "sig",
            "alg": "EdDSA",
            "x": URL_SAFE_NO_PAD.encode(public),
        }]
    }))
}

async fn token_exchange() -> Json<Value> {
    Json(json!({
        "accessToken": "service-token",
        "expiresAt": (chrono::Utc::now() + chrono::Duration::seconds(60)).to_rfc3339(),
        "audience": "service",
    }))
}

async fn authorize(State(state): State<CoreState>, body: axum::body::Bytes) -> Json<Value> {
    let global = state.allow.load(Ordering::SeqCst);
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let account: Option<Uuid> = request["accountId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok());
    let scope = request["scope"].as_str().unwrap_or_default();

    // Three answers, and the middle one is what makes a scope test possible: a registered
    // account is held to its own scopes, an unregistered one to the global switch alone.
    let held: Option<Vec<String>> = account.and_then(|account| {
        state
            .grants
            .lock()
            .expect("the grant map")
            .get(&account)
            .cloned()
    });
    let (allowed, effective) = match held {
        Some(scopes) => (
            global && scopes.iter().any(|held| held == scope),
            scopes.clone(),
        ),
        None => (
            global,
            if global {
                vec!["geodata.import".to_string(), "geodata.review".to_string()]
            } else {
                Vec::new()
            },
        ),
    };

    Json(json!({
        "allowed": allowed,
        "effectiveScopes": effective,
        "reason": if allowed { Value::Null } else { json!("scope_not_held") },
    }))
}

async fn categories() -> Json<Value> {
    // The codes the committed fixture uses, with the geometry policies the real starter
    // vocabulary carries. A fixture feature whose category is missing would be refused as
    // `category.unknown`, which is a different test than the one it was written for.
    Json(json!({
        "items": [
            { "code": "summit", "label": "Summit", "status": "active",
              "defaultGeometryPolicy": { "allowed": ["Point"] }, "programmes": 1 },
            { "code": "park", "label": "Park", "status": "active",
              "defaultGeometryPolicy": { "allowed": ["Polygon", "MultiPolygon"] }, "programmes": 1 },
            { "code": "lake", "label": "Lake", "status": "active",
              "defaultGeometryPolicy": { "allowed": ["Polygon", "MultiPolygon"] }, "programmes": 1 },
            { "code": "trail", "label": "Trail", "status": "active",
              "defaultGeometryPolicy": { "allowed": ["LineString", "MultiLineString"] }, "programmes": 1 }
        ]
    }))
}

// ── fake S3 ──────────────────────────────────────────────────────────────────

/// A stand-in for Silo: the four calls the pipeline makes, in memory.
pub struct FakeS3 {
    /// The base URL.
    pub url: String,
    state: Arc<Mutex<S3State>>,
}

#[derive(Default)]
struct S3State {
    uploads: HashMap<String, Upload>,
    objects: HashMap<String, Vec<u8>>,
}

struct Upload {
    key: String,
    parts: std::collections::BTreeMap<i32, Vec<u8>>,
}

impl FakeS3 {
    /// Serves on a loopback port until the process ends.
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(S3State::default()));
        let app = Router::new()
            .route("/{bucket}/{*key}", post(create_or_complete))
            .route("/{bucket}/{*key}", put(upload_part))
            .route("/{bucket}/{*key}", get(get_object))
            .route("/{bucket}/{*key}", axum::routing::delete(abort))
            .with_state(Arc::clone(&state));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binding a port for the fake S3");
        let address = listener.local_addr().expect("the bound address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        Self {
            url: format!("http://{address}"),
            state,
        }
    }

    /// The bytes of an object, for asserting what was stored.
    pub fn object(&self, key: &str) -> Option<Vec<u8>> {
        self.state
            .lock()
            .expect("the fake S3 is not poisoned")
            .objects
            .get(key)
            .cloned()
    }
}

fn query_of(raw: Option<String>) -> HashMap<String, String> {
    raw.unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) => (name.to_string(), value.to_string()),
            None => (pair.to_string(), String::new()),
        })
        .collect()
}

async fn create_or_complete(
    State(state): State<Arc<Mutex<S3State>>>,
    Path((_bucket, key)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = query_of(raw);
    let mut state = state.lock().expect("not poisoned");

    if query.contains_key("uploads") {
        let id = Uuid::new_v4().to_string();
        state.uploads.insert(
            id.clone(),
            Upload {
                key,
                parts: std::collections::BTreeMap::new(),
            },
        );
        return (
            StatusCode::OK,
            [("content-type", "application/xml")],
            format!(
                "<?xml version=\"1.0\"?><InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"
            ),
        )
            .into_response();
    }

    if let Some(upload_id) = query.get("uploadId") {
        let Some(upload) = state.uploads.remove(upload_id) else {
            return (StatusCode::NOT_FOUND, "no such upload").into_response();
        };
        let mut object = Vec::new();
        for part in upload.parts.values() {
            object.extend_from_slice(part);
        }
        state.objects.insert(upload.key, object);
        return (
            StatusCode::OK,
            [("content-type", "application/xml")],
            "<?xml version=\"1.0\"?><CompleteMultipartUploadResult></CompleteMultipartUploadResult>",
        )
            .into_response();
    }

    (StatusCode::BAD_REQUEST, "unsupported request").into_response()
}

async fn upload_part(
    State(state): State<Arc<Mutex<S3State>>>,
    Path((_bucket, key)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Response {
    let query = query_of(raw);
    let (Some(upload_id), Some(part_number)) = (query.get("uploadId"), query.get("partNumber"))
    else {
        return (StatusCode::BAD_REQUEST, "no uploadId or partNumber").into_response();
    };
    let part: i32 = part_number.parse().unwrap_or(0);

    let mut state = state.lock().expect("not poisoned");
    let Some(upload) = state.uploads.get_mut(upload_id) else {
        return (StatusCode::NOT_FOUND, "no such upload").into_response();
    };
    if upload.key != key {
        return (StatusCode::BAD_REQUEST, "part for another key").into_response();
    }
    upload.parts.insert(part, body.to_vec());

    (
        StatusCode::OK,
        [("etag", format!("\"part-{part}-{}\"", body.len()))],
        (),
    )
        .into_response()
}

async fn get_object(
    State(state): State<Arc<Mutex<S3State>>>,
    Path((_bucket, key)): Path<(String, String)>,
) -> Response {
    let state = state.lock().expect("not poisoned");
    match state.objects.get(&key) {
        Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
        None => (StatusCode::NOT_FOUND, "no such object").into_response(),
    }
}

async fn abort(
    State(state): State<Arc<Mutex<S3State>>>,
    Path((_bucket, _key)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Some(upload_id) = query_of(raw).get("uploadId") {
        state
            .lock()
            .expect("not poisoned")
            .uploads
            .remove(upload_id);
    }
    StatusCode::NO_CONTENT.into_response()
}

// ── fixtures ─────────────────────────────────────────────────────────────────

/// A GeoJSON FeatureCollection with `count` features, one of which is malformed when
/// `including_malformed` is true.
///
/// The categories are `summit` (a Point) and `park` (a Polygon), matching `FakeCore`'s
/// catalogue, so validation exercises the geometry-policy check as well as the shape.
#[must_use]
pub fn fixture(count: usize, including_malformed: bool) -> Vec<u8> {
    let mut features: Vec<Value> = Vec::new();
    for index in 0..count {
        let lon = -8.0 + (index as f64) * 0.01;
        let lat = 41.0 + (index as f64) * 0.01;
        features.push(json!({
            "type": "Feature",
            "id": format!("feat-{index}"),
            "properties": {
                "name": format!("Summit {index}"),
                "category": "summit",
                "ele": 1000 + index,
            },
            "geometry": { "type": "Point", "coordinates": [lon, lat] },
        }));
    }
    if including_malformed {
        features.push(json!({
            "type": "Feature",
            "id": "malformed",
            "properties": { "name": "No geometry here", "category": "summit" },
            "geometry": null,
        }));
    }
    let document = json!({ "type": "FeatureCollection", "features": features });
    serde_json::to_vec(&document).expect("serialising the fixture")
}

/// The SHA-256 of some bytes, as the upload session wants it.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    hex::encode(Sha256::digest(bytes))
}
