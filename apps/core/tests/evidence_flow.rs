//! Callsign evidence: declare, upload, complete, read, and the rule that a verification
//! needs something to have verified.
//!
//! These tests exist because the defect X23 records was not a missing function — it was a
//! field a client filled in. `evidenceObjectKey` accepted anything, so a callsign could be
//! `VERIFIED` against a filename. The properties that stop that are properties of a
//! conversation with storage, so the tests run against a fake S3 over a real socket.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::{bearer, FakeS3, Harness, TEST_RECORDS_BUCKET};
use uuid::Uuid;

/// A participant, signed in, with one unverified callsign.
async fn participant_with_callsign(harness: &Harness, label: &str) -> (Uuid, String, Uuid) {
    let email = Harness::email(label);
    let account_id = harness.participant(&email).await;
    let session = harness
        .sign_in_participant(&email, "a-participant-passphrase")
        .await;
    let callsign_id = harness
        .add_callsign(account_id, "EA7KLK", "UNVERIFIED")
        .await;
    (account_id, session.token, callsign_id)
}

/// An administrator who holds `identity.participants.manage`, signed in.
///
/// The cookie rather than a bearer token because `provision` grants `platform_admin`, whose
/// scopes cover the participants section, and the sign-in flow is the one that issues a
/// session the audit trail can attribute.
async fn admin_cookie(harness: &Harness, label: &str) -> String {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;
    session.cookie
}

fn jpeg() -> Vec<u8> {
    // The bytes do not matter to the fake; the declared type and length do.
    vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4]
}

/// Puts the bytes at a presigned URL, the way a browser would.
async fn put_to(url: &str, bytes: &[u8], content_type: &str) -> StatusCode {
    let response = reqwest::Client::new()
        .put(url)
        .header("content-type", content_type)
        .body(bytes.to_vec())
        .send()
        .await
        .expect("uploading to the presigned URL");
    StatusCode::from_u16(response.status().as_u16()).expect("a status code")
}

async fn declare(
    harness: &Harness,
    token: &str,
    callsign_id: Uuid,
    body: Value,
) -> (StatusCode, Value) {
    let (status, _, value) = harness
        .send(
            "POST",
            &format!("/v1/me/callsigns/{callsign_id}/evidence"),
            Some(body),
            &[bearer(token)],
        )
        .await;
    (status, value)
}

// ── the round trip ────────────────────────────────────────────────────────────

/// The acceptance criterion: declare → presigned `PUT` → complete, and the key that ends up
/// in `source` is the one the service chose, not one the client named.
#[tokio::test]
async fn an_evidence_upload_round_trips_and_the_key_is_the_services() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let fake = harness.s3.clone().expect("a fake S3");
    let (account_id, token, callsign_id) = participant_with_callsign(&harness, "evidence").await;
    let bytes = jpeg();

    let (status, ticket) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": bytes.len() }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");

    let evidence_id = ticket["evidenceId"].as_str().expect("an evidence id");
    let upload_url = ticket["uploadUrl"].as_str().expect("an upload URL");
    assert!(
        upload_url.starts_with(&fake.url),
        "the URL is signed for the host the test can reach: {upload_url}"
    );

    // The row exists and is a *declaration*: no source yet, so nothing can verify on it.
    let source: Option<String> =
        sqlx::query_scalar("SELECT source FROM callsign_evidence WHERE id = $1")
            .bind(Uuid::parse_str(evidence_id).unwrap())
            .fetch_one(&harness.pool)
            .await
            .expect("the evidence row");
    assert!(source.is_none(), "a declaration is not evidence");

    assert_eq!(
        put_to(upload_url, &bytes, "image/jpeg").await,
        StatusCode::OK
    );

    let (status, _, completed) = harness
        .send(
            "POST",
            &format!("/v1/me/callsigns/{callsign_id}/evidence/{evidence_id}/complete"),
            None,
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["uploaded"], true, "{completed}");
    assert_eq!(completed["bytes"].as_u64(), Some(bytes.len() as u64));
    assert_eq!(completed["contentType"], "image/jpeg");

    // The key is `evidence/<account>/<callsign>/<evidence>`, chosen by the service.
    let stored = format!("evidence/{account_id}/{callsign_id}/{evidence_id}");
    let source: Option<String> =
        sqlx::query_scalar("SELECT source FROM callsign_evidence WHERE id = $1")
            .bind(Uuid::parse_str(evidence_id).unwrap())
            .fetch_one(&harness.pool)
            .await
            .expect("the evidence row");
    assert_eq!(source.as_deref(), Some(stored.as_str()));
    assert!(
        fake.object(TEST_RECORDS_BUCKET, &stored).is_some(),
        "the bytes are where the row says: {:?}",
        fake.keys(TEST_RECORDS_BUCKET)
    );

    // And completing twice is a conflict: one object, one completion.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/me/callsigns/{callsign_id}/evidence/{evidence_id}/complete"),
            None,
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
}

