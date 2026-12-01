//! Callsign evidence: upload, completion, and the read a reviewer needs.
//!
//! ## What was wrong before this module
//!
//! `POST /v1/me/callsigns` took an `evidenceObjectKey` from the client and stored the string
//! as `callsign_evidence.source`. Nothing uploaded it, nothing checked that it existed, no
//! ownership was proven, and no endpoint could fetch it. A callsign could therefore be marked
//! `VERIFIED` against evidence that was never uploaded, and the console rendered whatever the
//! participant typed as though it were an attachment (X23).
//!
//! ## The shape now
//!
//! Three steps, and each one closes one of those holes:
//!
//! 1. **Declare** — `POST /v1/me/callsigns/{callsignId}/evidence` takes a media type and a
//!    size, not a key. The service mints the key from identifiers it owns
//!    (`evidence/<accountId>/<callsignId>/<evidenceId>`), and returns a presigned `PUT` for
//!    that one key. A participant can never name an object, so an object they can name is
//!    not something they can reach.
//! 2. **Complete** — `POST …/evidence/{evidenceId}/complete` asks storage what actually
//!    landed: `HEAD` for size and media type. A mismatch with the declaration deletes the
//!    object and refuses, so an object that is not what was promised never becomes evidence.
//!    Only a completed row has a `source`, and only a row with a `source` counts.
//! 3. **Read** — `GET /v1/admin/identity/participants/{accountId}/evidence/{evidenceId}`
//!    mints a short-lived presigned `GET`, recorded in `security_event`. Opening a
//!    participant's licence scan is an act worth an audit row, and it is the read that makes
//!    a verification mean something.
//!
//! Bytes never pass through this service: the participant uploads to Silo and the reviewer
//! downloads from Silo. What passes here is a URL that names one key and one expiry.
//!
//! `evidence` is personal data — a scan of a licence — stored unencrypted because we operate
//! the store (ADR-0021). Access is the control: a private bucket, a scoped credential,
//! presigned reads with a short expiry, and an audit row per read.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::participant_auth::caller;
use super::{body_problem, principal_from, require_scope, AppState, PeerAddress};
use crate::audit::{self, event};
use crate::problem::{Problem, ProblemType};

/// The media types evidence may be. A licence is a photograph or a scan; an HTML file with
/// a `.jpg` name is neither, and the list is what stops one being served from our origin.
pub const EVIDENCE_MEDIA_TYPES: [&str; 3] = ["image/jpeg", "image/png", "application/pdf"];

/// The largest evidence object: 8 MiB, the figure `object-storage.md` documents for
/// `evidence/`. A phone photo of a licence is well under it, and a 40 MiB scan is a
/// participant who has not resized rather than a licence that needs the detail.
pub const MAX_EVIDENCE_BYTES: i64 = 8 * 1024 * 1024;

/// How long a reviewer's presigned read stays valid: five minutes.
///
/// Shorter than an upload's fifteen because it is a *capability to read personal data*: long
/// enough to open the link and look, short enough that a URL pasted into a chat is not a
/// standing grant.
const READ_PRESIGN_TTL_SECONDS: i64 = 300;

/// The evidence types a participant may claim. `licence` and `official_listing` are what a
/// regulator issues; `other` is everything else, and requires the reviewer to judge it.
const EVIDENCE_TYPES: [&str; 3] = ["licence", "official_listing", "other"];

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/me/callsigns/{callsign_id}/evidence",
            post(declare_upload),
        )
        .route(
            "/v1/me/callsigns/{callsign_id}/evidence/{evidence_id}/complete",
            post(complete_upload),
        )
        .route(
            "/v1/admin/identity/participants/{account_id}/evidence/{evidence_id}",
            get(read_evidence),
        )
}

