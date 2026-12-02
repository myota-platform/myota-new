//! The core administration reads (A16): the notification ledger, the suppression list, an
//! administrator's own sessions, and the audit trail.
//!
//! The properties worth holding are the ones that make each surface *usable* rather than
//! merely present:
//!
//!   * a suppressed address cannot be sent to — the worker asks the same function the
//!     suppression endpoint writes to, so the test drives that function;
//!   * a redriven notification is queued again **with its attempt count intact**, and a
//!     replay of the same `Idempotency-Key` queues nothing;
//!   * revoking an administrator's session refuses its access token on the next request;
//!   * the audit read answers "what happened to this account", which is what the table was
//!     built for and what nothing could ask before.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::json;
use support::Harness;
use uuid::Uuid;

/// A platform administrator: the role that holds `audit.read` and `identity.admins.manage`.
async fn platform_admin(harness: &Harness, label: &str) -> (String, String) {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;
    (session.cookie, session.token)
}

/// An administrator reduced to one role, which is how a scope is isolated.
async fn with_role(harness: &Harness, label: &str, role: &str) -> String {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    sqlx::query(
        "UPDATE account_role SET role_code = $2, updated_at = now()
          WHERE account_id = (SELECT id FROM account WHERE email = $1)",
    )
    .bind(&email)
    .bind(role)
    .execute(&harness.pool)
    .await
    .expect("reducing the role to one");
    harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await
        .cookie
}

fn cookie(cookie: &str) -> Vec<(&'static str, String)> {
    vec![("cookie", cookie.to_string())]
}

#[tokio::test]
async fn a_suppressed_address_cannot_be_sent_to_and_releasing_it_lets_mail_flow() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (admin, _) = platform_admin(&harness, "suppress-admin").await;
    let address = Harness::email("suppressed-recipient");

    let (status, _, created) = harness
        .send(
            "POST",
            "/v1/admin/email-suppressions",
            Some(json!({ "email": address, "reason": "manual" })),
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["email"], address);
    assert_eq!(created["reason"], "manual");
    assert!(created["releasedAt"].is_null(), "{created}");

    // The worker's own predicate, not a re-implementation: if these two disagree, mail keeps
    // going to a bounced address while the console says it is blocked.
    assert!(
        myota_core::notifications::is_suppressed(&harness.pool, &address)
            .await
            .expect("asking the suppression predicate"),
        "a suppressed address must read as suppressed to the delivery path"
    );

    let (status, _, page) = harness
        .send("GET", "/v1/admin/email-suppressions", None, &cookie(&admin))
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let listed: Vec<&str> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["email"].as_str())
        .collect();
    assert!(listed.contains(&address.as_str()), "{page}");

    // Suppressing twice leaves one row: the address is the primary key.
    let (status, _, again) = harness
        .send(
            "POST",
            "/v1/admin/email-suppressions",
            Some(json!({ "email": address, "reason": "complaint" })),
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM email_suppression WHERE email = $1")
        .bind(&address)
        .fetch_one(&harness.pool)
        .await
        .expect("counting suppressions");
    assert_eq!(rows, 1, "an address is one row whatever its reason");

    let (status, _, _) = harness
        .send(
            "DELETE",
            &format!("/v1/admin/email-suppressions/{address}"),
            None,
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        !myota_core::notifications::is_suppressed(&harness.pool, &address)
            .await
            .expect("asking the suppression predicate"),
        "a released suppression must stop blocking mail"
    );

    // Released, not deleted: the history of why an account missed mail survives.
    let released: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT released_at FROM email_suppression WHERE email = $1")
            .bind(&address)
            .fetch_one(&harness.pool)
            .await
            .expect("reading the row");
    assert!(released.is_some(), "the row stays, with a release date");
}