/// A declaration nobody uploaded is refused at completion, and leaves no evidence behind.
#[tokio::test]
async fn completing_without_uploading_is_refused() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let (_, token, callsign_id) = participant_with_callsign(&harness, "no-upload").await;

    let (status, ticket) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": 8 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let evidence_id = ticket["evidenceId"].as_str().expect("an id");

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/me/callsigns/{callsign_id}/evidence/{evidence_id}/complete"),
            None,
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("No object"),
        "{problem}"
    );
}

// ── what the declaration is checked against ──────────────────────────────────

/// The declaration is a promise the server checks: a different media type deletes the object.
#[tokio::test]
async fn an_object_that_is_not_what_was_declared_is_deleted_and_refused() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let fake = harness.s3.clone().expect("a fake S3");
    let (account_id, token, callsign_id) = participant_with_callsign(&harness, "wrong-type").await;
    let bytes = jpeg();

    let (status, ticket) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": bytes.len() }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let evidence_id = ticket["evidenceId"].as_str().expect("an id");

    // A JPEG declaration, an HTML file of the declared length uploaded. The length is
    // honoured so that the *type* is what fails: with a size mismatch too, the refusal would
    // name the size and this test would pass while proving the wrong check.
    let html = b"<html>nope!</html>"; // 17 bytes; padded to the declared length below
    let mut payload = html.to_vec();
    payload.resize(bytes.len(), b' ');
    assert_eq!(payload.len(), bytes.len());

    assert_eq!(
        put_to(
            ticket["uploadUrl"].as_str().expect("a URL"),
            &payload,
            "text/html"
        )
        .await,
        StatusCode::OK
    );

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/me/callsigns/{callsign_id}/evidence/{evidence_id}/complete"),
            None,
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("text/html"),
        "the refusal names what arrived: {problem}"
    );

    // The object was deleted, not left in a bucket of licence scans.
    let stored = format!("evidence/{account_id}/{callsign_id}/{evidence_id}");
    assert!(
        fake.object(TEST_RECORDS_BUCKET, &stored).is_none(),
        "an object that is not what was declared is removed: {:?}",
        fake.keys(TEST_RECORDS_BUCKET)
    );
    let source: Option<String> =
        sqlx::query_scalar("SELECT source FROM callsign_evidence WHERE id = $1")
            .bind(Uuid::parse_str(evidence_id).unwrap())
            .fetch_one(&harness.pool)
            .await
            .expect("the row");
    assert!(source.is_none(), "a refused upload is not evidence");
}

/// The size is checked against what storage reports, not against the declaration.
#[tokio::test]
async fn an_object_of_the_wrong_size_is_refused() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let (_, token, callsign_id) = participant_with_callsign(&harness, "wrong-size").await;
    let bytes = jpeg();

    let (status, ticket) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": 4096 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");

    assert_eq!(
        put_to(
            ticket["uploadUrl"].as_str().expect("a URL"),
            &bytes,
            "image/jpeg"
        )
        .await,
        StatusCode::OK
    );

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!(
                "/v1/me/callsigns/{callsign_id}/evidence/{}/complete",
                ticket["evidenceId"].as_str().unwrap()
            ),
            None,
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("4096"),
        "the refusal says what was declared: {problem}"
    );
}

// ── what a participant may declare ───────────────────────────────────────────