/// The key an evidence object lives at.
///
/// Derived from three identifiers the service owns, so it is unguessable to anyone who was
/// not given the presigned URL, and stable across a retry of the same declaration. The
/// client's filename is **not** in it: a filename in a key brings path traversal, unicode
/// disagreements, and personal data in a URL a proxy will log — the filename is metadata.
#[must_use]
pub fn evidence_key(account_id: Uuid, callsign_id: Uuid, evidence_id: Uuid) -> String {
    format!("evidence/{account_id}/{callsign_id}/{evidence_id}")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeclareRequest {
    /// `licence`, `official_listing` or `other`.
    evidence_type: String,
    /// The media type the client will send. Checked against [`EVIDENCE_MEDIA_TYPES`].
    content_type: String,
    /// How many bytes the client intends to send, so an oversized upload is refused before
    /// it happens. The number that counts is the one storage reports at completion.
    bytes: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UploadTicket {
    /// The evidence row this upload belongs to.
    evidence_id: Uuid,
    /// Where to `PUT` the bytes. One key, one method, one expiry.
    upload_url: String,
    /// When the URL stops working.
    expires_at: chrono::DateTime<chrono::Utc>,
    /// The media type the `PUT` should send, so the client cannot guess wrong.
    content_type: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceView {
    /// The evidence row.
    pub id: Uuid,
    /// Which kind of proof it is.
    pub evidence_type: String,
    /// `pending`, `accepted` or `rejected`.
    pub status: String,
    /// The media type storage recorded, or the declared one while the upload is incomplete.
    pub content_type: String,
    /// The size storage recorded, or `null` until the upload completes.
    pub bytes: Option<i64>,
    /// Whether the object is in storage. A row without one is a declaration, not evidence.
    pub uploaded: bool,
    /// When the upload completed.
    pub uploaded_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// `POST /v1/me/callsigns/{callsignId}/evidence`
async fn declare_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(callsign_id): Path<Uuid>,
    body: Result<Json<DeclareRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let participant = caller(&state, &headers).await?;
    let storage = state.storage()?.clone();
    let Json(body) = body.map_err(body_problem)?;

    let evidence_type = body.evidence_type.trim().to_ascii_lowercase();
    if !EVIDENCE_TYPES.contains(&evidence_type.as_str()) {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            format!("evidenceType must be one of {}.", EVIDENCE_TYPES.join(", ")),
        ));
    }

    let content_type = normalise_media_type(&body.content_type);
    if !EVIDENCE_MEDIA_TYPES.contains(&content_type.as_str()) {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            format!(
                "A licence is a photograph or a scan: the media type must be one of {}. \\
                 {content_type:?} is not.",
                EVIDENCE_MEDIA_TYPES.join(", ")
            ),
        ));
    }

    if body.bytes <= 0 || body.bytes > MAX_EVIDENCE_BYTES {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            format!(
                "Evidence must be between 1 byte and {MAX_EVIDENCE_BYTES} bytes (8 MiB). \\
                 {} is outside that.",
                body.bytes
            ),
        ));
    }

    // The callsign has to be this participant's and still claimable. Evidence on a retired
    // callsign is history about a claim nobody is making.
    let status = sqlx::query_scalar::<_, String>(
        "SELECT lifecycle_status FROM callsign WHERE id = $1 AND account_id = $2",
    )
    .bind(callsign_id)
    .bind(participant.account_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        Problem::new(
            ProblemType::NotFound,
            "No callsign with that id on this account.",
        )
    })?;
    if status == "RETIRED" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "This callsign is retired; a new claim is made with a new callsign.",
        ));
    }
    if status == "VERIFIED" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "This callsign is already verified; there is nothing left to prove.",
        ));
    }

    let evidence_id = Uuid::new_v4();
    let key = evidence_key(participant.account_id, callsign_id, evidence_id);
    let expires_at = chrono::Utc::now() + storage.presign_ttl();

    // `source` stays null until the object is confirmed: a row with a key and no object is
    // exactly the state X23 was filed about, so it must not be a state a row can be in.
    sqlx::query(
        "INSERT INTO callsign_evidence (id, callsign_id, evidence_type, source, metadata)
         VALUES ($1, $2, $3, NULL, $4)",
    )
    .bind(evidence_id)
    .bind(callsign_id)
    .bind(&evidence_type)
    .bind(serde_json::json!({
        "mediaType": content_type,
        "declaredBytes": body.bytes,
        "uploadKey": key,
    }))
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    audit::record(
        &state.pool,
        Some(participant.account_id),
        event::EVIDENCE_UPLOAD_DECLARED,
        serde_json::json!({
            "callsignId": callsign_id,
            "evidenceId": evidence_id,
            "evidenceType": evidence_type,
            "mediaType": content_type,
            "declaredBytes": body.bytes,
        }),
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(UploadTicket {
            evidence_id,
            upload_url: storage.presign_put(&key),
            expires_at,
            content_type,
        }),
    )
        .into_response())
}

