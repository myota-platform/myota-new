//! The participant surface, end to end: registration, activation, recovery, address change,
//! and the worker that actually sends the mail.
//!
//! These tests exist because P1's guarantees are not properties of a function. "A reset link
//! cannot confirm a registration", "a link to the old address stops working once the address
//! moves", "a reset ends every session" are properties of tokens, SQL and the order the two
//! are applied in — and of the worker, which is where the message that carries the link is
//! finally written.
//!
//! The maildrop transport is what makes this testable at all: the worker renders a real
//! message and writes it to a file, so a test reads the link a person would click instead of
//! reaching into the database for the token. The alternative — asserting on the token table —
//! would pass even if the rendered link were wrong.
//!
//! Needs `CORE_TEST_DATABASE_URL`, like the rest of the suite; without it every test here
//! reports why it did nothing and passes.

mod support;

use axum::http::StatusCode;

use support::Harness;

/// The standard participant password in this suite. Long enough for the strength check, and
/// obviously a test value.
const PASSWORD: &str = "a-participant-passphrase-1";
/// A second password, for the reset that must replace the first.
const NEW_PASSWORD: &str = "a-replacement-passphrase-2";

/// Registers and confirms an address, returning the harness for the caller to use.
async fn active_participant(harness: &Harness, email: &str) {
    let (status, body) = harness.register(email, PASSWORD, Some("EA1TEST")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "registering: {body}");
    let token = harness.wait_for_token_message(email).await.token();
    let (status, _, body) = harness.post_token("/v1/auth/verify-email", &token).await;
    assert_eq!(status, StatusCode::OK, "confirming: {body}");
}

// ── P1: registration and activation ─────────────────────────────────────────

#[tokio::test]
async fn registering_writes_a_pending_account_and_the_link_activates_it() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("verify");

    let (status, body) = harness.register(&email, PASSWORD, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "pending");

    // The account exists but cannot sign in until the address is confirmed.
    let (status, _, _) = harness.participant_login(&email, PASSWORD).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "an unconfirmed account");

    harness.deliver_mail().await;
    let message = harness.newest_message_to(&email);
    assert!(
        message.subject.contains("Confirm"),
        "the subject names the action: {}",
        message.subject
    );
    let token = message.token();

    let (status, _, body) = harness.post_token("/v1/auth/verify-email", &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["email"], email);
    assert_eq!(body["status"], "active");

    let session = harness.sign_in_participant(&email, PASSWORD).await;
    let (status, _, me) = harness
        .send("GET", "/v1/me", None, &[support::bearer(&session.token)])
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["email"], email);
    assert_eq!(me["audience"], "participant");
}

#[tokio::test]
async fn the_worker_records_the_delivery_in_the_ledger() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("ledger");
    harness.register(&email, PASSWORD, None).await;
    harness.wait_for_messages(&email, 1).await;

    let (status, provider_id) = harness.wait_for_notification(&email).await;

    assert_eq!(status, "delivered");
    assert!(
        provider_id
            .as_deref()
            .is_some_and(|id| id.starts_with("maildrop:")),
        "the ledger records what the transport answered: {provider_id:?}"
    );
}

#[tokio::test]
async fn a_suppressed_address_is_never_written_to_the_maildrop() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("suppressed");
    sqlx::query("INSERT INTO email_suppression (email, reason) VALUES ($1, 'hard_bounce')")
        .bind(&email)
        .execute(&harness.pool)
        .await
        .expect("suppressing an address");

    harness.register(&email, PASSWORD, None).await;
    let (status, _) = harness.wait_for_notification(&email).await;
    assert_eq!(status, "suppressed");
    assert!(
        harness.messages_to(&email).is_empty(),
        "a suppressed address must not receive mail"
    );
}

// ── P1: purposes are not interchangeable ────────────────────────────────────

