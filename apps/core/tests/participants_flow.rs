//! The Participants section, driven through the real router against a real PostgreSQL.
//!
//! The acceptance criteria are three, and each is a different kind of claim:
//!
//!   * *"Cursor pagination returns a stable order under concurrent inserts"* — a property
//!     of the query, not of a page size, so it is tested by inserting a row in the middle
//!     of a pagination and checking that nothing that was already read moves.
//!   * *"Verification without a reason returns 400"* — a property of the request shape.
//!   * *"The scope `identity.participants.manage` cannot reach any role-grant endpoint"* —
//!     a property of the **route table**, so it is tested as a 404 on the participants
//!     surface, not as a 403 from a handler.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::{Harness, TEST_SERVICE, TEST_SERVICE_SECRET};
use uuid::Uuid;

/// A harness with an administrator who holds `programme_admin`-like authority.
async fn admin(harness: &Harness, label: &str) -> (Uuid, String) {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;
    (provisioned.account_id, session.cookie)
}

/// A support-only administrator: `support` carries `identity.participants.manage` and
/// nothing else, which is exactly the role the third acceptance criterion is about.
async fn support_only(harness: &Harness, label: &str) -> String {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    sqlx::query("DELETE FROM account_role WHERE account_id = $1")
        .bind(provisioned.account_id)
        .execute(&harness.pool)
        .await
        .expect("narrowing the actor");
    harness
        .grant_directly(provisioned.account_id, "support", None)
        .await;
    harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await
        .cookie
}

async fn list(harness: &Harness, cookie: &str, query: &str) -> (StatusCode, Value) {
    let (status, _, body) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/participants{query}"),
            None,
            &[("cookie", cookie.to_string())],
        )
        .await;
    (status, body)
}

// ── the three acceptance criteria ─────────────────────────────────────────────