/// `POST /v1/me/callsigns/{callsignId}/evidence/{evidenceId}/complete`
async fn complete_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((callsign_id, evidence_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Problem> {
    let participant = caller(&state, &headers).await?;
    let storage = state.storage()?.clone();

    let row = sqlx::query_as::<_, (Option<String>, serde_json::Value, String, String)>(
        "SELECT e.source, e.metadata, c.account_id::text, e.evidence_type
           FROM callsign_evidence e
           JOIN callsign c ON c.id = e.callsign_id
          WHERE e.id = $1 AND e.callsign_id = $2",
    )
    .bind(evidence_id)
    .bind(callsign_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No evidence with that id."))?;

    let (source, metadata, owner, evidence_type) = row;
    if owner != participant.account_id.to_string() {
        // Not "not yours" but "no such evidence": an id from another account must not be
        // distinguishable from an id that does not exist.
        return Err(Problem::new(
            ProblemType::NotFound,
            "No evidence with that id.",
        ));
    }
    if source.is_some() {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That upload is already complete.",
        ));
    }

    let key = metadata
        .get("uploadKey")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            Problem::new(
                ProblemType::Internal,
                "The evidence row has no upload key; it was not created by this service.",
            )
        })?;
    let declared_bytes = metadata
        .get("declaredBytes")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let declared_type = metadata
        .get("mediaType")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();

    // The check that makes the declaration a promise rather than a claim.
    let Some(object) = storage.head(&key).await.map_err(|error| {
        Problem::new(
            ProblemType::Internal,
            format!("The upload could not be confirmed: {error}"),
        )
    })?
    else {
        return Err(Problem::new(
            ProblemType::Conflict,
            "No object was uploaded to that URL. Send the bytes before completing.",
        ));
    };

    let actual_type = normalise_media_type(&object.content_type);
    let mut problem = None;
    if object.bytes != declared_bytes as u64 {
        problem = Some(format!(
            "The object is {} bytes but {} were declared.",
            object.bytes, declared_bytes
        ));
    } else if object.bytes > MAX_EVIDENCE_BYTES as u64 {
        problem = Some(format!(
            "The object is {} bytes; the limit is {MAX_EVIDENCE_BYTES}.",
            object.bytes
        ));
    } else if actual_type != declared_type {
        problem = Some(format!(
            "The object is {actual_type:?} but {declared_type:?} was declared."
        ));
    } else if !EVIDENCE_MEDIA_TYPES.contains(&actual_type.as_str()) {
        problem = Some(format!(
            "{actual_type:?} is not a media type evidence may be."
        ));
    }

    if let Some(detail) = problem {
        // The object is not what was promised, so it must not stay: it is a file of unknown
        // size and type in a bucket of licence scans, reachable by nothing and costing disk.
        let _ = storage.delete_object(&key).await;
        audit::record(
            &state.pool,
            Some(participant.account_id),
            event::EVIDENCE_UPLOAD_REFUSED,
            serde_json::json!({
                "callsignId": callsign_id,
                "evidenceId": evidence_id,
                "detail": detail,
            }),
        )
        .await;
        // `400`, not `422`: the declaration is part of the request, and the bytes that
        // arrived contradict it. `core`'s problem vocabulary has no `unprocessable`, and
        // inventing one for this alone would be a second spelling of "your request was not
        // what you said it was".
        return Err(Problem::new(ProblemType::ValidationFailed, detail));
    }

    let etag = object.etag.trim_matches('"').to_string();
    let mut completed = metadata;
    if let Some(map) = completed.as_object_mut() {
        map.insert("bytes".into(), serde_json::json!(object.bytes));
        map.insert("mediaType".into(), serde_json::json!(actual_type));
        map.insert(
            "uploadedAt".into(),
            serde_json::json!(chrono::Utc::now().to_rfc3339()),
        );
    }

    sqlx::query(
        "UPDATE callsign_evidence
            SET source = $2, checksum = $3, metadata = $4, updated_at = now()
          WHERE id = $1 AND source IS NULL",
    )
    .bind(evidence_id)
    .bind(&key)
    .bind(&etag)
    .bind(&completed)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    audit::record(
        &state.pool,
        Some(participant.account_id),
        event::EVIDENCE_UPLOADED,
        serde_json::json!({
            "callsignId": callsign_id,
            "evidenceId": evidence_id,
            "bytes": object.bytes,
            "mediaType": actual_type,
        }),
    )
    .await;

    Ok((
        StatusCode::OK,
        Json(EvidenceView {
            id: evidence_id,
            evidence_type,
            status: "pending".to_string(),
            content_type: actual_type,
            bytes: Some(object.bytes as i64),
            uploaded: true,
            uploaded_at: Some(chrono::Utc::now()),
        }),
    )
        .into_response())
}