#[tokio::test]
async fn a_redrive_queues_a_job_and_leaves_the_attempt_count_alone() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (admin, _) = platform_admin(&harness, "redrive-admin").await;

    let notification_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO notification (id, template, channel, payload, status, attempts, failure_reason)
         VALUES ($1, 'account-verify.v1', 'email', $2, 'dead', 8, 'smtp refused')",
    )
    .bind(notification_id)
    .bind(json!({ "to": "exhausted@example.org" }))
    .execute(&harness.pool)
    .await
    .expect("a dead notification");

    // Unique per run: the scratch database keeps `ops.idempotency_record` between runs, and a
    // fixed key would make the second run of this test a replay of the first.
    let key = format!("redrive-{}", Uuid::new_v4());
    let (status, _, accepted) = harness
        .send(
            "POST",
            &format!("/v1/admin/notifications/{notification_id}/redrive"),
            None,
            &[("cookie", admin.clone()), ("idempotency-key", key.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    assert_eq!(accepted["accepted"], true);

    let (status_now, attempts, jobs): (String, i32, i64) = sqlx::query_as(
        "SELECT n.status, n.attempts,
                (SELECT count(*) FROM ops.job
                  WHERE kind = 'notification.send'
                    AND payload->>'notificationId' = n.id::text)
           FROM notification n WHERE n.id = $1",
    )
    .bind(notification_id)
    .fetch_one(&harness.pool)
    .await
    .expect("reading the notification and its jobs");
    assert_eq!(status_now, "queued");
    assert_eq!(
        attempts, 8,
        "the attempt ceiling is what stops an infinite retry; a redrive must not reset it"
    );
    assert_eq!(jobs, 1, "one job, for the one redrive");

    // The replay: same key, same request, no second job.
    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/admin/notifications/{notification_id}/redrive"),
            None,
            &[("cookie", admin.clone()), ("idempotency-key", key.clone())],
        )
        .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "a replay answers as the first did"
    );
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.job
          WHERE kind = 'notification.send' AND payload->>'notificationId' = $1",
    )
    .bind(notification_id.to_string())
    .fetch_one(&harness.pool)
    .await
    .expect("counting jobs");
    assert_eq!(jobs, 1, "a double-click must not send a second copy");

    // The same key for a different notification is a different operation, not a replay.
    let other = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO notification (id, template, channel, payload, status, attempts)
         VALUES ($1, 'account-verify.v1', 'email', '{}'::jsonb, 'failed', 2)",
    )
    .bind(other)
    .execute(&harness.pool)
    .await
    .expect("a failed notification");
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/notifications/{other}/redrive"),
            None,
            &[("cookie", admin.clone()), ("idempotency-key", key.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["type"], "about:blank#idempotency-key-reused");

    // A request with no key at all is refused: this is the endpoint where a double submit is
    // a second email in somebody's inbox.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/notifications/{other}/redrive"),
            None,
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
}

#[tokio::test]
async fn a_delivered_notification_is_not_redriven() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (admin, _) = platform_admin(&harness, "redrive-delivered").await;
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO notification (id, template, channel, payload, status, attempts, sent_at)
         VALUES ($1, 'account-verify.v1', 'email', '{}'::jsonb, 'delivered', 1, now())",
    )
    .bind(id)
    .execute(&harness.pool)
    .await
    .expect("a delivered notification");

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/notifications/{id}/redrive"),
            None,
            &[
                ("cookie", admin),
                ("idempotency-key", format!("delivered-{}", Uuid::new_v4())),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or("")
            .contains("delivered"),
        "the refusal says why: {problem}"
    );
}

#[tokio::test]
async fn the_ledger_and_one_notification_are_readable_with_their_attempts() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let (admin, _) = platform_admin(&harness, "ledger-admin").await;

    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO notification (id, template, channel, payload, status, attempts, failure_reason, provider_id)
         VALUES ($1, 'password-reset.v1', 'email', $2, 'delivered', 2, NULL, 'smtp-1')",
    )
    .bind(id)
    .bind(json!({ "to": "reader@example.org" }))
    .execute(&harness.pool)
    .await
    .expect("a notification");
    for (attempt, outcome, response) in [
        (1, "transient_failure", "450 try later"),
        (2, "accepted", "250 queued"),
    ] {
        sqlx::query(
            "INSERT INTO notification_delivery_attempt
                 (id, notification_id, attempt, outcome, provider_response)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::new_v4())
        .bind(id)
        .bind(attempt)
        .bind(outcome)
        .bind(response)
        .execute(&harness.pool)
        .await
        .expect("an attempt");
    }

    let (status, _, page) = harness
        .send(
            "GET",
            "/v1/admin/notifications?template=password-reset.v1",
            None,
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let row = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == id.to_string())
        .unwrap_or_else(|| panic!("the notification is in the page: {page}"));
    assert_eq!(row["status"], "delivered");

    let (status, _, detail) = harness
        .send(
            "GET",
            &format!("/v1/admin/notifications/{id}"),
            None,
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["to"], "reader@example.org");
    assert_eq!(detail["providerId"], "smtp-1");
    assert_eq!(
        detail["deliveryAttempts"].as_array().map(Vec::len),
        Some(2),
        "both attempts, oldest first: {detail}"
    );
    assert_eq!(
        detail["deliveryAttempts"][0]["outcome"],
        "transient_failure"
    );
    assert_eq!(detail["deliveryAttempts"][1]["outcome"], "accepted");
}