#[tokio::test]
async fn cursor_pagination_is_stable_under_concurrent_inserts() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (_, cookie) = admin(&harness, "page-admin").await;

    // A marker unique to this run, carried in every address: the suite shares one database,
    // and paginating the whole table would make the assertions depend on every other test's
    // fixtures. `q` matches display name, address and callsign, so the filter selects
    // exactly this test's rows.
    let marker = format!("pg{}", Uuid::new_v4().simple());

    let mut created = Vec::new();
    for index in 0..6 {
        let email = format!("{marker}-{index}@example.org");
        sqlx::query("UPDATE account SET display_name = $2 WHERE id = $1")
            .bind(harness.participant(&email).await)
            .bind(format!("{marker} {index}"))
            .execute(&harness.pool)
            .await
            .expect("naming the participant");
        let id: Uuid = sqlx::query_scalar("SELECT id FROM account WHERE email = $1::citext")
            .bind(&email)
            .fetch_one(&harness.pool)
            .await
            .expect("the participant");
        created.push(id);
    }

    let (status, first) = list(&harness, &cookie, &format!("?limit=2&q={marker}")).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first_ids: Vec<String> = ids_of(&first);
    assert_eq!(first_ids.len(), 2, "{first}");
    let cursor = first["nextCursor"]
        .as_str()
        .expect("a next cursor")
        .to_string();

    // The concurrent insert: a registration that happens while the reader is between
    // pages. A newest-first list puts it above the cursor, so nothing already read moves.
    let intruder_email = format!("{marker}-intruder@example.org");
    let intruder = harness.participant(&intruder_email).await;
    sqlx::query("UPDATE account SET display_name = $2 WHERE id = $1")
        .bind(intruder)
        .bind(format!("{marker} intruder"))
        .execute(&harness.pool)
        .await
        .expect("naming the intruder");

    let (status, second) = list(
        &harness,
        &cookie,
        &format!("?limit=2&q={marker}&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let second_ids: Vec<String> = ids_of(&second);
    assert_eq!(
        second_ids.len(),
        2,
        "a concurrent insert changed the size of the next page: {second}"
    );
    for id in &second_ids {
        assert!(
            !first_ids.contains(id),
            "an item appeared on two pages: {id} was in {first_ids:?} and {second_ids:?}"
        );
        assert_ne!(
            id,
            &intruder.to_string(),
            "the row inserted mid-pagination appeared below the cursor"
        );
    }

    // The intruder is visible from the top, which is where a newest-first list puts it.
    let (_, fresh) = list(&harness, &cookie, &format!("?limit=1&q={marker}")).await;
    assert_eq!(fresh["items"][0]["id"], intruder.to_string());

    // Walk the remaining pages: every row appears once, and none appears twice.
    let mut seen: Vec<String> = first_ids.clone();
    seen.extend(second_ids.iter().cloned());
    let mut cursor = second["nextCursor"].as_str().map(str::to_string);
    while let Some(next) = cursor {
        let (status, page) = list(
            &harness,
            &cookie,
            &format!("?limit=2&q={marker}&cursor={next}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        for id in ids_of(&page) {
            assert!(
                !seen.contains(&id),
                "{id} appeared twice while walking pages"
            );
            seen.push(id);
        }
        cursor = page["nextCursor"].as_str().map(str::to_string);
    }

    // The walk contains every registration that existed when it started, and **not** the
    // intruder: it was inserted above the cursor while the reader was between pages, and a
    // stable list must not slide it into a page the reader has already passed. It is
    // reachable from the top, which the check above proved.
    for expected in &created {
        assert!(
            seen.contains(&expected.to_string()),
            "participant {expected} was never returned by any page: {seen:?}"
        );
    }
    assert!(
        !seen.contains(&intruder.to_string()),
        "a row inserted above the cursor appeared in a later page: {seen:?}"
    );
    assert_eq!(
        seen.len(),
        created.len(),
        "the walk returned a row that does not belong to this test: {seen:?}"
    );
}

/// The ids on a page, as strings.
fn ids_of(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn a_decision_without_a_reason_is_refused() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (_, cookie) = admin(&harness, "reason-admin").await;

    let email = format!("reason-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;
    let callsign = harness.add_callsign(account, "EA7ABC", "UNVERIFIED").await;

    let path = |decision: &str| {
        format!("/v1/admin/identity/participants/{account}/callsigns/{callsign}/{decision}")
    };

    // No body at all.
    let (status, _, body) = harness
        .send("POST", &path("verify"), None, &[("cookie", cookie.clone())])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["type"], "about:blank#validation-failed");

    // A body with no reason.
    let (status, _, body) = harness
        .send(
            "POST",
            &path("verify"),
            Some(json!({ "validTo": "2028-12-31" })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // A reason that is only whitespace, or too short to say anything.
    for reason in ["", "   ", "ok"] {
        let (status, _, body) = harness
            .send(
                "POST",
                &path("verify"),
                Some(json!({ "reason": reason })),
                &[("cookie", cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "reason {reason:?}: {body}");
    }

    // And the same for a rejection, which is the decision a participant argues with.
    let (status, _, body) = harness
        .send("POST", &path("reject"), None, &[("cookie", cookie.clone())])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Nothing changed: the claim is still open.
    let status_now: String =
        sqlx::query_scalar("SELECT lifecycle_status FROM callsign WHERE id = $1")
            .bind(callsign)
            .fetch_one(&harness.pool)
            .await
            .expect("reading the callsign");
    assert_eq!(status_now, "UNVERIFIED");
}

#[tokio::test]
async fn participants_manage_cannot_reach_a_role_grant_endpoint() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let cookie = support_only(&harness, "scope-support").await;

    let email = format!("scope-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;

    // The participants surface has no role-grant route at all. The 404 is the guarantee:
    // a route that existed and refused would be one an operator could argue with, and one
    // a future refactor could widen by accident.
    let grant_path = format!("/v1/admin/identity/participants/{account}/roles");
    let (status, _, body) = harness
        .send(
            "POST",
            &grant_path,
            Some(json!({ "roleCode": "platform_admin" })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "{grant_path} answered {status}: {body}"
    );

    // A revocation-shaped path too: both halves of a grant would have to exist here to be
    // a way in, and neither does.
    let revoke_path = format!(
        "/v1/admin/identity/participants/{account}/roles/{}",
        Uuid::new_v4()
    );
    let (status, _, body) = harness
        .send("DELETE", &revoke_path, None, &[("cookie", cookie.clone())])
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "{revoke_path} answered {status}: {body}"
    );

    // The Admins surface does exist, and this actor is refused by scope. That 403 is
    // correct for a route that exists: it tells an operator "you are not wrong about the
    // address, you are wrong about the permission", which is the difference between a
    // support ticket and a mystery.
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/admins/{account}/roles"),
            Some(json!({ "roleCode": "platform_admin" })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // And holding participants.manage does not give the actor the Admins list.
    let (status, _, body) = harness
        .send(
            "GET",
            "/v1/admin/identity/admins",
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // What it does allow: the participants list itself.
    let (status, body) = list(&harness, &cookie, &format!("?q={email}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// ── the section's behaviour ───────────────────────────────────────────────────

#[tokio::test]
async fn the_two_identity_lists_are_disjoint() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (admin_id, cookie) = admin(&harness, "disjoint-admin").await;
    let participant_email = format!("disjoint-{}@example.org", Uuid::new_v4());
    let participant = harness.participant(&participant_email).await;

    let (status, body) = list(&harness, &cookie, &format!("?q={participant_email}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["items"].as_array().expect("items").len(),
        1,
        "the participant is missing from the participants list"
    );

    // The administrator is not in the participants list…
    let (status, _, body) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/participants/{}", admin_id),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // …and the participant is not in the admins list or on its detail read.
    let (status, _, body) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/admins/{participant}"),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn verifying_a_callsign_attributes_the_decision_and_accepts_the_evidence() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (admin_id, cookie) = admin(&harness, "verify-admin").await;

    let email = format!("verify-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;
    let callsign = harness.add_callsign(account, "EA7XYZ", "UNVERIFIED").await;
    let evidence = harness.add_evidence(callsign, "licence").await;
    harness.set_primary_callsign(account, callsign).await;

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/callsigns/{callsign}/verify"),
            Some(json!({ "reason": "Licence scan matches, valid to 2028-12-31.", "validTo": "2028-12-31" })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(body["status"], "VERIFIED");
    assert_eq!(body["validTo"], "2028-12-31");
    assert_eq!(
        body["decisionNote"],
        "Licence scan matches, valid to 2028-12-31."
    );
    assert_eq!(body["decidedBy"], admin_id.to_string());
    assert!(body["decidedAt"].is_string());
    assert!(body["verifiedAt"].is_string());

    // The evidence moved with the decision: a reviewer's acceptance is the evidence's.
    let evidence_status: String =
        sqlx::query_scalar("SELECT status FROM callsign_evidence WHERE id = $1")
            .bind(evidence)
            .fetch_one(&harness.pool)
            .await
            .expect("reading evidence");
    assert_eq!(evidence_status, "accepted");

    // The decision is audited with its author and reason.
    let (payload,): (Value,) = sqlx::query_as(
        "SELECT payload FROM security_event
          WHERE account_id = $1 AND event_type = 'identity.callsign_verified'
          ORDER BY occurred_at DESC LIMIT 1",
    )
    .bind(account)
    .fetch_one(&harness.pool)
    .await
    .expect("the audit row");
    assert_eq!(payload["actorId"], admin_id.to_string());
    assert_eq!(payload["value"], "EA7XYZ");

    // Repeating the verification returns the same decision and does not overwrite the
    // reason: the first reviewer's justification is the record.
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/callsigns/{callsign}/verify"),
            Some(json!({ "reason": "A second reviewer, a second opinion." })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["decisionNote"], "Licence scan matches, valid to 2028-12-31.",
        "a repeat replaced the original reason"
    );
}

#[tokio::test]
async fn rejecting_a_callsign_records_the_reason_and_leaves_the_claim_open() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (_, cookie) = admin(&harness, "reject-admin").await;

    let email = format!("reject-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;
    let callsign = harness.add_callsign(account, "EA7REJ", "UNVERIFIED").await;
    let evidence = harness.add_evidence(callsign, "other").await;

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/callsigns/{callsign}/reject"),
            Some(json!({ "reason": "The document is for a different callsign." })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["status"], "UNVERIFIED",
        "a rejection must not verify anything"
    );
    assert_eq!(
        body["decisionNote"],
        "The document is for a different callsign."
    );

    let (evidence_status,): (String,) =
        sqlx::query_as("SELECT status FROM callsign_evidence WHERE id = $1")
            .bind(evidence)
            .fetch_one(&harness.pool)
            .await
            .expect("reading evidence");
    assert_eq!(evidence_status, "rejected");

    // A retired callsign cannot be re-decided: it is history.
    let retired = harness.add_callsign(account, "EA7OLD", "RETIRED").await;
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/callsigns/{retired}/verify"),
            Some(json!({ "reason": "Trying to revive a retired callsign." })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn a_callsign_decision_needs_no_freshness_prompt_but_closing_an_account_does() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (_, cookie) = admin(&harness, "freshness-admin").await;
    let email = format!("freshness-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;
    let callsign = harness.add_callsign(account, "EA7FRS", "UNVERIFIED").await;
    // The evidence a review would be looking at. This test is about freshness, and since X23
    // a verification without uploaded evidence is refused — so the fixture has to be one a
    // reviewer could legitimately decide.
    sqlx::query(
        "INSERT INTO callsign_evidence (id, callsign_id, evidence_type, source)
         VALUES ($1, $2, 'licence', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(callsign)
    .bind(format!("evidence/{account}/{callsign}/fixture"))
    .execute(&harness.pool)
    .await
    .expect("inserting the evidence a reviewer would read");

    // Routine review: no re-authentication needed.
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/callsigns/{callsign}/verify"),
            Some(json!({ "reason": "Checked the licence against the official listing." })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Closing an account: the session must be fresh.
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/deactivate"),
            Some(json!({ "reason": "Requested by the holder." })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["type"], "about:blank#reauth-required");
}

#[tokio::test]
async fn closing_an_account_revokes_its_sessions_and_publishes_the_event() {
    let Some(harness) = Harness::new().await else {
        return;
    };

    // The account has a live session, so the revocation has something to prove.
    let email = format!("close-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;
    let session_token = uuid_token(&harness, account).await;

    let (admin_id, cookie) = admin(&harness, "close-admin").await;
    harness
        .make_fresh(
            &cookie,
            "an-administrator-passphrase",
            admin_secret(&harness, admin_id).await.as_str(),
        )
        .await;

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/deactivate"),
            Some(json!({ "reason": "Requested by the holder." })),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "closed");

    // The session is gone, in the database, not merely hidden.
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_session WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(account)
    .fetch_one(&harness.pool)
    .await
    .expect("counting sessions");
    assert_eq!(open, 0, "the closed account still has an open session");
    let _ = session_token;

    // The event carries the reason, which is what a consumer detaching its copies needs.
    // By subject: these tests share a database and run in parallel, and "the newest closed
    // account" is very capable of being somebody else's.
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM ops.outbox_event
          WHERE type = 'core.account.closed.v1' AND subject = $1
          ORDER BY seq DESC LIMIT 1",
    )
    .bind(format!("account:{account}"))
    .fetch_one(&harness.pool)
    .await
    .expect("the closed event");
    assert_eq!(payload["data"]["accountId"], account.to_string());
    assert_eq!(payload["data"]["reason"], "Requested by the holder.");

    // Closing again is a no-op that publishes nothing new.
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.outbox_event")
        .fetch_one(&harness.pool)
        .await
        .expect("counting events");
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/deactivate"),
            Some(json!({})),
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.outbox_event")
        .fetch_one(&harness.pool)
        .await
        .expect("counting events");
    assert_eq!(before, after, "a second close published a second event");

    // And there is no delete: the path exists for reading, and `DELETE` is not a method it
    // accepts. 405 is the honest observable — the route is there and the verb is not —
    // where a 404 would mean the path did not exist at all.
    let (status, _, _) = harness
        .send(
            "DELETE",
            &format!("/v1/admin/identity/participants/{account}"),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(
        status,
        StatusCode::METHOD_NOT_ALLOWED,
        "a delete route exists for participants"
    );

    let still_there: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM account WHERE id = $1)")
            .bind(account)
            .fetch_one(&harness.pool)
            .await
            .expect("reading the account");
    assert!(still_there);

    // Reopening restores it.
    harness
        .make_fresh(
            &cookie,
            "an-administrator-passphrase",
            admin_secret(&harness, admin_id).await.as_str(),
        )
        .await;
    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/reactivate"),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "active");
}

#[tokio::test]
async fn the_detail_shows_evidence_and_the_unreachable_address_state() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (_, cookie) = admin(&harness, "detail-admin").await;

    let email = format!("bounce-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;
    let callsign = harness.add_callsign(account, "EA7BNC", "UNVERIFIED").await;
    harness.add_evidence(callsign, "licence").await;
    // The panel's question is about an address that cannot be reached *and* has not been
    // confirmed, which is the state a support ticket arrives in.
    sqlx::query("UPDATE account SET email_verified = false WHERE id = $1")
        .bind(account)
        .execute(&harness.pool)
        .await
        .expect("marking the address unverified");

    // A hard bounce: the address is on the suppression list.
    sqlx::query("INSERT INTO email_suppression (email, reason) VALUES ($1::citext, 'hard_bounce')")
        .bind(&email)
        .execute(&harness.pool)
        .await
        .expect("suppressing the address");

    let (status, _, body) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/participants/{account}"),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["emailBounced"], true);
    assert_eq!(body["emailVerified"], false);

    let callsigns = body["callsigns"].as_array().expect("callsigns");
    assert_eq!(callsigns.len(), 1);
    let evidence = callsigns[0]["evidence"].as_array().expect("evidence");
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0]["evidenceType"], "licence");
    assert_eq!(evidence[0]["status"], "pending");
    assert_eq!(
        evidence[0]["hasObject"], true,
        "the reviewer has to know whether there is a document to look at"
    );

    // The list filter finds the unreachable address, which is the panel's job.
    let (status, body) = list(&harness, &cookie, "?emailState=bounced&limit=100").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|item| item["id"] == account.to_string()),
        "the bounced address is missing from the bounced filter"
    );
}

#[tokio::test]
async fn resending_a_verification_queues_it_and_stores_no_token_in_the_clear() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (_, cookie) = admin(&harness, "resend-admin").await;
    let email = format!("resend-{}@example.org", Uuid::new_v4());
    let account = harness.participant(&email).await;
    // A pending account: the harness's default participant is already verified, and the
    // endpoint's whole reason to exist is the unverified one.
    sqlx::query("UPDATE account SET email_verified = false, status = 'pending' WHERE id = $1")
        .bind(account)
        .execute(&harness.pool)
        .await
        .expect("marking the account unverified");

    let (status, _, body) = harness
        .send(
            "POST",
            &format!("/v1/admin/identity/participants/{account}/resend-verification"),
            None,
            &[("cookie", cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(
        body["status"], "queued",
        "the response must not claim delivery"
    );

    // The ledger row exists, the token is hashed, and the event is enqueued.
    let notification: (String, String) = sqlx::query_as(
        "SELECT template, status FROM notification WHERE account_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(account)
    .fetch_one(&harness.pool)
    .await
    .expect("the notification row");
    assert_eq!(notification.0, "account-verify.v1");
    assert_eq!(notification.1, "queued");

    let hash: String = sqlx::query_scalar(
        "SELECT token_hash FROM verification_token WHERE account_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(account)
    .fetch_one(&harness.pool)
    .await
    .expect("the verification token");
    assert_eq!(
        hash.len(),
        64,
        "the token is stored as a SHA-256, not as itself"
    );

    // By subject, so a notification queued by another test running in parallel cannot be
    // mistaken for this account's.
    let event_type: String = sqlx::query_scalar(
        "SELECT type FROM ops.outbox_event
          WHERE type = 'core.notification.requested.v1' AND subject = $1
          ORDER BY seq DESC LIMIT 1",
    )
    .bind(format!("account:{account}"))
    .fetch_one(&harness.pool)
    .await
    .expect("the notification event");
    assert_eq!(event_type, "core.notification.requested.v1");
}

#[tokio::test]
async fn the_section_requires_its_own_scope() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    // An administrator whose only scope is `programmes.manage`.
    let email = Harness::email("wrong-scope");
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    sqlx::query("DELETE FROM account_role WHERE account_id = $1")
        .bind(provisioned.account_id)
        .execute(&harness.pool)
        .await
        .expect("narrowing the actor");
    harness
        .grant_directly(provisioned.account_id, "programme_admin", None)
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;

    let (status, body) = list(&harness, &session.cookie, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("identity.participants.manage"),
        "{body}"
    );
}

/// A service credential must not be a substitute for an administrator session here, even
/// though the same secret opens `/internal/authorize`.
#[tokio::test]
async fn a_service_token_cannot_read_the_participants_section() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (_, _, body) = harness
        .send(
            "POST",
            "/internal/token",
            Some(json!({ "service": TEST_SERVICE, "secret": TEST_SERVICE_SECRET })),
            &[],
        )
        .await;
    let token = body["accessToken"]
        .as_str()
        .expect("a service token")
        .to_string();

    let (status, _, _) = harness
        .send(
            "GET",
            "/v1/admin/identity/participants",
            None,
            &[("authorization", format!("Bearer {token}"))],
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// Creates an open session for a participant, so a closure has one to revoke.
async fn uuid_token(harness: &Harness, account: Uuid) -> String {
    // A distinct hash per call: the column is unique, and two closures in one run would
    // otherwise collide on a constant.
    let uuid_int = Uuid::new_v4().as_u128();
    sqlx::query(
        "INSERT INTO auth_session (id, account_id, audience, refresh_token_hash, access_jti,
                                   expires_at, absolute_expires_at)
         VALUES ($1, $2, 'participant', $3, $4, now() + interval '1 hour', now() + interval '8 hours')",
    )
    .bind(Uuid::new_v4())
    .bind(account)
    .bind(format!("{:064x}", uuid_int))
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("creating a participant session");
    "session".to_string()
}

/// The TOTP secret of a provisioned administrator, read back from its own record.
///
/// `provision` returns it once, but the helper that needs it later does not have it, so a
/// test that needs to re-authenticate an administrator created in another function keeps
/// the secret beside the id. This is the lookup that makes that unnecessary for closures.
async fn admin_secret(harness: &Harness, account_id: Uuid) -> String {
    use myota_core::secretbox;
    let reference: String =
        sqlx::query_scalar("SELECT secret_ref FROM account_mfa WHERE account_id = $1")
            .bind(account_id)
            .fetch_one(&harness.pool)
            .await
            .expect("the factor");
    let sealed = secretbox::open(&harness.config.mfa_key, &reference).expect("opening the seed");
    String::from_utf8(sealed).expect("utf-8")
}

/// Reopening a closed account must not skip verification.
///
/// A closed account came from `pending` or `active` and the schema keeps no memory of which,
/// so the address decides. Reopening an unverified account straight to `active` would hand
/// out a working account whose address nobody has proved they can read — the one thing
/// registration exists to prevent.
#[tokio::test]
async fn reopening_a_closed_account_returns_it_to_the_state_its_address_earns() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (admin_id, cookie) = admin(&harness, "reopen-state").await;
    let secret = admin_secret(&harness, admin_id).await;

    // One verified account and one that never confirmed its address.
    let verified_email = format!("reopen-verified-{}@example.org", Uuid::new_v4());
    let verified = harness.participant(&verified_email).await;

    let unverified_email = format!("reopen-unverified-{}@example.org", Uuid::new_v4());
    let unverified = harness.participant(&unverified_email).await;
    sqlx::query("UPDATE account SET email_verified = false, status = 'pending' WHERE id = $1")
        .bind(unverified)
        .execute(&harness.pool)
        .await
        .expect("marking the address unconfirmed");

    for account in [verified, unverified] {
        harness
            .make_fresh(&cookie, "an-administrator-passphrase", &secret)
            .await;
        let (status, _, body) = harness
            .send(
                "POST",
                &format!("/v1/admin/identity/participants/{account}/deactivate"),
                Some(json!({ "reason": "Closing to test the reopen." })),
                &[("cookie", cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "closed");

        harness
            .make_fresh(&cookie, "an-administrator-passphrase", &secret)
            .await;
        let (status, _, body) = harness
            .send(
                "POST",
                &format!("/v1/admin/identity/participants/{account}/reactivate"),
                None,
                &[("cookie", cookie.clone())],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let expected = if account == verified {
            "active"
        } else {
            "pending"
        };
        assert_eq!(
            body["status"], expected,
            "the reopened account has the wrong status: {body}"
        );
    }
}
