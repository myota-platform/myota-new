// Each test binary compiles this module separately, so a helper one suite does not use is
// dead code in that binary and alive in the other. Allowing it here is more honest than
// trimming the shared harness to whatever the smaller suite happens to need.
#![allow(dead_code)]

//! Shared test scaffolding: a harness that drives the real router against a real
//! PostgreSQL.
//!
//! Both suites use it — the sign-in flow and the authority flow — because a second copy
//! would drift, and a drifting harness is a test that passes against yesterday's
//! application.
//!
//! These tests exist because the guarantees A1 makes are not properties of a
//! function: "no session without a second factor", "five wrong passwords lock the
//! account", "a participant token is refused" are properties of SQL, HTTP and the
//! order the two are applied in. A unit test with a mock would assert that the code
//! calls the functions it calls.
//!
//! **They need a database.** Set `CORE_TEST_DATABASE_URL` to a PostgreSQL that has
//! the baselines applied:
//!
//! ```sh
//! CORE_TEST_DATABASE_URL=postgres://postgres@127.0.0.1:5432/myota_core cargo test
//! ```
//!
//! Without it they report why they were skipped and pass, the same rule `make
//! checks-ops` follows: a suite that cannot run says so instead of silently
//! reporting success.

pub mod feed;
pub mod s3;

pub use s3::FakeS3;

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use chrono::Utc;
use http_body_util::BodyExt as _;
use myota_core::config::Config;
use myota_core::http::{router, AppState};
use myota_core::token::TokenService;
use myota_core::{bootstrap, password, secretbox, totp};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt as _;
use uuid::Uuid;

/// How long a test waits between looks at the maildrop or the ledger.
const MAIL_WAIT: std::time::Duration = std::time::Duration::from_millis(100);
/// How many looks before a test calls it a failure: ten seconds.
const MAIL_WAIT_ATTEMPTS: usize = 100;

/// The origin the participant application is served from, as the mail templates see it.
pub const PARTICIPANT_ORIGIN: &str = "https://participants.test.example.org";
/// The bucket the fake S3 serves `core`'s evidence from.
pub const TEST_RECORDS_BUCKET: &str = "myota-test-records";

/// The service this suite configures as an internal client.
pub const TEST_SERVICE: &str = "geodata";

/// Its credential. Long enough for the configuration to accept it, and obviously a test
/// value so its presence in a database dump would be a different kind of problem.
pub const TEST_SERVICE_SECRET: &str = "test-service-secret-at-least-32-characters";

/// A completed sign-in.
pub struct SignedIn {
    /// The access token.
    pub token: String,
    /// The refresh cookie, as a `Cookie` header value.
    pub cookie: String,
    /// The session the token belongs to.
    pub session_id: Uuid,
}

/// Everything a test needs to drive the service.
pub struct Harness {
    pub app: Router,
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub tokens: Arc<TokenService>,
    /// Where this process's maildrop transport writes rendered messages.
    pub mail_dir: PathBuf,
    /// The fake S3, when this harness was built with [`Harness::with_storage`].
    pub s3: Option<FakeS3>,
    /// The address this harness's participant calls appear to come from.
    ///
    /// The registration and resend limits are per client, and this suite shares one
    /// database across tests *and* across runs: without a distinct address per harness the
    /// eleventh registration in an hour would be refused and a passing suite would start
    /// failing on the clock alone.
    pub client_ip: String,
}

impl Harness {
    /// Builds the router over the test database, or `None` when there is none.
    pub async fn new() -> Option<Self> {
        Self::build(false).await
    }

    /// The same harness with a maildrop transport, so mail can be read back.
    ///
    /// One directory per *process*, not per harness: several tests share this database and
    /// every worker claims from the same queue, so a message queued by one test may be sent
    /// by another test's worker. A per-harness directory would then lose the message. Each
    /// test reads only the files addressed to its own (unique) address.
    pub async fn with_maildrop() -> Option<Self> {
        Self::build(true).await
    }