#[tokio::test]
async fn an_administrator_lists_and_revokes_their_own_sessions() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let email = Harness::email("sessions-admin");
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    let first = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;

    // A second session for the same account, written directly: a TOTP code is single-use per
    // window, so signing in twice in a test would be refused for the reason the factor exists.
    // The endpoint reads `auth_session`, and that is what this fixture is.
    let second_session = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO auth_session
             (id, account_id, audience, refresh_token_hash, access_jti,
              expires_at, absolute_expires_at, user_agent)
         SELECT $1, a.id, 'admin', md5(random()::text), $2,
                now() + interval '1 hour', now() + interval '7 days', 'second browser'
           FROM account a WHERE a.email = $3",
    )
    .bind(second_session)
    .bind(Uuid::new_v4())
    .bind(&email)
    .execute(&harness.pool)
    .await
    .expect("a second session");

    let (status, _, page) = harness
        .send(
            "GET",
            "/v1/admin/auth/sessions",
            None,
            &cookie(&first.cookie),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert!(items.len() >= 2, "two sessions are two rows: {page}");
    assert_eq!(
        items.iter().filter(|item| item["current"] == true).count(),
        1,
        "exactly one session is the one asking: {page}"
    );
    assert!(
        items
            .iter()
            .any(|item| item["id"] == second_session.to_string()),
        "the other session is listed: {page}"
    );

    // Another administrator cannot end a session they do not own: 404, not 403, because the
    // existence of somebody else's session is not this caller's to learn.
    let (stranger, _) = platform_admin(&harness, "sessions-stranger").await;
    let (status, _, problem) = harness
        .send(
            "DELETE",
            &format!("/v1/admin/auth/sessions/{second_session}"),
            None,
            &cookie(&stranger),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");

    // Its owner can.
    let (status, _, _) = harness
        .send(
            "DELETE",
            &format!("/v1/admin/auth/sessions/{second_session}"),
            None,
            &cookie(&first.cookie),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Revoking the session that is asking ends its own access token on the next request,
    // which is the property that makes the list worth showing.
    let (status, _, _) = harness
        .send(
            "DELETE",
            &format!("/v1/admin/auth/sessions/{}", first.session_id),
            None,
            &cookie(&first.cookie),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = harness
        .send(
            "GET",
            "/v1/admin/auth/sessions",
            None,
            &[("authorization", format!("Bearer {}", first.token))],
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a revoked session's access token must stop working immediately"
    );
}

#[tokio::test]
async fn the_audit_read_answers_what_happened_to_one_account() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let reader_email = Harness::email("audit-reader");
    let reader = harness
        .provision(&reader_email, "an-administrator-passphrase")
        .await;
    let admin = harness
        .sign_in(&reader_email, "an-administrator-passphrase", &reader.secret)
        .await
        .cookie;
    let subject = harness
        .account_with_role(
            &Harness::email("audit-subject"),
            "an-administrator-passphrase",
            "support",
        )
        .await;

    let (status, _, page) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/admins/{subject}/audit?eventType=auth.refused_no_mfa"),
            None,
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page["items"].is_array(), "{page}");

    // The read is newest-first and carries the payload the recorder wrote.
    let other = harness
        .account_with_role(
            &Harness::email("audit-subject-2"),
            "an-administrator-passphrase",
            "support",
        )
        .await;
    let actor: Uuid = sqlx::query_scalar("SELECT id FROM account WHERE email = $1")
        .bind(&reader_email)
        .fetch_one(&harness.pool)
        .await
        .expect("the reader's account");
    myota_core::audit::record(
        &harness.pool,
        Some(other),
        myota_core::audit::event::ROLE_GRANT_REFUSED,
        json!({ "actorId": actor, "missing": ["identity.admins.manage"] }),
    )
    .await;
    let (status, _, page) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/admins/{other}/audit"),
            None,
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let row = page["items"]
        .as_array()
        .expect("items")
        .first()
        .expect("the event just written")
        .clone();
    assert_eq!(row["eventType"], "authority.role_grant_refused");
    assert_eq!(row["payload"]["missing"][0], "identity.admins.manage");

    // An account that is not an administrator is a 404 rather than an empty page.
    let participant = harness
        .participant(&Harness::email("audit-participant"))
        .await;
    let (status, _, problem) = harness
        .send(
            "GET",
            &format!("/v1/admin/identity/admins/{participant}/audit"),
            None,
            &cookie(&admin),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");
}

#[tokio::test]
async fn reading_the_ledger_and_changing_the_suppression_list_are_different_scopes() {
    // The split the issue asks for, asserted in both directions: an **auditor** can read the
    // ledger and cannot suppress, a **support** administrator can do neither, and the platform
    // administrator can do both. A single scope for "notifications" would let whoever may
    // silence an address also read everyone's mail.
    let Some(harness) = Harness::new().await else {
        return;
    };
    let auditor = with_role(&harness, "a16-auditor", "auditor").await;
    let support = with_role(&harness, "a16-support", "support").await;

    // audit.read: the ledger and the suppression list are readable.
    for path in ["/v1/admin/notifications", "/v1/admin/email-suppressions"] {
        let (status, _, body) = harness.send("GET", path, None, &cookie(&auditor)).await;
        assert_eq!(status, StatusCode::OK, "auditor {path}: {body}");
    }

    // identity.admins.manage: suppressing an address is an act on a person, not a read.
    let address = Harness::email("auditor-suppresses");
    let (status, _, problem) = harness
        .send(
            "POST",
            "/v1/admin/email-suppressions",
            Some(json!({ "email": address, "reason": "manual" })),
            &cookie(&auditor),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");

    // Support holds neither.
    for path in ["/v1/admin/notifications", "/v1/admin/email-suppressions"] {
        let (status, _, problem) = harness.send("GET", path, None, &cookie(&support)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "support {path}: {problem}");
    }
    let (status, _, problem) = harness
        .send(
            "POST",
            "/v1/admin/email-suppressions",
            Some(json!({ "email": Harness::email("support-suppresses"), "reason": "manual" })),
            &cookie(&support),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
}