#[tokio::test]
async fn a_media_type_evidence_may_not_be_is_refused_at_declaration() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let (_, token, callsign_id) = participant_with_callsign(&harness, "bad-type").await;

    let (status, problem) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "text/html", "bytes": 10 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("image/jpeg"),
        "the refusal lists what is accepted: {problem}"
    );
}

#[tokio::test]
async fn a_declaration_over_the_limit_is_refused_before_any_upload() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let (_, token, callsign_id) = participant_with_callsign(&harness, "too-big").await;

    let (status, problem) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": 9 * 1024 * 1024 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("8388608"),
        "the refusal names the ceiling: {problem}"
    );
}

/// One participant cannot touch another's evidence, and cannot tell it exists.
#[tokio::test]
async fn another_participants_evidence_is_indistinguishable_from_nothing() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let (_, owner_token, owner_callsign) = participant_with_callsign(&harness, "owner").await;
    let (status, ticket) = declare(
        &harness,
        &owner_token,
        owner_callsign,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": 8 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let evidence_id = ticket["evidenceId"].as_str().expect("an id");

    // A second participant, with their own callsign.
    let (_, intruder_token, intruder_callsign) =
        participant_with_callsign(&harness, "intruder").await;

    // On their own callsign, the other account's evidence id does not exist.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/me/callsigns/{intruder_callsign}/evidence/{evidence_id}/complete"),
            None,
            &[bearer(&intruder_token)],
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");

    // And they cannot declare evidence on the owner's callsign either.
    let (status, problem) = declare(
        &harness,
        &intruder_token,
        owner_callsign,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": 8 }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");
}

// ── the read a reviewer needs ────────────────────────────────────────────────

/// The read that makes verification mean something — and the refusals around it.
#[tokio::test]
async fn a_reviewer_can_open_uploaded_evidence_and_only_then() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let fake = harness.s3.clone().expect("a fake S3");
    let (account_id, token, callsign_id) = participant_with_callsign(&harness, "reviewer").await;
    let bytes = jpeg();

    let (status, ticket) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": bytes.len() }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let evidence_id = ticket["evidenceId"].as_str().expect("an id");

    // Declared but not uploaded: nothing to open, and the refusal says so.
    let cookie = admin_cookie(&harness, "evidence-admin").await;
    let (status, _, problem) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/participants/{account_id}/evidence/{evidence_id}"),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    assert_eq!(
        put_to(
            ticket["uploadUrl"].as_str().expect("a URL"),
            &bytes,
            "image/jpeg"
        )
        .await,
        StatusCode::OK
    );
    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/me/callsigns/{callsign_id}/evidence/{evidence_id}/complete"),
            None,
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, link) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/participants/{account_id}/evidence/{evidence_id}"),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{link}");
    let url = link["url"].as_str().expect("a URL");
    assert!(url.starts_with(&fake.url), "{url}");
    assert_eq!(link["expiresInSeconds"], 300);

    // The URL works, which is the whole point of the endpoint.
    let response = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .expect("reading the presigned URL");
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(response.bytes().await.expect("bytes").len(), bytes.len());

    // The read is a security event: "who looked at this licence scan" has an answer.
    let views: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM security_event
          WHERE event_type = 'identity.evidence_viewed'
            AND payload ->> 'evidenceId' = $1",
    )
    .bind(evidence_id)
    .fetch_one(&harness.pool)
    .await
    .expect("counting the audit rows");
    assert_eq!(views, 1, "one read, one event");
}

/// A participant's own session cannot reach the administrator's read.
#[tokio::test]
async fn the_evidence_read_is_administrator_only() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let (account_id, token, callsign_id) = participant_with_callsign(&harness, "not-admin").await;

    let (status, ticket) = declare(
        &harness,
        &token,
        callsign_id,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": 8 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let evidence_id = ticket["evidenceId"].as_str().expect("an id");

    let (status, _, _) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/participants/{account_id}/evidence/{evidence_id}"),
            None,
            &[bearer(&token)],
        )
        .await;
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "a participant token is refused on an administrator route: {status}"
    );
}

// ── the rule X23 is really about ─────────────────────────────────────────────