    /// The harness with object storage pointed at a fake S3 on loopback.
    ///
    /// A real socket rather than a mocked client: the evidence flow's guarantees are about
    /// a presigned URL that works, a `HEAD` that reports what landed, and a media type that
    /// has to survive storage. A mock would assert that the handler calls the functions it
    /// calls.
    pub async fn with_storage() -> Option<Self> {
        let mut harness = Self::build(false).await?;
        let fake = FakeS3::start().await;

        let config = Arc::new(
            Config::from_lookup(|name| match name {
                "CORE_DATABASE_URL" => Some(harness.config.database_url.clone()),
                "CORE_JWT_SEED_BASE64" => Some(base64_key(&[21_u8; 32])),
                "CORE_MFA_KEY_BASE64" => Some(base64_key(&[22_u8; 32])),
                "CORE_JWT_KEY_ID" => Some("core-test".to_string()),
                "CORE_PUBLIC_BASE_URL" => Some(PARTICIPANT_ORIGIN.to_string()),
                "CORE_TRUST_FORWARDED_FOR" => Some("false".to_string()),
                "CORE_SERVICE_CLIENTS" => {
                    Some(format!(r#"{{"{TEST_SERVICE}":"{TEST_SERVICE_SECRET}"}}"#))
                }
                // The signing endpoint is the fake's own address: a presigned URL whose host
                // the test cannot reach would fail at the socket, which is the point.
                "CORE_S3_ENDPOINT" => Some(fake.url.clone()),
                "CORE_S3_SIGNING_ENDPOINT" => Some(fake.url.clone()),
                "CORE_S3_BUCKET_RECORDS" => Some(TEST_RECORDS_BUCKET.to_string()),
                "CORE_S3_ACCESS_KEY" => Some("test-access-key".to_string()),
                "CORE_S3_SECRET_KEY" => Some("test-secret-key".to_string()),
                _ => None,
            })
            .expect("the storage test configuration is valid"),
        );

        let tokens = Arc::new(TokenService::new(
            &config.token_seed,
            config.token_key_id.clone(),
            config.access_ttl,
        ));
        harness.app = router(AppState::new(
            harness.pool.clone(),
            Arc::clone(&config),
            Arc::clone(&tokens),
        ));
        harness.config = config;
        harness.tokens = tokens;
        harness.s3 = Some(fake);
        Some(harness)
    }

    async fn build(with_maildrop: bool) -> Option<Self> {
        let database_url = match std::env::var("CORE_TEST_DATABASE_URL") {
            Ok(url) if !url.trim().is_empty() => url,
            _ => {
                eprintln!(
                    "skipping: CORE_TEST_DATABASE_URL is not set, so the sign-in flow was not \
                     exercised against a database"
                );
                return None;
            }
        };

        let mail_dir = std::env::temp_dir().join(format!(
            "myota-maildrop-{}-{with_maildrop}",
            std::process::id()
        ));
        let mail_lookup = if with_maildrop {
            mail_dir.clone()
        } else {
            PathBuf::new()
        };
        let config = Arc::new(
            Config::from_lookup(|name| match name {
                "CORE_MAIL_TRANSPORT" if with_maildrop => Some("maildrop".to_string()),
                "CORE_MAIL_DIR" if with_maildrop => Some(mail_lookup.to_string_lossy().to_string()),
                "CORE_PUBLIC_BASE_URL" => Some(PARTICIPANT_ORIGIN.to_string()),
                "CORE_MAIL_FROM" => Some("no-reply@myota.test".to_string()),
                "CORE_MAIL_FROM_NAME" => Some("MyOTA test".to_string()),
                "CORE_DATABASE_URL" => Some(database_url.clone()),
                "CORE_JWT_SEED_BASE64" => Some(base64_key(&[21_u8; 32])),
                "CORE_MFA_KEY_BASE64" => Some(base64_key(&[22_u8; 32])),
                "CORE_JWT_KEY_ID" => Some("core-test".to_string()),
                "CORE_TRUST_FORWARDED_FOR" => {
                    Some(if with_maildrop { "true" } else { "false" }.to_string())
                }
                "CORE_SERVICE_CLIENTS" => {
                    Some(format!(r#"{{"{TEST_SERVICE}":"{TEST_SERVICE_SECRET}"}}"#))
                }
                _ => None,
            })
            .expect("the test configuration is valid"),
        );

        let pool = myota_core::db::connect(&config.database_url)
            .await
            .expect("the test database is reachable");
        let tokens = Arc::new(TokenService::new(
            &config.token_seed,
            config.token_key_id.clone(),
            config.access_ttl,
        ));
        let app = router(AppState::new(
            pool.clone(),
            Arc::clone(&config),
            Arc::clone(&tokens),
        ));

        let octets = Uuid::new_v4().into_bytes();
        Some(Self {
            app,
            pool,
            config,
            tokens,
            mail_dir,
            s3: None,
            client_ip: format!("10.{}.{}.{}", octets[0], octets[1], octets[2] | 1),
        })
    }

    /// A unique address, so tests can share one database.
    pub fn email(label: &str) -> String {
        format!("{label}-{}@test.example.org", Uuid::new_v4())
    }

    /// Provisions an administrator through the same tool the operator runs.
    pub async fn provision(&self, email: &str, plain_password: &str) -> bootstrap::Provisioned {
        bootstrap::provision_admin(
            &self.pool,
            &self.config,
            email,
            "Test Administrator",
            plain_password,
        )
        .await
        .expect("provisioning succeeds")
    }

    /// Inserts an account with a credential but no role and no MFA.
    pub async fn account_without_role(&self, email: &str, plain_password: &str) -> Uuid {
        self.account(email, plain_password, false, false).await
    }

    /// Inserts an account with a role but no confirmed MFA.
    pub async fn account_without_mfa(&self, email: &str, plain_password: &str) -> Uuid {
        self.account(email, plain_password, true, false).await
    }

    pub async fn account(
        &self,
        email: &str,
        plain_password: &str,
        with_role: bool,
        with_mfa: bool,
    ) -> Uuid {
        let account_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO account (id, display_name, email, participation_type, status, email_verified)
             VALUES ($1, 'Test', $2, 'OPERATOR', 'active', true)",
        )
        .bind(account_id)
        .bind(email)
        .execute(&self.pool)
        .await
        .expect("inserting an account");

        sqlx::query(
            "INSERT INTO account_credential (account_id, password_hash, password_changed_at)
             VALUES ($1, $2, now())",
        )
        .bind(account_id)
        .bind(password::hash(plain_password).expect("hashing"))
        .execute(&self.pool)
        .await
        .expect("inserting a credential");

        if with_role {
            sqlx::query(
                "INSERT INTO role_definition (role_code, display_name, scopes)
                 VALUES ('test_admin', 'Test administrator', ARRAY['geodata.review'])
                 ON CONFLICT (role_code) DO NOTHING",
            )
            .execute(&self.pool)
            .await
            .expect("inserting a role");
            sqlx::query(
                "INSERT INTO account_role (id, account_id, role_code) VALUES ($1, $2, 'test_admin')",
            )
            .bind(Uuid::new_v4())
            .bind(account_id)
            .execute(&self.pool)
            .await
            .expect("granting a role");
        }

        if with_mfa {
            let secret = totp::generate_secret();
            let sealed = secretbox::seal(
                &self.config.mfa_key,
                totp::encode_secret(&secret).as_bytes(),
            );
            sqlx::query(
                "INSERT INTO account_mfa (account_id, method, secret_ref, confirmed_at)
                 VALUES ($1, 'totp', $2, now())",
            )
            .bind(account_id)
            .bind(sealed)
            .execute(&self.pool)
            .await
            .expect("inserting a factor");
        }

        account_id
    }

    /// Signs an administrator in end to end and returns the credential.
    ///
    /// The full flow rather than a minted token: the endpoints under test run
    /// `principal_from_bearer`, which requires a live session row with that id, so a
    /// token minted out of thin air would be refused and the test would prove nothing.
    pub async fn sign_in(&self, email: &str, password: &str, secret_base32: &str) -> SignedIn {
        let (status, _, body) = self.login(email, password).await;
        assert_eq!(status, StatusCode::OK, "sign-in preamble: {body}");
        let challenge_id = body["challengeId"]
            .as_str()
            .expect("a challenge id")
            .to_string();

        let (status, headers, body) = self
            .send(
                "POST",
                "/v1/admin/auth/mfa/challenge",
                Some(json!({
                    "challengeId": challenge_id,
                    "method": "totp",
                    "code": code_now(secret_base32),
                })),
                &[],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "challenge: {body}");
        SignedIn {
            token: body["accessToken"].as_str().expect("a token").to_string(),
            cookie: cookie_header(&headers).expect("a session cookie"),
            session_id: body["sessionId"]
                .as_str()
                .expect("a session id")
                .parse()
                .expect("a uuid"),
        }
    }

    /// Re-authenticates a session, so a mutating admin call is allowed.
    ///
    /// Every destructive administrator endpoint requires proof within five minutes. A test
    /// that changes a role has to produce it, exactly as a person would.
    pub async fn make_fresh(&self, cookie: &str, password: &str, secret_base32: &str) {
        let (status, _, body) = self
            .send(
                "POST",
                "/v1/admin/auth/reauth",
                Some(json!({ "password": password, "code": code_now(secret_base32) })),
                &[("cookie", cookie.to_string())],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "re-authentication: {body}");
    }

    /// Creates a participant account that no administrator role touches.
    ///
    /// Shares `account()` with the rest of the harness; the distinguishing fact is the
    /// absence of a grant, which is what the two identity lists split on.
    pub async fn participant(&self, email: &str) -> Uuid {
        self.account(email, "a-participant-passphrase", false, false)
            .await
    }

    /// Attaches a callsign claim to an account.
    pub async fn add_callsign(&self, account_id: Uuid, value: &str, status: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO callsign (id, account_id, value, lifecycle_status, verified_at)
             VALUES ($1, $2, $3, $4, CASE WHEN $4 = 'VERIFIED' THEN now() END)",
        )
        .bind(id)
        .bind(account_id)
        .bind(value)
        .bind(status)
        .execute(&self.pool)
        .await
        .expect("inserting a callsign");
        id
    }

    /// Attaches a piece of evidence to a callsign.
    pub async fn add_evidence(&self, callsign_id: Uuid, evidence_type: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO callsign_evidence (id, callsign_id, evidence_type, source, status, metadata)
             VALUES ($1, $2, $3, 'test fixture', 'pending', '{\"objectKey\":\"evidence/test.pdf\"}'::jsonb)",
        )
        .bind(id)
        .bind(callsign_id)
        .bind(evidence_type)
        .execute(&self.pool)
        .await
        .expect("inserting evidence");
        id
    }

    /// Makes a callsign the account's primary one.
    pub async fn set_primary_callsign(&self, account_id: Uuid, callsign_id: Uuid) {
        sqlx::query(
            "INSERT INTO account_primary_callsign (account_id, callsign_id) VALUES ($1, $2)
             ON CONFLICT (account_id) DO UPDATE SET callsign_id = EXCLUDED.callsign_id, updated_at = now()",
        )
        .bind(account_id)
        .bind(callsign_id)
        .execute(&self.pool)
        .await
        .expect("setting the primary callsign");
    }

    /// Grants a role directly, bypassing the subset rule.
    ///
    /// Setup, not behaviour: a test that needs an actor holding a role should not have to
    /// construct an actor who could grant it. The rule itself is exercised through the
    /// endpoint.
    pub async fn grant_directly(
        &self,
        account_id: Uuid,
        role_code: &str,
        programme_id: Option<Uuid>,
    ) -> Uuid {
        self.grant_directly_narrowed(account_id, role_code, programme_id, &[])
            .await
    }

    /// A grant with a narrowing, for tests that exercise `account_role.scopes`.
    ///
    /// A separate method rather than an extra argument on every caller: the unnarrowed
    /// grant is the normal one, and `&[]` at forty call sites would be noise that hides
    /// the two places where narrowing is the point.
    pub async fn grant_directly_narrowed(
        &self,
        account_id: Uuid,
        role_code: &str,
        programme_id: Option<Uuid>,
        narrowing: &[String],
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO account_role (id, account_id, role_code, programme_id, scopes)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(account_id)
        .bind(role_code)
        .bind(programme_id)
        .bind(narrowing)
        .execute(&self.pool)
        .await
        .expect("granting a role directly");
        id
    }

    /// Creates an active account with a credential and one role.
    pub async fn account_with_role(
        &self,
        email: &str,
        plain_password: &str,
        role_code: &str,
    ) -> Uuid {
        let account_id = self.account(email, plain_password, false, false).await;
        self.grant_directly(account_id, role_code, None).await;
        account_id
    }

    /// Sends a request and returns status, headers and the JSON body.
    pub async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: &[(&str, String)],
    ) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, value);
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
                .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).to_string()))
        };
        (status, headers, json)
    }

    pub async fn login(&self, email: &str, plain_password: &str) -> (StatusCode, HeaderMap, Value) {
        self.send(
            "POST",
            "/v1/admin/auth/login",
            Some(json!({ "email": email, "password": plain_password })),
            &[],
        )
        .await
    }

    // ── participant surface ───────────────────────────────────────────────────

    /// The headers that carry this harness's client address.
    pub fn participant_headers(&self) -> Vec<(&'static str, String)> {
        vec![("x-forwarded-for", self.client_ip.clone())]
    }

    /// Registers a participant. Returns the raw status and body, so a test can compare two
    /// registrations without the harness deciding they matched.
    pub async fn register(
        &self,
        email: &str,
        password: &str,
        callsign: Option<&str>,
    ) -> (StatusCode, Value) {
        let (status, _, body) = self
            .send(
                "POST",
                "/v1/auth/register",
                Some(json!({
                    "email": email,
                    "displayName": "Test Participant",
                    "password": password,
                    "participationType": "OPERATOR",
                    "callsign": callsign,
                })),
                &self.participant_headers(),
            )
            .await;
        (status, body)
    }

    /// Posts a token to a participant endpoint.
    pub async fn post_token(&self, path: &str, token: &str) -> (StatusCode, HeaderMap, Value) {
        self.send(
            "POST",
            path,
            Some(json!({ "token": token })),
            &self.participant_headers(),
        )
        .await
    }

    /// Signs a participant in. Returns the status, headers and body.
    pub async fn participant_login(
        &self,
        email: &str,
        password: &str,
    ) -> (StatusCode, HeaderMap, Value) {
        self.send(
            "POST",
            "/v1/auth/login",
            Some(json!({ "email": email, "password": password })),
            &self.participant_headers(),
        )
        .await
    }

    /// Signs a participant in and fails the test if it does not work.
    pub async fn sign_in_participant(&self, email: &str, password: &str) -> SignedIn {
        let (status, headers, body) = self.participant_login(email, password).await;
        assert_eq!(status, StatusCode::OK, "participant sign-in: {body}");
        SignedIn {
            token: body["accessToken"].as_str().expect("a token").to_string(),
            cookie: cookie_header(&headers).expect("a session cookie"),
            session_id: body["sessionId"]
                .as_str()
                .expect("a session id")
                .parse()
                .expect("a uuid"),
        }
    }

    // ── mail ─────────────────────────────────────────────────────────────────

    /// A worker built from this harness's configuration.
    ///
    /// The same constructor the deployment uses, so a test that drives it exercises the claim,
    /// the handler and the job's completion rather than a stub.
    pub fn worker(&self) -> myota_core::worker::Worker {
        myota_core::worker::Worker::from_config(self.pool.clone(), Arc::clone(&self.config))
            .expect("the test harness configures a transport")
    }

    /// Runs the worker until one job leaves the queue, or 40 passes.
    ///
    /// Bounded and aimed at one job, rather than draining everything: the queue is shared with
    /// every other suite in the database, and "drain it" is a test that fails whenever somebody
    /// else's work is in flight.
    pub async fn run_until_done(&self, job_id: Uuid) -> String {
        let worker = self.worker();
        let mut state = String::from("queued");
        for _ in 0..40 {
            state = sqlx::query_scalar("SELECT state FROM ops.job WHERE id = $1")
                .bind(job_id)
                .fetch_optional(&self.pool)
                .await
                .expect("reading a job")
                .unwrap_or_else(|| "gone".to_string());
            if state == "done" || state == "dead" || state == "gone" {
                return state;
            }
            if !worker.run_once().await {
                tokio::time::sleep(MAIL_WAIT).await;
            }
        }
        state
    }

    /// Runs the notification worker until the queue has been quiet for a moment.
    ///
    /// The real worker, not a stub: the claim, the render, the ledger update and the job's
    /// completion are the code the deployment runs.
    ///
    /// "Quiet", not "empty once": every test in this binary shares one queue, so another
    /// test's worker may be holding the lease on *this* test's job while this one looks and
    /// sees nothing to claim. Three consecutive empty passes is the point at which nothing
    /// is in flight either.
    pub async fn deliver_mail(&self) -> usize {
        let worker =
            myota_core::worker::Worker::from_config(self.pool.clone(), Arc::clone(&self.config))
                .expect("the test harness configures a transport");
        let mut passes = 0;
        let mut quiet = 0;
        while quiet < 3 {
            if worker.run_once().await {
                quiet = 0;
                passes += 1;
                assert!(passes < 200, "the queue never drained");
            } else {
                quiet += 1;
                tokio::time::sleep(MAIL_WAIT).await;
            }
        }
        passes
    }

    /// Waits for `count` messages at `address`, running the worker in between.
    pub async fn wait_for_messages(&self, address: &str, count: usize) -> Vec<DeliveredMessage> {
        for _ in 0..MAIL_WAIT_ATTEMPTS {
            self.deliver_mail().await;
            let messages = self.messages_to(address);
            if messages.len() >= count {
                return messages;
            }
            tokio::time::sleep(MAIL_WAIT).await;
        }
        panic!(
            "expected {count} message(s) to {address}, saw {} after ten seconds",
            self.messages_to(address).len()
        );
    }

    /// Waits for the newest message at `address` that carries a token.
    ///
    /// A confirmation is not the only mail an address receives — a verification is followed
    /// by a welcome — and the welcome has no link. Tests that need to click a link ask for
    /// the message that has one.
    pub async fn wait_for_token_message(&self, address: &str) -> DeliveredMessage {
        for _ in 0..MAIL_WAIT_ATTEMPTS {
            self.deliver_mail().await;
            if let Some(message) = self
                .messages_to(address)
                .into_iter()
                .rev()
                .find(|message| !message.tokens().is_empty())
            {
                return message;
            }
            tokio::time::sleep(MAIL_WAIT).await;
        }
        panic!("no message with a token reached {address} within ten seconds");
    }

    /// Waits for the newest message at `address` whose token is not `not`.
    ///
    /// An address accumulates messages — a verification, a welcome, a recovery link — so
    /// "the notice arrived" means "a token I have not already seen arrived".
    pub async fn wait_for_token_message_not(&self, address: &str, not: &str) -> DeliveredMessage {
        for _ in 0..MAIL_WAIT_ATTEMPTS {
            self.deliver_mail().await;
            if let Some(message) = self.messages_to(address).into_iter().rev().find(|message| {
                !message.tokens().is_empty() && message.tokens().iter().all(|token| token != not)
            }) {
                return message;
            }
            tokio::time::sleep(MAIL_WAIT).await;
        }
        panic!("no message carrying a new token reached {address} within ten seconds");
    }

    /// Waits until the account's newest notification leaves `queued`, and returns its status.
    pub async fn wait_for_notification(&self, address: &str) -> (String, Option<String>) {
        for _ in 0..MAIL_WAIT_ATTEMPTS {
            self.deliver_mail().await;
            let row: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT n.status, n.provider_id
                   FROM notification n JOIN account a ON a.id = n.account_id
                  WHERE a.email = $1 ORDER BY n.created_at DESC LIMIT 1",
            )
            .bind(address)
            .fetch_optional(&self.pool)
            .await
            .expect("reading the notification")
            .map(|(status, provider): (String, Option<String>)| (status, provider));
            if let Some((status, provider)) = row {
                if status != "queued" {
                    return (status, provider);
                }
            }
            tokio::time::sleep(MAIL_WAIT).await;
        }
        panic!("the notification for {address} stayed queued");
    }

    /// Every rendered message addressed to `address`, oldest first.
    pub fn messages_to(&self, address: &str) -> Vec<DeliveredMessage> {
        let prefix = format!("{}-", address.replace('@', "_at_"));
        let Ok(entries) = std::fs::read_dir(&self.mail_dir) else {
            return Vec::new();
        };
        let mut found: Vec<(std::time::SystemTime, DeliveredMessage)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with(&prefix) {
                continue;
            }
            let Ok(document) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let written = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            found.push((written, DeliveredMessage::parse(&document)));
        }
        found.sort_by_key(|(written, _)| *written);
        found.into_iter().map(|(_, message)| message).collect()
    }

    /// The newest message addressed to `address`.
    pub fn newest_message_to(&self, address: &str) -> DeliveredMessage {
        self.messages_to(address)
            .pop()
            .unwrap_or_else(|| panic!("no message was delivered to {address}"))
    }

    pub async fn count_events(&self, account_id: Uuid, event_type: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM security_event WHERE account_id = $1 AND event_type = $2",
        )
        .bind(account_id)
        .bind(event_type)
        .fetch_one(&self.pool)
        .await
        .expect("counting audit rows")
    }
}