#[tokio::test]
async fn a_verification_link_is_refused_where_a_reset_link_is_expected() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("purpose-verify");
    harness.register(&email, PASSWORD, None).await;
    let verification = harness.wait_for_token_message(&email).await.token();

    // The account is still pending, so nothing else can make this pass: the only reason the
    // call can succeed is the token, and the only reason it fails is the purpose.
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/auth/password/reset",
            Some(serde_json::json!({ "token": verification, "password": NEW_PASSWORD })),
            &harness.participant_headers(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_reset_link_is_refused_where_a_verification_link_is_expected() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("purpose-reset");
    active_participant(&harness, &email).await;

    let (status, _, _) = harness
        .send(
            "POST",
            "/v1/auth/password/forgot",
            Some(serde_json::json!({ "email": email })),
            &harness.participant_headers(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let reset = harness.wait_for_token_message(&email).await.token();

    let (status, _, body) = harness.post_token("/v1/auth/verify-email", &reset).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// ── P1: supersession ────────────────────────────────────────────────────────

#[tokio::test]
async fn resending_supersedes_the_link_it_replaces() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("resend");
    harness.register(&email, PASSWORD, None).await;
    let first = harness.wait_for_token_message(&email).await.token();

    let (status, _, _) = harness
        .send(
            "POST",
            "/v1/auth/verification/resend",
            Some(serde_json::json!({ "email": email })),
            &harness.participant_headers(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let messages = harness.wait_for_messages(&email, 2).await;
    let second = messages[1].token();
    assert_ne!(first, second, "a resend issues a new token");

    let (status, _, body) = harness.post_token("/v1/auth/verify-email", &first).await;
    assert_eq!(status, StatusCode::GONE, "the old link: {body}");

    let (status, _, body) = harness.post_token("/v1/auth/verify-email", &second).await;
    assert_eq!(status, StatusCode::OK, "the new link: {body}");
}

// ── P1: the reset ends every session ────────────────────────────────────────

#[tokio::test]
async fn resetting_the_password_ends_every_session() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("reset-sessions");
    active_participant(&harness, &email).await;

    // Two devices signed in, which is the case the guarantee is about.
    let laptop = harness.sign_in_participant(&email, PASSWORD).await;
    let phone = harness.sign_in_participant(&email, PASSWORD).await;

    let (status, _, _) = harness
        .send(
            "POST",
            "/v1/auth/password/forgot",
            Some(serde_json::json!({ "email": email })),
            &harness.participant_headers(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let token = harness.wait_for_token_message(&email).await.token();

    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/auth/password/reset",
            Some(serde_json::json!({ "token": token, "password": NEW_PASSWORD })),
            &harness.participant_headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    for token in [&laptop.token, &phone.token] {
        let (status, _, _) = harness
            .send("GET", "/v1/me", None, &[support::bearer(token)])
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "a revoked session");
    }

    // The old password no longer signs in; the new one does.
    let (status, _, _) = harness.participant_login(&email, PASSWORD).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    harness.sign_in_participant(&email, NEW_PASSWORD).await;
}

// ── P1: the address moves, and the links move with it ───────────────────────

#[tokio::test]
async fn a_link_for_the_old_address_stops_working_once_the_address_changes() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let old_address = Harness::email("old-address");
    let new_address = Harness::email("new-address");
    active_participant(&harness, &old_address).await;
    let session = harness.sign_in_participant(&old_address, PASSWORD).await;

    // A recovery link for the old address, requested *before* the change and never used.
    let (status, _, _) = harness
        .send(
            "POST",
            "/v1/auth/password/forgot",
            Some(serde_json::json!({ "email": old_address })),
            &harness.participant_headers(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let stale_reset = harness.wait_for_token_message(&old_address).await.token();

    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/auth/email/change",
            Some(serde_json::json!({
                "newEmail": new_address,
                "password": PASSWORD,
            })),
            &[("cookie", session.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    // Two messages, to two addresses: a confirmation to the new one, a notice with the
    // cancellation link to the old one.
    let confirmation = harness.wait_for_token_message(&new_address).await.token();
    // The old address already holds a verification, a welcome and the recovery link; the
    // notice is the one carrying a token none of them had.
    harness
        .wait_for_token_message_not(&old_address, &stale_reset)
        .await;

    let (status, _, body) = harness
        .post_token("/v1/auth/email/change/confirm", &confirmation)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["email"], new_address);

    // The stale recovery link was issued for an address the account no longer has.
    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/auth/password/reset",
            Some(serde_json::json!({ "token": stale_reset, "password": NEW_PASSWORD })),
            &harness.participant_headers(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // And the account is reachable at the new address, under the old password.
    let session = harness.sign_in_participant(&new_address, PASSWORD).await;
    let (status, _, me) = harness
        .send("GET", "/v1/me", None, &[support::bearer(&session.token)])
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["email"], new_address);
}

#[tokio::test]
async fn the_old_address_can_cancel_an_address_change_with_its_notice() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let old_address = Harness::email("cancel-old");
    let new_address = Harness::email("cancel-new");
    active_participant(&harness, &old_address).await;
    let session = harness.sign_in_participant(&old_address, PASSWORD).await;

    let (status, _, body) = harness
        .send(
            "POST",
            "/v1/auth/email/change",
            Some(serde_json::json!({
                "newEmail": new_address,
                "password": PASSWORD,
            })),
            &[("cookie", session.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let notice = harness.wait_for_messages(&old_address, 1).await;
    let cancellation = notice.last().expect("a notice").token();
    let confirmation = harness.wait_for_token_message(&new_address).await.token();

    let (status, _, body) = harness
        .post_token("/v1/auth/email/change/cancel", &cancellation)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // The confirmation died with the cancellation: whoever reads the new mailbox a day later
    // cannot move an account whose owner said no.
    let (status, _, body) = harness
        .post_token("/v1/auth/email/change/confirm", &confirmation)
        .await;
    assert!(
        matches!(status, StatusCode::GONE | StatusCode::BAD_REQUEST),
        "the confirmation after a cancellation: {status} {body}"
    );

    let session = harness.sign_in_participant(&old_address, PASSWORD).await;
    let (_, _, me) = harness
        .send("GET", "/v1/me", None, &[support::bearer(&session.token)])
        .await;
    assert_eq!(me["email"], old_address);
}

// ── P1: non-enumeration ─────────────────────────────────────────────────────

#[tokio::test]
async fn registration_answers_the_same_way_for_a_known_and_an_unknown_address() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let known = Harness::email("known");
    let unknown = Harness::email("unknown");
    harness.register(&known, PASSWORD, None).await;

    let (first_status, first_body) = harness.register(&known, PASSWORD, None).await;
    let (second_status, second_body) = harness.register(&unknown, PASSWORD, None).await;

    assert_eq!(first_status, second_status);
    assert_eq!(
        first_body.as_object().map(|body| {
            let mut keys: Vec<&String> = body.keys().collect();
            keys.sort();
            keys
        }),
        second_body.as_object().map(|body| {
            let mut keys: Vec<&String> = body.keys().collect();
            keys.sort();
            keys
        }),
        "the shape of the answer must not depend on whether the address exists"
    );
    assert_eq!(first_body["status"], second_body["status"]);
}

#[tokio::test]
async fn recovery_answers_identically_for_a_known_and_an_unknown_address() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let known = Harness::email("forgot-known");
    let unknown = Harness::email("forgot-unknown");
    active_participant(&harness, &known).await;

    let (first_status, _, first_body) = harness
        .send(
            "POST",
            "/v1/auth/password/forgot",
            Some(serde_json::json!({ "email": known })),
            &harness.participant_headers(),
        )
        .await;
    let (second_status, _, second_body) = harness
        .send(
            "POST",
            "/v1/auth/password/forgot",
            Some(serde_json::json!({ "email": unknown })),
            &harness.participant_headers(),
        )
        .await;

    assert_eq!(first_status, second_status);
    assert_eq!(first_body, second_body, "byte-identical, by construction");
}

#[tokio::test]
async fn a_message_never_puts_its_token_in_the_subject() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("subject");
    harness.register(&email, PASSWORD, None).await;
    let message = harness.wait_for_token_message(&email).await;
    let token = message.token();
    assert!(
        !message.subject.contains(&token),
        "a subject line is quoted in replies, previews and support tickets: {}",
        message.subject
    );
    assert!(
        !message.subject.chars().any(|c| c.is_ascii_digit()),
        "the subject carries no time-limited value at all: {}",
        message.subject
    );
}

// ── sign-out ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn signing_out_ends_the_session_the_cookie_names() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let email = Harness::email("signout");
    active_participant(&harness, &email).await;
    let session = harness.sign_in_participant(&email, PASSWORD).await;

    let (status, headers, body) = harness
        .send(
            "POST",
            "/v1/auth/logout",
            None,
            &[("cookie", session.cookie.clone())],
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(
        support::cookie_header(&headers).is_some_and(|cookie| cookie
            .split('=')
            .nth(1)
            .is_some_and(|value| value.is_empty() || value == ";")),
        "the response clears the cookie"
    );

    let (status, _, _) = harness
        .send("GET", "/v1/me", None, &[support::bearer(&session.token)])
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