/// A verification without uploaded evidence is refused, and the override is recorded.
#[tokio::test]
async fn a_verification_without_uploaded_evidence_is_refused_unless_overridden() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let (account_id, _token, callsign_id) = participant_with_callsign(&harness, "verify").await;
    let cookie = admin_cookie(&harness, "evidence-admin").await;

    // The callsign exists and nothing was uploaded.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account_id}/callsigns/{callsign_id}/verify"),
            Some(json!({ "reason": "looks fine to me" })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["type"], "about:blank#evidence-missing", "{problem}");

    // Still unverified: the refused decision changed nothing.
    let lifecycle: String =
        sqlx::query_scalar("SELECT lifecycle_status FROM callsign WHERE id = $1")
            .bind(callsign_id)
            .fetch_one(&harness.pool)
            .await
            .expect("the callsign");
    assert_eq!(lifecycle, "UNVERIFIED");

    // The override is explicit and audited.
    let (status, _, verified) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account_id}/callsigns/{callsign_id}/verify"),
            Some(json!({
                "reason": "checked the regulator's public listing, 2026-12-01",
                "allowWithoutEvidence": true,
            })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{verified}");

    let overrides: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM security_event
          WHERE event_type = 'identity.callsign_verified_without_evidence'
            AND payload ->> 'callsignId' = $1",
    )
    .bind(callsign_id.to_string())
    .fetch_one(&harness.pool)
    .await
    .expect("counting the audit rows");
    assert_eq!(overrides, 1, "the override is recorded, not silent");

    // An uploaded evidence row makes the ordinary path work with no override.
    let (account_two, token_two, callsign_two) =
        participant_with_callsign(&harness, "verify-with").await;
    let bytes = jpeg();
    let (status, ticket) = declare(
        &harness,
        &token_two,
        callsign_two,
        json!({ "evidenceType": "licence", "contentType": "image/jpeg", "bytes": bytes.len() }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    assert_eq!(
        put_to(
            ticket["uploadUrl"].as_str().expect("a URL"),
            &bytes,
            "image/jpeg"
        )
        .await,
        StatusCode::OK
    );
    let (status, _, _) = harness
        .send(
            "POST",
            &format!(
                "/v1/me/callsigns/{callsign_two}/evidence/{}/complete",
                ticket["evidenceId"].as_str().unwrap()
            ),
            None,
            &[bearer(&token_two)],
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, verified) = harness
        .send(
            "POST",
            &format!(
                "/v1/admin/identity/participants/{account_two}/callsigns/{callsign_two}/verify"
            ),
            Some(json!({ "reason": "licence scan matches the regulator's record" })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{verified}");

    let ordinary: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM security_event
          WHERE event_type = 'identity.callsign_verified'
            AND payload ->> 'callsignId' = $1",
    )
    .bind(callsign_two.to_string())
    .fetch_one(&harness.pool)
    .await
    .expect("counting the audit rows");
    assert_eq!(ordinary, 1);
}

/// The old field is gone from the contract, so a client cannot name an object at all.
#[tokio::test]
async fn a_client_supplied_evidence_key_is_not_accepted_by_the_callsign_create() {
    let Some(harness) = Harness::with_storage().await else {
        return;
    };
    let email = Harness::email("no-key");
    let account = harness.participant(&email).await;
    let session = harness
        .sign_in_participant(&email, "a-participant-passphrase")
        .await;

    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/me/callsigns",
            Some(json!({
                "value": "EA7ABC",
                "evidenceType": "licence",
                "evidenceObjectKey": "certificates/somebody-elses-award",
            })),
            &[bearer(&session.token)],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // The unknown fields were ignored, and no evidence row was created: the claim exists and
    // nothing claims it is proven.
    let evidence: i64 =
        sqlx::query_scalar("SELECT count(*) FROM callsign_evidence WHERE callsign_id = $1")
            .bind(Uuid::parse_str(body["id"].as_str().expect("an id")).unwrap())
            .fetch_one(&harness.pool)
            .await
            .expect("counting evidence");
    assert_eq!(evidence, 0, "creating a claim creates no evidence");

    let _ = account;
    let _: Option<FakeS3> = harness.s3.clone();
}