pub fn base64_key(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The code an authenticator app would show for this secret now.
pub fn code_now(secret_base32: &str) -> String {
    let secret = totp::decode_secret(secret_base32).expect("a base32 secret");
    totp::code_now(&secret, Utc::now().timestamp())
}

/// The session cookie from a response, as a `Cookie` header value.
pub fn cookie_header(headers: &HeaderMap) -> Option<String> {
    let set_cookie = headers.get(header::SET_COOKIE)?.to_str().ok()?;
    let pair = set_cookie.split(';').next()?.trim();
    (!pair.is_empty()).then(|| pair.to_string())
}

pub fn bearer(token: &str) -> (&'static str, String) {
    ("authorization", format!("Bearer {token}"))
}

// ── the acceptance criteria ───────────────────────────────────────────────────

/// A message the maildrop transport wrote.
pub struct DeliveredMessage {
    /// The `Subject:` line.
    pub subject: String,
    /// The whole document, headers and both parts.
    pub document: String,
}

impl DeliveredMessage {
    fn parse(document: &str) -> Self {
        let subject = document
            .lines()
            .find_map(|line| line.strip_prefix("Subject: "))
            .unwrap_or_default()
            .to_string();
        Self {
            subject,
            document: document.to_string(),
        }
    }

    /// The tokens in every link the message carries, in the order they appear.
    ///
    /// A token is the `token=` query value in a link; nothing else in a rendered message has
    /// that shape.
    #[must_use]
    pub fn tokens(&self) -> Vec<String> {
        let mut tokens = Vec::new();
        let mut rest = self.document.as_str();
        while let Some(at) = rest.find("token=") {
            rest = &rest[at + "token=".len()..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(rest.len());
            if end > 0 {
                tokens.push(rest[..end].to_string());
            }
            rest = &rest[end..];
        }
        tokens
    }

    /// The one token this message carries, when exactly one is expected.
    ///
    /// A message carries its link twice — plain text and HTML — so the same token appears
    /// more than once. What must not appear is *two different* tokens: that would mean the
    /// two parts disagree about which link is real.
    #[must_use]
    pub fn token(&self) -> String {
        let mut distinct: Vec<String> = Vec::new();
        for token in self.tokens() {
            if !distinct.contains(&token) {
                distinct.push(token);
            }
        }
        assert_eq!(
            distinct.len(),
            1,
            "expected one distinct token in: {}",
            self.document
        );
        distinct.remove(0)
    }
}
