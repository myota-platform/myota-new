//! The HTTP surface: routing, authentication, and the mapping from a typed outcome to a
//! status code.
//!
//! The handlers here are thin on purpose. Every rule lives in `imports`, `processing` or
//! `auth`; this layer resolves the caller, checks the scope, reads the body, and renders.
//! The worker calls the same domain functions, so a transition cannot mean one thing to the
//! API and another to the job that carries it out.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use sqlx::PgPool;

use crate::auth::Guard;
use crate::catalogue::Catalogue;
use crate::config::Config;
use crate::problem::{Problem, ProblemType};
use crate::s3;
use crate::SERVICE_NAME;

/// The scope an import needs: minting uploads, creating runs, cancelling them.
pub const SCOPE_IMPORT: &str = "geodata.import";
/// The scope reviewing needs: deciding conflations, publishing a run.
pub const SCOPE_REVIEW: &str = "geodata.review";

/// Everything a handler needs.
#[derive(Clone)]
pub struct AppState {
    /// The database pool.
    pub pool: PgPool,
    /// Configuration, immutable for the process's life.
    pub config: Arc<Config>,
    /// Token verification and the authority client.
    pub guard: Arc<Guard>,
    /// Object storage for the imports bucket, when it is configured.
    pub storage: Option<Arc<s3::Client>>,
    /// Object storage for the content bucket — entity attachments (A18). Built from the same
    /// credential and endpoint, with a different bucket, so a bucket name still cannot arrive
    /// with a request.
    pub content_storage: Option<Arc<s3::Client>>,
    /// The category vocabulary, cached.
    pub catalogue: Arc<Catalogue>,
    /// Programme slugs, resolved to the ids `entity.programme_id` holds.
    pub programmes: Arc<crate::programmes::Programmes>,
}

impl AppState {
    /// Builds a state from its parts.
    #[must_use]
    pub fn new(pool: PgPool, config: Arc<Config>) -> Self {
        let storage = config.storage.as_ref().map(|storage| {
            Arc::new(s3::Client::new(
                storage.settings(),
                storage.imports_bucket.clone(),
            ))
        });
        let content_storage = config.storage.as_ref().and_then(|storage| {
            storage
                .content_bucket
                .as_ref()
                .map(|bucket| Arc::new(s3::Client::new(storage.settings(), bucket.clone())))
        });
        let guard = Arc::new(Guard::new(&config));
        let catalogue = Arc::new(Catalogue::new(&config));
        let programmes = Arc::new(crate::programmes::Programmes::new(&config));
        Self {
            pool,
            config,
            guard,
            storage,
            content_storage,
            catalogue,
            programmes,
        }
    }

    /// The storage client, or a 503 naming the missing configuration.
    ///
    /// An `Arc` rather than a reference so a blocking read can be moved to its own thread
    /// without the request's borrow escaping.
    pub fn storage(&self) -> Result<&Arc<s3::Client>, Problem> {
        self.storage.as_ref().ok_or_else(|| {
            Problem::new(
                ProblemType::Unavailable,
                "Object storage is not configured for this deployment, so an upload cannot \
                 be accepted. An operator can apply the `s3-credentials` Secret.",
            )
        })
    }
}

/// The peer address, attached by [`attach_peer`].
///
/// The same layer `core` uses: `Option<ConnectInfo<SocketAddr>>` stopped being an extractor
/// in axum 0.8, and a middleware reading the extension once is a plain, optional value.
#[derive(Clone, Copy)]
pub(crate) struct PeerAddress(#[allow(dead_code)] pub(crate) Option<SocketAddr>);

async fn attach_peer(mut request: Request, next: axum::middleware::Next) -> Response {
    let address = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    request.extensions_mut().insert(PeerAddress(address));
    next.run(request).await
}

mod api;
mod authoring;
mod entities;
mod events;
mod operations;
mod proposals;
mod sources;
mod weights;

/// Builds the router.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/internal/healthz", get(health))
        .route("/healthz", get(health))
        .route("/readyz", get(ready))
        .route("/internal/openapi.json", get(contract))
        .merge(api::routes())
        .merge(entities::routes())
        .merge(sources::routes())
        .merge(operations::routes())
        .merge(weights::routes())
        .merge(proposals::routes())
        .merge(authoring::routes())
        .merge(events::routes())
        // Bodies here are a few hundred bytes of JSON: an upload is a URL, not a file.
        // The limit is the service's own, because a service must not depend on a proxy for
        // its own memory safety.
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(axum::middleware::from_fn(attach_peer))
        .with_state(state)
}

/// Liveness.
async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok", "service": SERVICE_NAME }))
}

/// Readiness: fails when the database does not answer.
async fn ready(State(state): State<AppState>) -> Response {
    match crate::db::ping(&state.pool).await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response(),
        Err(error) => {
            tracing::error!(%error, "readiness: the database does not answer");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "status": "unavailable", "database": "unreachable" })),
            )
                .into_response()
        }
    }
}

/// The service's own contract, for `tools/compose_contracts.py --fetch`.
async fn contract() -> Response {
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        include_str!("../../assets/openapi.json"),
    )
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache"),
    );
    response
}