/// `GET /v1/admin/identity/participants/{accountId}/evidence/{evidenceId}`
///
/// The read that makes a verification mean something: a reviewer opens the scan instead of
/// reading a filename. Short-lived, and the fact that it happened is a `security_event`.
async fn read_evidence(
    State(state): State<AppState>,
    peer: axum::Extension<PeerAddress>,
    headers: HeaderMap,
    Path((account_id, evidence_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(
        &state,
        &principal,
        crate::authority::SCOPE_PARTICIPANTS_MANAGE,
    )
    .await?;
    let storage = state.storage()?.clone();

    let row = sqlx::query_as::<_, (Option<String>, String, String, serde_json::Value, String)>(
        "SELECT e.source, e.evidence_type, e.status, e.metadata, c.account_id::text
           FROM callsign_evidence e
           JOIN callsign c ON c.id = e.callsign_id
          WHERE e.id = $1",
    )
    .bind(evidence_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No evidence with that id."))?;

    let (source, evidence_type, status, metadata, owner) = row;
    if owner != account_id.to_string() {
        return Err(Problem::new(
            ProblemType::NotFound,
            "No evidence with that id.",
        ));
    }
    let Some(key) = source else {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That evidence was declared but never uploaded; there is nothing to open.",
        ));
    };

    // A read URL with the same lifetime rule as an upload's, but shorter and expressed here
    // rather than taken from the upload TTL: the two are different capabilities.
    let url = storage.presign_get_for(
        &key,
        std::time::Duration::from_secs(READ_PRESIGN_TTL_SECONDS as u64),
    );

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::EVIDENCE_VIEWED,
        serde_json::json!({
            "actorId": principal.account_id,
            "accountId": account_id,
            "evidenceId": evidence_id,
            "evidenceType": evidence_type,
        }),
    )
    .await;

    let bytes = metadata.get("bytes").and_then(serde_json::Value::as_i64);
    let content_type = metadata
        .get("mediaType")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();

    Ok(Json(EvidenceLink {
        evidence_id,
        evidence_type,
        status,
        content_type,
        bytes,
        url,
        expires_in_seconds: READ_PRESIGN_TTL_SECONDS,
    })
    .into_response())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceLink {
    evidence_id: Uuid,
    evidence_type: String,
    status: String,
    content_type: String,
    bytes: Option<i64>,
    url: String,
    expires_in_seconds: i64,
}

/// Lowercases a media type and drops any `; charset=…` parameter.
///
/// The parameter is what a browser adds to a `File` upload and what S3 stores verbatim, so
/// `image/jpeg; charset=binary` and `image/jpeg` are the same promise. Refusing the first
/// would be a rule nobody can obey without reading the S3 documentation.
fn normalise_media_type(value: &str) -> String {
    value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an evidence query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_derived_from_identifiers_and_never_from_a_filename() {
        let account = Uuid::nil();
        let callsign = Uuid::from_u128(1);
        let evidence = Uuid::from_u128(2);
        assert_eq!(
            evidence_key(account, callsign, evidence),
            format!("evidence/{account}/{callsign}/{evidence}")
        );
    }

    #[test]
    fn a_media_type_parameter_is_not_a_different_type() {
        assert_eq!(normalise_media_type("image/JPEG"), "image/jpeg");
        assert_eq!(
            normalise_media_type("image/jpeg; charset=binary"),
            "image/jpeg"
        );
        assert_eq!(normalise_media_type(" application/pdf "), "application/pdf");
    }

    #[test]
    fn the_documented_limit_is_the_one_enforced() {
        // object-storage.md says 8 MiB for `evidence/`, and the contract advertises this
        // number. Two places is one place too many, so the test names the dependency.
        assert_eq!(MAX_EVIDENCE_BYTES, 8 * 1024 * 1024);
    }
}