/// Parses a body the contract declares optional.
///
/// `Option<Json<T>>` looks right and is not: a client that sends
/// `Content-Type: application/json` with no body — which is what `curl -X POST -H` does,
/// and what a `fetch` with a computed body leaves behind when the body is empty — is a
/// JSON parse error rather than "no fields". A second retirement then answers 400 where the
/// contract says it is a no-op. Empty means default.
pub(crate) fn optional_body<T>(bytes: axum::body::Bytes) -> Result<T, Problem>
where
    T: serde::de::DeserializeOwned + Default,
{
    if bytes.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        Problem::new(
            ProblemType::ValidationFailed,
            format!("The request body is not valid JSON: {error}"),
        )
    })
}

/// Maps a malformed body to the shared problem shape.
pub(crate) fn body_problem(rejection: JsonRejection) -> Problem {
    Problem::new(ProblemType::ValidationFailed, rejection.body_text())
}

/// Resolves the caller and requires `geodata.import` or `geodata.review`.
pub(crate) async fn require(
    state: &AppState,
    headers: &HeaderMap,
    scope: &str,
    programme: Option<uuid::Uuid>,
) -> Result<crate::auth::Principal, Problem> {
    state.guard.require_admin(headers, scope, programme).await
}

/// Resolves the caller as a **service**, for `/internal/events`.
pub(crate) async fn require_service(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<String, Problem> {
    state.guard.require_service(headers).await
}

/// A run's programme, for scoping the authorisation question to it.
pub(crate) async fn programme_of(state: &AppState, run_id: uuid::Uuid) -> Option<uuid::Uuid> {
    sqlx::query_scalar::<_, Option<uuid::Uuid>>("SELECT programme_id FROM import_run WHERE id = $1")
        .bind(run_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .flatten()
}

/// A page's query, shared by the five list endpoints.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct PageQuery {
    pub(crate) cursor: Option<String>,
    pub(crate) limit: Option<i64>,
    pub(crate) status: Option<String>,
    pub(crate) state: Option<String>,
    pub(crate) resolution: Option<String>,
    #[serde(rename = "sourceId")]
    pub(crate) source_id: Option<uuid::Uuid>,
}

/// The page size, clamped the way the contract says.
pub(crate) fn page_limit(query: &PageQuery) -> i64 {
    query.limit.unwrap_or(25).clamp(1, 100)
}

/// Turns an `Option<String>` cursor into a pair, for the `(created_at, id)` keysets.
pub(crate) fn cursor_pair(
    cursor: Option<&str>,
) -> (Option<chrono::DateTime<chrono::Utc>>, Option<uuid::Uuid>) {
    let Some(cursor) = cursor else {
        return (None, None);
    };
    match cursor.rsplit_once(':') {
        Some((at, id)) => (
            chrono::DateTime::parse_from_rfc3339(at)
                .ok()
                .map(|value| value.with_timezone(&chrono::Utc)),
            uuid::Uuid::parse_str(id).ok(),
        ),
        None => (None, None),
    }
}

/// Encodes a keyset cursor. `rsplit_once` on decode: a timestamp holds colons.
///
/// The timestamp is written with `Z` rather than `+00:00`, and that is not cosmetic: a `+` in a
/// query string decodes to a space, so a client that passed the cursor back verbatim — which is
/// what a cursor is for — would hand the service an unparseable time and silently receive the
/// first page again. `SecondsFormat::Secs` also drops the sub-second digits a cursor does not
/// need.
pub(crate) fn encode_cursor(at: chrono::DateTime<chrono::Utc>, id: uuid::Uuid) -> String {
    format!(
        "{}:{id}",
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    #[test]
    fn a_cursor_round_trips_even_though_a_timestamp_holds_colons() {
        let at = chrono::Utc::now();
        let id = uuid::Uuid::new_v4();
        let cursor = encode_cursor(at, id);
        let (decoded_at, decoded_id) = cursor_pair(Some(&cursor));
        // Seconds, deliberately: the cursor carries second precision, because a keyset page is
        // ordered by `(created_at, id)` and the id decides inside a second. Truncating here is
        // what the encoding does, and a test asserting the nanoseconds back would be asserting
        // that the encoder does something else.
        let truncated = at
            .with_nanosecond(0)
            .expect("a timestamp truncates to its second");
        assert_eq!(decoded_at, Some(truncated));
        assert_eq!(decoded_id, Some(id));
    }

    #[test]
    fn a_cursor_carries_no_plus_sign_that_a_query_string_would_eat() {
        // `+00:00` in a query string decodes to a space, so a client passing the cursor back
        // verbatim got the first page again — silently. The cursor is `Z`-suffixed instead.
        let cursor = encode_cursor(chrono::Utc::now(), uuid::Uuid::nil());
        assert!(!cursor.contains('+'), "{cursor}");
        assert!(cursor.contains('Z'), "{cursor}");
    }

    #[test]
    fn a_page_limit_is_clamped_rather_than_refused() {
        let query = |limit| PageQuery {
            cursor: None,
            limit,
            status: None,
            state: None,
            resolution: None,
            source_id: None,
        };
        assert_eq!(page_limit(&query(None)), 25);
        assert_eq!(page_limit(&query(Some(0))), 1);
        assert_eq!(page_limit(&query(Some(1000))), 100);
    }
}
