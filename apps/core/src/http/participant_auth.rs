//! The participant surface: registration, activation, recovery, sign-in, and the account's
//! own profile and callsigns.
//!
//! ## Two logins, one identity service
//!
//! A participant session has `audience = participant` and its own cookie, and the gateway
//! refuses it on `/v1/admin/**`. Nothing here can grant authority: a participant route reads
//! or changes the caller's own account and nothing else.
//!
//! ## The flows, and the order that makes them safe
//!
//! ```text
//! POST /v1/auth/register              → account (pending) + token + queued mail
//! POST /v1/auth/verify-email          → account active, welcome queued
//! POST /v1/auth/verification/resend   → a fresh token, the old one dead
//! POST /v1/auth/password/forgot       → a reset token, if the account exists
//! POST /v1/auth/password/reset        → new password, every session revoked
//! POST /v1/auth/email/change          → confirmation to the new address, notice to the old
//! POST /v1/auth/email/change/confirm  → the move
//! POST /v1/auth/email/change/cancel   → the old address saying no
//! POST /v1/auth/login | refresh | logout
//! GET  /v1/me, PATCH /v1/me, callsigns
//! ```
//!
//! ## Non-enumeration
//!
//! `register`, `resend` and `forgot` answer identically whether or not the address exists.
//! The work is made equal too: registration hashes the supplied password either way, because
//! Argon2 is the dominant cost and a path that skips it is a path that answers in a
//! millisecond. What the design document called "a token row on the miss path" is not
//! possible — `verification_token.account_id` is a foreign key — so the equal work is the
//! hash, and the document was corrected rather than the code bent around it.

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::ClientContext;
use crate::http::{body_problem, AppState};
use crate::problem::{Problem, ProblemType};
use crate::session;
use crate::tokens::{self, Purpose, TokenError};
use crate::{notifications, password, ratelimit, PARTICIPANT_SESSION_COOKIE};

/// Sign-in attempts per address per window.
const LOGIN_ATTEMPTS: i64 = 10;
/// Sign-in attempts per address, before the account locks.
const LOCKOUT_THRESHOLD: i32 = 5;
/// How long a locked account stays locked.
const LOCKOUT: Duration = Duration::minutes(15);
/// Resend requests per account per hour.
const RESEND_PER_ACCOUNT: i64 = 3;
/// Resend requests per address host per hour. The address itself is the key; the IP is a
/// second key where there is one.
const RESEND_PER_IP: i64 = 5;
/// Recovery requests per address per hour.
const RECOVERY_PER_HOUR: i64 = 3;
/// Registrations per IP per hour.
const REGISTER_PER_IP: i64 = 10;

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/auth/register", post(register))
        .route("/v1/auth/verify-email", post(verify_email))
        .route("/v1/auth/verification/resend", post(resend))
        .route("/v1/auth/password/forgot", post(forgot))
        .route("/v1/auth/password/reset", post(reset))
        .route("/v1/auth/email/change", post(request_email_change))
        .route("/v1/auth/email/change/confirm", post(confirm_email_change))
        .route("/v1/auth/email/change/cancel", post(cancel_email_change))
        .route("/v1/auth/login", post(login))
        .route("/v1/auth/refresh", post(refresh))
        .route("/v1/auth/logout", post(logout))
        .route("/v1/auth/sessions", get(list_sessions))
        .route("/v1/auth/sessions/{session_id}", delete(revoke_session))
        .route("/v1/me", get(read_me).patch(update_me))
        .route("/v1/me/callsigns", get(list_callsigns).post(add_callsign))
        .route("/v1/me/callsigns/primary", put(set_primary_callsign))
        .route("/v1/me/callsigns/{callsign_id}", delete(remove_callsign))
}

// ── request shapes ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterRequest {
    email: String,
    display_name: String,
    password: String,
    participation_type: String,
    #[serde(default)]
    callsign: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenRequest {
    token: String,
}

#[derive(Debug, Deserialize)]
struct EmailRequest {
    email: String,
}

#[derive(Debug, Deserialize)]
struct ResetRequest {
    token: String,
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EmailChangeRequest {
    new_email: String,
    password: String,
}

#[derive(Debug, Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileUpdate {
    display_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallsignCreate {
    value: String,
    evidence_type: String,
    #[serde(default)]
    evidence_object_key: Option<String>,
    #[serde(default)]
    valid_from: Option<chrono::NaiveDate>,
    #[serde(default)]
    valid_to: Option<chrono::NaiveDate>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrimaryCallsign {
    callsign_id: Uuid,
}

// ── response shapes ───────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ParticipantSessionView {
    account_id: Uuid,
    audience: &'static str,
    session_id: Uuid,
    access_token: String,
    access_token_expires_at: DateTime<Utc>,
    refresh_expires_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct Accepted {
    accepted: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EmailVerification {
    email: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    verified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Me {
    id: Uuid,
    display_name: String,
    email: String,
    participation_type: String,
    status: String,
    audience: &'static str,
    email_verified: bool,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CallsignView {
    id: Uuid,
    value: String,
    status: String,
    verified_at: Option<DateTime<Utc>>,
    valid_from: Option<chrono::NaiveDate>,
    valid_to: Option<chrono::NaiveDate>,
    primary: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionEntry {
    id: Uuid,
    audience: String,
    user_agent: Option<String>,
    remote_addr: Option<String>,
    created_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    current: bool,
}

// ── the caller ───────────────────────────────────────────────────────────────

/// Who is calling, as far as the participant surface is concerned.
struct Caller {
    account_id: Uuid,
    session_id: Uuid,
    token_id: Option<Uuid>,
}

/// Resolves a participant from the bearer token or the session cookie.
///
/// The audience check is here and not only at the gateway: a service must not rely on a
/// proxy for its own authorisation, and an administrator token on a participant route is a
/// bug worth refusing.
async fn caller(state: &AppState, headers: &HeaderMap) -> Result<Caller, Problem> {
    if let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
        })
    {
        let claims = state.tokens.verify(token.trim()).map_err(|_| {
            Problem::new(ProblemType::Unauthorized, "The access token is not valid.")
        })?;
        if claims.aud != "participant" {
            return Err(Problem::new(
                ProblemType::WrongAudience,
                "This route requires a participant session.",
            ));
        }
        let Some(open) = session::find_open_by_id(&state.pool, claims.sid)
            .await
            .map_err(internal)?
        else {
            return Err(Problem::new(
                ProblemType::Unauthorized,
                "The session has ended.",
            ));
        };
        if open.audience != "participant" || open.account_id != claims.sub {
            return Err(Problem::new(
                ProblemType::WrongAudience,
                "This route requires a participant session.",
            ));
        }
        if session::is_revoked(&state.pool, claims.jti)
            .await
            .map_err(internal)?
        {
            return Err(Problem::new(
                ProblemType::Unauthorized,
                "The session has ended.",
            ));
        }
        return Ok(Caller {
            account_id: claims.sub,
            session_id: claims.sid,
            token_id: Some(claims.jti),
        });
    }

    let refresh = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| session::cookie_value(value, PARTICIPANT_SESSION_COOKIE))
        .ok_or_else(|| Problem::new(ProblemType::Unauthorized, "Sign in to continue."))?;
    let hash = session::hash_refresh_token(refresh);
    let Some(open) = session::find_open_by_refresh_hash(&state.pool, &hash)
        .await
        .map_err(internal)?
    else {
        return Err(Problem::new(
            ProblemType::Unauthorized,
            "The session has ended.",
        ));
    };
    if open.audience != "participant" {
        return Err(Problem::new(
            ProblemType::WrongAudience,
            "This route requires a participant session.",
        ));
    }
    Ok(Caller {
        account_id: open.account_id,
        session_id: open.id,
        token_id: None,
    })
}

// ── registration and activation ──────────────────────────────────────────────

/// `POST /v1/auth/register`
///
/// Answers `202` with a random account id whether or not the address is already registered.
/// The id is never the real one: a caller that learned it could watch a later call confirm
/// which account its registration created.
async fn register(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    body: Result<Json<RegisterRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    let address = normalise_email(&body.email)?;
    let display_name = check_display_name(&body.display_name)?;
    password::check_strength(&body.password).map_err(validation)?;
    if !matches!(body.participation_type.as_str(), "OPERATOR" | "SWL") {
        return Err(validation(
            "participationType must be `OPERATOR` or `SWL`.".to_string(),
        ));
    }
    let callsign = body
        .callsign
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_uppercase());
    if let Some(value) = &callsign {
        check_callsign(value)?;
    }

    let client = client_context(&headers, peer.0 .0);
    rate_limited(
        &state.pool,
        &rate_key(
            "register:ip",
            client
                .ip
                .map(|ip| ip.to_string())
                .as_deref()
                .unwrap_or("unknown"),
        ),
        REGISTER_PER_IP,
        Duration::hours(1),
    )
    .await?;

    // The hash is computed before the lookup, on both paths: Argon2 is the dominant cost,
    // and skipping it when the address exists would make the two answers distinguishable by
    // a stopwatch.
    let password = body.password.clone();
    let hash = tokio::task::spawn_blocking(move || password::hash(&password))
        .await
        .map_err(|error| {
            tracing::error!(%error, "the password task ended");
            Problem::new(ProblemType::Internal, "The account could not be created.")
        })?
        .map_err(|error| {
            tracing::error!(%error, "hashing a password");
            Problem::new(ProblemType::Internal, "The account could not be created.")
        })?;

    let existing: Option<Uuid> = sqlx::query_scalar("SELECT id FROM account WHERE email = $1")
        .bind(&address)
        .fetch_optional(&state.pool)
        .await
        .map_err(internal)?;

    if existing.is_none() {
        let account_id = Uuid::new_v4();
        let mut transaction = state.pool.begin().await.map_err(internal)?;

        sqlx::query(
            "INSERT INTO account (id, display_name, email, participation_type, status, email_verified)
             VALUES ($1, $2, $3, $4, 'pending', false)",
        )
        .bind(account_id)
        .bind(&display_name)
        .bind(&address)
        .bind(&body.participation_type)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;

        sqlx::query(
            "INSERT INTO account_credential (account_id, password_hash, password_changed_at)
             VALUES ($1, $2, now())",
        )
        .bind(account_id)
        .bind(&hash)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;

        if let Some(value) = &callsign {
            let callsign_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO callsign (id, account_id, value, lifecycle_status)
                 VALUES ($1, $2, $3, 'UNVERIFIED')",
            )
            .bind(callsign_id)
            .bind(account_id)
            .bind(value)
            .execute(&mut *transaction)
            .await
            .map_err(internal)?;
            sqlx::query(
                "INSERT INTO callsign_evidence (id, callsign_id, evidence_type, source)
                 VALUES ($1, $2, 'other', 'registration')",
            )
            .bind(Uuid::new_v4())
            .bind(callsign_id)
            .execute(&mut *transaction)
            .await
            .map_err(internal)?;
            sqlx::query(
                "INSERT INTO account_primary_callsign (account_id, callsign_id)
                 VALUES ($1, $2)",
            )
            .bind(account_id)
            .bind(callsign_id)
            .execute(&mut *transaction)
            .await
            .map_err(internal)?;
        }

        let issued = tokens::issue_in(
            &mut transaction,
            account_id,
            Purpose::VerifyEmail,
            &address,
            client.ip,
        )
        .await
        .map_err(internal)?;

        notifications::queue_email(
            &mut transaction,
            Some(account_id),
            &address,
            "account-verify.v1",
            serde_json::json!({ "displayName": display_name, "token": issued.raw }),
        )
        .await
        .map_err(internal)?;

        transaction.commit().await.map_err(internal)?;
        crate::audit::record(
            &state.pool,
            Some(account_id),
            crate::audit::event::ACCOUNT_REGISTERED,
            serde_json::json!({ "email": address }),
        )
        .await;
    } else {
        // The address exists. Nothing is written, and nothing says so.
        crate::audit::record(
            &state.pool,
            existing,
            crate::audit::event::REGISTRATION_DUPLICATE,
            serde_json::json!({ "email": address }),
        )
        .await;
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            // Never the real id, on either path.
            "accountId": Uuid::new_v4(),
            "status": "pending",
        })),
    )
        .into_response())
}

/// `POST /v1/auth/verify-email`
async fn verify_email(
    State(state): State<AppState>,
    body: Result<Json<TokenRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    let mut transaction = state.pool.begin().await.map_err(internal)?;

    let redeemed = tokens::redeem(&mut transaction, &body.token, Purpose::VerifyEmail)
        .await
        .map_err(token_problem)?;

    let account = sqlx::query_as::<_, (String, String, bool, String)>(
        "SELECT email::text, display_name, email_verified, status FROM account WHERE id = $1 FOR UPDATE",
    )
    .bind(redeemed.account_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such account."))?;

    if account.3 == "closed" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That account is closed and cannot be reopened by confirming an address.",
        ));
    }
    // The token is for the address it was sent to; if the address has since changed, it is
    // not a proof of the current one.
    tokens::expect_address(&redeemed, &account.0).map_err(token_problem)?;

    let verified_at = if account.2 {
        Utc::now()
    } else {
        sqlx::query(
            "UPDATE account SET email_verified = true, status = 'active',
                    updated_at = now() WHERE id = $1",
        )
        .bind(redeemed.account_id)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
        Utc::now()
    };

    if !account.2 {
        notifications::queue_email(
            &mut transaction,
            Some(redeemed.account_id),
            &account.0,
            "account-welcome.v1",
            serde_json::json!({ "displayName": account.1 }),
        )
        .await
        .map_err(internal)?;
    }
    transaction.commit().await.map_err(internal)?;

    crate::audit::record(
        &state.pool,
        Some(redeemed.account_id),
        crate::audit::event::EMAIL_VERIFIED,
        serde_json::json!({ "email": account.0 }),
    )
    .await;

    Ok(Json(EmailVerification {
        email: account.0,
        status: if account.2 {
            account.3
        } else {
            "active".to_string()
        },
        verified_at: Some(verified_at),
    })
    .into_response())
}

/// `POST /v1/auth/verification/resend`
async fn resend(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    body: Result<Json<EmailRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    let address = normalise_email(&body.email)?;
    let client = client_context(&headers, peer.0 .0);

    let account = sqlx::query_as::<_, (Uuid, String, String, bool)>(
        "SELECT id, display_name, status, email_verified FROM account WHERE email = $1",
    )
    .bind(&address)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?;

    if let Some((account_id, display_name, status, verified)) = account {
        if status == "pending" && !verified {
            // Three per account per hour, and five per client. Over the limit is still a
            // 202: the answer must not say whether the account exists, and it must not say
            // how much of a budget is left either.
            let account_allowed = ratelimit::hit(
                &state.pool,
                &rate_key("resend:account", &account_id.to_string()),
                RESEND_PER_ACCOUNT,
                Duration::hours(1),
            )
            .await
            .map_err(internal)?;
            let client_allowed = match client.ip {
                Some(ip) => ratelimit::hit(
                    &state.pool,
                    &rate_key("resend:ip", &ip.to_string()),
                    RESEND_PER_IP,
                    Duration::hours(1),
                )
                .await
                .map_err(internal)?,
                None => true,
            };
            if account_allowed && client_allowed {
                let issued = tokens::issue(
                    &state.pool,
                    account_id,
                    Purpose::VerifyEmail,
                    &address,
                    client.ip,
                )
                .await
                .map_err(internal)?;
                let mut transaction = state.pool.begin().await.map_err(internal)?;
                notifications::queue_email(
                    &mut transaction,
                    Some(account_id),
                    &address,
                    "account-verify.v1",
                    serde_json::json!({ "displayName": display_name, "token": issued.raw }),
                )
                .await
                .map_err(internal)?;
                transaction.commit().await.map_err(internal)?;
            }
        }
    }

    Ok((StatusCode::ACCEPTED, Json(Accepted { accepted: true })).into_response())
}

// ── recovery ─────────────────────────────────────────────────────────────────

/// `POST /v1/auth/password/forgot`
async fn forgot(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    body: Result<Json<EmailRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    let address = normalise_email(&body.email)?;
    let client = client_context(&headers, peer.0 .0);

    let account = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id, display_name FROM account WHERE email = $1 AND status = 'active'",
    )
    .bind(&address)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?;

    if let Some((account_id, display_name)) = account {
        let allowed = ratelimit::hit(
            &state.pool,
            &rate_key("recovery:account", &account_id.to_string()),
            RECOVERY_PER_HOUR,
            Duration::hours(1),
        )
        .await
        .map_err(internal)?;
        if allowed {
            let issued = tokens::issue(
                &state.pool,
                account_id,
                Purpose::ResetPassword,
                &address,
                client.ip,
            )
            .await
            .map_err(internal)?;
            let mut transaction = state.pool.begin().await.map_err(internal)?;
            notifications::queue_email(
                &mut transaction,
                Some(account_id),
                &address,
                "password-reset.v1",
                serde_json::json!({ "displayName": display_name, "token": issued.raw }),
            )
            .await
            .map_err(internal)?;
            transaction.commit().await.map_err(internal)?;
        }
    }

    Ok((StatusCode::ACCEPTED, Json(Accepted { accepted: true })).into_response())
}

/// `POST /v1/auth/password/reset`
async fn reset(
    State(state): State<AppState>,
    body: Result<Json<ResetRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    password::check_strength(&body.password).map_err(validation)?;

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    let redeemed = tokens::redeem(&mut transaction, &body.token, Purpose::ResetPassword)
        .await
        .map_err(token_problem)?;

    let account = sqlx::query_as::<_, (String, String, String)>(
        "SELECT email::text, display_name, status FROM account WHERE id = $1 FOR UPDATE",
    )
    .bind(redeemed.account_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such account."))?;
    if account.2 != "active" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That account is not active, so its password cannot be reset.",
        ));
    }
    // A reset token issued to an address the account no longer has must not reset anything:
    // otherwise whoever controls the old mailbox can take the account over after a change.
    tokens::expect_address(&redeemed, &account.0).map_err(token_problem)?;

    let new_password = body.password.clone();
    let hash = tokio::task::spawn_blocking(move || password::hash(&new_password))
        .await
        .map_err(|error| {
            tracing::error!(%error, "the password task ended");
            Problem::new(ProblemType::Internal, "The password could not be changed.")
        })?
        .map_err(|error| {
            tracing::error!(%error, "hashing a password");
            Problem::new(ProblemType::Internal, "The password could not be changed.")
        })?;

    sqlx::query(
        "UPDATE account_credential
            SET password_hash = $2, password_changed_at = now(), failed_attempts = 0,
                locked_until = NULL, updated_at = now()
          WHERE account_id = $1",
    )
    .bind(redeemed.account_id)
    .bind(&hash)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    // Every session ends. A reset is the response to "somebody else may be in my account",
    // and leaving the other device signed in would answer the wrong question.
    sqlx::query(
        "UPDATE auth_session SET revoked_at = now(), updated_at = now()
          WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(redeemed.account_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    notifications::queue_email(
        &mut transaction,
        Some(redeemed.account_id),
        &account.0,
        "password-changed.v1",
        serde_json::json!({ "displayName": account.1 }),
    )
    .await
    .map_err(internal)?;

    transaction.commit().await.map_err(internal)?;
    crate::audit::record(
        &state.pool,
        Some(redeemed.account_id),
        crate::audit::event::PASSWORD_RESET,
        serde_json::json!({ "sessionsRevoked": true }),
    )
    .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── address change ───────────────────────────────────────────────────────────

/// `POST /v1/auth/email/change`
async fn request_email_change(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    body: Result<Json<EmailChangeRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    let Json(body) = body.map_err(body_problem)?;
    let new_address = normalise_email(&body.new_email)?;
    let client = client_context(&headers, peer.0 .0);

    let current = sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT a.email::text, a.display_name, c.password_hash
           FROM account a LEFT JOIN account_credential c ON c.account_id = a.id
          WHERE a.id = $1",
    )
    .bind(caller.account_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such account."))?;

    let supplied = body.password.clone();
    let Some(stored_hash) = current.2.clone() else {
        return Err(Problem::new(
            ProblemType::Forbidden,
            "This account has no password, so it cannot change its address here.",
        ));
    };
    let verified = tokio::task::spawn_blocking(move || password::verify(&supplied, &stored_hash))
        .await
        .map_err(|error| {
            tracing::error!(%error, "the password task ended");
            Problem::new(
                ProblemType::Internal,
                "The request could not be carried out.",
            )
        })?;
    if !verified {
        return Err(Problem::new(
            ProblemType::Forbidden,
            "The password is not correct. Changing an address needs the current password, \
             because a session alone must not be able to move an account to another mailbox.",
        ));
    }

    if current.0.eq_ignore_ascii_case(&new_address) {
        return Err(validation(
            "That is already the address on this account.".to_string(),
        ));
    }
    let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM account WHERE email = $1)")
        .bind(&new_address)
        .fetch_one(&state.pool)
        .await
        .map_err(internal)?;
    if taken {
        return Err(Problem::new(
            ProblemType::Conflict,
            "Another account already uses that address.",
        ));
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    // Two live tokens, deliberately: the confirmation goes to the new address, the notice
    // and its cancellation link to the old one. Issuing one does not invalidate the other
    // because invalidation is per address.
    let confirmation = tokens::issue_in(
        &mut transaction,
        caller.account_id,
        Purpose::ChangeEmail,
        &new_address,
        client.ip,
    )
    .await
    .map_err(internal)?;
    let cancellation = tokens::issue_in(
        &mut transaction,
        caller.account_id,
        Purpose::ChangeEmail,
        &current.0,
        client.ip,
    )
    .await
    .map_err(internal)?;

    notifications::queue_email(
        &mut transaction,
        Some(caller.account_id),
        &new_address,
        "email-change-confirm.v1",
        serde_json::json!({ "displayName": current.1, "token": confirmation.raw }),
    )
    .await
    .map_err(internal)?;
    notifications::queue_email(
        &mut transaction,
        Some(caller.account_id),
        &current.0,
        "email-change-notice.v1",
        serde_json::json!({
            "displayName": current.1,
            "newEmail": new_address,
            "token": cancellation.raw,
        }),
    )
    .await
    .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;

    Ok((StatusCode::ACCEPTED, Json(Accepted { accepted: true })).into_response())
}

/// `POST /v1/auth/email/change/confirm`
async fn confirm_email_change(
    State(state): State<AppState>,
    body: Result<Json<TokenRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    let mut transaction = state.pool.begin().await.map_err(internal)?;
    let redeemed = tokens::redeem(&mut transaction, &body.token, Purpose::ChangeEmail)
        .await
        .map_err(token_problem)?;

    let taken: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM account WHERE email = $1 AND id <> $2)")
            .bind(&redeemed.email)
            .bind(redeemed.account_id)
            .fetch_one(&mut *transaction)
            .await
            .map_err(internal)?;
    if taken {
        return Err(Problem::new(
            ProblemType::Conflict,
            "Another account took that address while this link was waiting.",
        ));
    }

    sqlx::query(
        "UPDATE account SET email = $2, email_verified = true, updated_at = now() WHERE id = $1",
    )
    .bind(redeemed.account_id)
    .bind(&redeemed.email)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    // The cancellation link for the old address is now moot; leaving it live would let a
    // click from an old mailbox undo a change that has already happened.
    sqlx::query(
        "UPDATE verification_token SET used_at = now(), updated_at = now()
          WHERE account_id = $1 AND purpose = 'change_email' AND used_at IS NULL",
    )
    .bind(redeemed.account_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    transaction.commit().await.map_err(internal)?;
    crate::audit::record(
        &state.pool,
        Some(redeemed.account_id),
        crate::audit::event::EMAIL_CHANGED,
        serde_json::json!({ "email": redeemed.email }),
    )
    .await;

    Ok(Json(EmailVerification {
        email: redeemed.email,
        status: "active".to_string(),
        verified_at: Some(Utc::now()),
    })
    .into_response())
}

/// `POST /v1/auth/email/change/cancel`
async fn cancel_email_change(
    State(state): State<AppState>,
    body: Result<Json<TokenRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    let raw = body.token.as_str();

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    let redeemed = tokens::redeem(&mut transaction, raw, Purpose::ChangeEmail)
        .await
        .map_err(token_problem)?;

    // A cancellation comes from the *old* address, so the token's address must be the one
    // the account still has. A confirmation token (for the new address) does not cancel.
    let current: String = sqlx::query_scalar("SELECT email::text FROM account WHERE id = $1")
        .bind(redeemed.account_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(internal)?;
    tokens::expect_address(&redeemed, &current).map_err(token_problem)?;

    // The other token — the confirmation — dies with it.
    sqlx::query(
        "UPDATE verification_token SET used_at = now(), updated_at = now()
          WHERE account_id = $1 AND purpose = 'change_email' AND used_at IS NULL",
    )
    .bind(redeemed.account_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;

    crate::audit::record(
        &state.pool,
        Some(redeemed.account_id),
        crate::audit::event::EMAIL_CHANGE_CANCELLED,
        serde_json::json!({}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── sign-in ──────────────────────────────────────────────────────────────────

/// `POST /v1/auth/login`
async fn login(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    body: Result<Json<LoginRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    let address = normalise_email(&body.email)?;
    let client = client_context(&headers, peer.0 .0);

    rate_limited(
        &state.pool,
        &rate_key("participant-login:account", &address),
        LOGIN_ATTEMPTS,
        Duration::minutes(15),
    )
    .await?;

    let account = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            bool,
            Option<String>,
            Option<String>,
            i32,
            Option<DateTime<Utc>>,
        ),
    >(
        "SELECT a.id, a.status, a.email_verified, c.password_hash, a.display_name::text,
                COALESCE(c.failed_attempts, 0), c.locked_until
           FROM account a LEFT JOIN account_credential c ON c.account_id = a.id
          WHERE a.email = $1",
    )
    .bind(&address)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?;

    let Some((account_id, status, verified, stored_hash, _display, _failures, locked_until)) =
        account
    else {
        // Same work, same answer: an absent account must not be distinguishable from a wrong
        // password by either the body or the clock.
        let supplied = body.password.clone();
        let _ =
            tokio::task::spawn_blocking(move || password::verify_against_dummy(&supplied)).await;
        return Err(Problem::new(
            ProblemType::Unauthorized,
            "That address and password do not match an account.",
        ));
    };

    if let Some(locked_until) = locked_until {
        if locked_until > Utc::now() {
            return Err(Problem::new(
                ProblemType::RateLimited,
                "Too many wrong passwords. Try again in a few minutes.",
            ));
        }
    }

    let Some(stored_hash) = stored_hash else {
        let supplied = body.password.clone();
        let _ =
            tokio::task::spawn_blocking(move || password::verify_against_dummy(&supplied)).await;
        return Err(Problem::new(
            ProblemType::Unauthorized,
            "That address and password do not match an account.",
        ));
    };

    let supplied = body.password.clone();
    let ok = tokio::task::spawn_blocking(move || password::verify(&supplied, &stored_hash))
        .await
        .map_err(|error| {
            tracing::error!(%error, "the password task ended");
            Problem::new(ProblemType::Internal, "Sign-in could not be completed.")
        })?;

    if !ok {
        record_wrong_password(&state.pool, account_id).await;
        return Err(Problem::new(
            ProblemType::Unauthorized,
            "That address and password do not match an account.",
        ));
    }

    sqlx::query(
        "UPDATE account_credential SET failed_attempts = 0, locked_until = NULL, updated_at = now()
          WHERE account_id = $1",
    )
    .bind(account_id)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    if status == "closed" {
        return Err(Problem::new(
            ProblemType::Unauthorized,
            "That account is closed.",
        ));
    }
    if status == "pending" || !verified {
        // Deliberately distinguishable: a person who cannot sign in needs to know to look in
        // their mail, and the enumeration this reveals is already available from `register`.
        return Err(Problem::new(
            ProblemType::EmailUnverified,
            "Confirm your address first. The email has a link, and a new one can be sent \
             from the sign-in page.",
        ));
    }

    let view = issue_session(&state, account_id, &client).await?;
    crate::audit::record(
        &state.pool,
        Some(account_id),
        crate::audit::event::SESSION_ISSUED,
        serde_json::json!({ "audience": "participant", "ip": client.ip.map(|ip| ip.to_string()) }),
    )
    .await;
    Ok(response_with_session(&state, view).await)
}

async fn record_wrong_password(pool: &PgPool, account_id: Uuid) {
    if let Err(error) = sqlx::query(
        "UPDATE account_credential
            SET failed_attempts = failed_attempts + 1,
                locked_until = CASE WHEN failed_attempts + 1 >= $2
                                    THEN now() + make_interval(secs => $3)
                                    ELSE locked_until END,
                updated_at = now()
          WHERE account_id = $1",
    )
    .bind(account_id)
    .bind(LOCKOUT_THRESHOLD)
    .bind(LOCKOUT.num_seconds() as f64)
    .execute(pool)
    .await
    {
        tracing::error!(%error, "recording a wrong password");
    }
}

/// `POST /v1/auth/refresh`
async fn refresh(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    let supplied = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| session::cookie_value(value, PARTICIPANT_SESSION_COOKIE))
        .ok_or_else(|| Problem::new(ProblemType::Unauthorized, "Sign in to continue."))?
        .to_string();

    let hash = session::hash_refresh_token(&supplied);
    let Some(open) = session::find_open_by_refresh_hash(&state.pool, &hash)
        .await
        .map_err(internal)?
    else {
        // The session has moved past this token, or the token is unknown. A replay outside
        // the grace window is treated as theft and ends the session (X10, ADR-0022).
        reuse_or_end(&state, &hash, peer.0 .0).await;
        return Err(Problem::new(
            ProblemType::Unauthorized,
            "The session has ended.",
        ));
    };
    if open.audience != "participant" {
        return Err(Problem::new(
            ProblemType::WrongAudience,
            "This route requires a participant session.",
        ));
    }

    let new_refresh = session::new_refresh_token();
    let access_jti = Uuid::new_v4();
    let Some(expires_at) = session::rotate(
        &state.pool,
        &state.config,
        open.id,
        &hash,
        &new_refresh,
        access_jti,
    )
    .await
    .map_err(internal)?
    else {
        return Err(Problem::new(
            ProblemType::Unauthorized,
            "The session has ended.",
        ));
    };

    let (token, expires) =
        state
            .tokens
            .issue(open.account_id, open.id, access_jti, "participant", &[]);
    let view = ParticipantSessionView {
        account_id: open.account_id,
        audience: "participant",
        session_id: open.id,
        access_token: token,
        access_token_expires_at: DateTime::from_timestamp(expires, 0).unwrap_or_else(Utc::now),
        refresh_expires_at: expires_at,
    };
    let _ = peer;
    Ok(session_response(&state, view, new_refresh.token))
}

/// Ends the session when a rotated refresh token is replayed outside the grace window.
///
/// Inside the window it is a browser race — two tabs, one 401 — and doing nothing is correct:
/// the client already holds the new cookie from whichever request won. Outside it, the token is
/// in somebody else's hands, and the only safe assumption is theft.
///
/// Best-effort by design: the caller is answering 401 either way, and an error while revoking
/// must not turn a refusal into a 500.
async fn reuse_or_end(state: &AppState, presented_hash: &str, peer: Option<std::net::SocketAddr>) {
    let reused = match session::find_reuse(&state.pool, presented_hash).await {
        Ok(value) => value,
        Err(error) => {
            tracing::error!(%error, "looking up a rotated refresh token");
            return;
        }
    };
    let Some(reused) = reused else {
        return;
    };

    if reused.age < chrono::Duration::seconds(state.config.refresh_reuse_grace.as_secs() as i64) {
        crate::audit::record(
            &state.pool,
            Some(reused.account_id),
            crate::audit::event::REFRESH_REUSE_GRACE,
            serde_json::json!({
                "sessionId": reused.session_id,
                "ageSeconds": reused.age.num_seconds(),
            }),
        )
        .await;
        return;
    }

    if let Err(error) = session::revoke(&state.pool, reused.session_id).await {
        tracing::error!(%error, "revoking a session after a refresh reuse");
        return;
    }
    crate::audit::record(
        &state.pool,
        Some(reused.account_id),
        crate::audit::event::REFRESH_REUSE,
        serde_json::json!({
            "sessionId": reused.session_id,
            "ageSeconds": reused.age.num_seconds(),
            "ip": peer.map(|address| address.ip().to_string()),
        }),
    )
    .await;
}

/// `POST /v1/auth/logout`
async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    session::revoke(&state.pool, caller.session_id)
        .await
        .map_err(internal)?;
    if let Some(token_id) = caller.token_id {
        let expires_at = Utc::now() + Duration::seconds(state.config.access_ttl.as_secs() as i64);
        session::revoke_token(&state.pool, token_id, expires_at)
            .await
            .map_err(internal)?;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&session::cleared_participant_cookie())
            .unwrap_or_else(|_| HeaderValue::from_static("")),
    );
    Ok(response)
}

/// `GET /v1/auth/sessions`
async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            Option<String>,
            Option<String>,
            DateTime<Utc>,
            DateTime<Utc>,
            DateTime<Utc>,
        ),
    >(
        "SELECT id, audience, user_agent, host(remote_addr), created_at, last_seen_at, expires_at
           FROM auth_session
          WHERE account_id = $1 AND audience = 'participant' AND revoked_at IS NULL
            AND expires_at > now() AND absolute_expires_at > now()
          ORDER BY last_seen_at DESC",
    )
    .bind(caller.account_id)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let items: Vec<SessionEntry> = rows
        .into_iter()
        .map(
            |(id, audience, user_agent, remote_addr, created_at, last_seen_at, expires_at)| {
                SessionEntry {
                    id,
                    audience,
                    user_agent,
                    remote_addr,
                    created_at,
                    last_seen_at,
                    expires_at,
                    current: id == caller.session_id,
                }
            },
        )
        .collect();
    Ok(Json(serde_json::json!({ "items": items, "nextCursor": null })).into_response())
}

/// `DELETE /v1/auth/sessions/{sessionId}`
async fn revoke_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth_session WHERE id = $1 AND account_id = $2)",
    )
    .bind(session_id)
    .bind(caller.account_id)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;
    if !owned {
        // 404, not 403: another account's session is not something this caller may learn
        // exists.
        return Err(Problem::new(ProblemType::NotFound, "No such session."));
    }
    session::revoke(&state.pool, session_id)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── the account ──────────────────────────────────────────────────────────────

/// `GET /v1/me`
async fn read_me(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    Ok(Json(load_me(&state.pool, caller.account_id).await?).into_response())
}

/// `PATCH /v1/me`
async fn update_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<ProfileUpdate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    let Json(body) = body.map_err(body_problem)?;
    let display_name = check_display_name(&body.display_name)?;
    sqlx::query("UPDATE account SET display_name = $2, updated_at = now() WHERE id = $1")
        .bind(caller.account_id)
        .bind(&display_name)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    Ok(Json(load_me(&state.pool, caller.account_id).await?).into_response())
}

async fn load_me(pool: &PgPool, account_id: Uuid) -> Result<Me, Problem> {
    let row = sqlx::query_as::<_, (Uuid, String, String, String, String, bool, DateTime<Utc>)>(
        "SELECT id, display_name, email::text, participation_type, status, email_verified, created_at
           FROM account WHERE id = $1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such account."))?;
    Ok(Me {
        id: row.0,
        display_name: row.1,
        email: row.2,
        participation_type: row.3,
        status: row.4,
        audience: "participant",
        email_verified: row.5,
        created_at: row.6,
    })
}

/// `GET /v1/me/callsigns`
async fn list_callsigns(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            Option<DateTime<Utc>>,
            Option<chrono::NaiveDate>,
            Option<chrono::NaiveDate>,
            bool,
        ),
    >(
        "SELECT c.id, c.value, c.lifecycle_status, c.verified_at, c.valid_from, c.valid_to,
                EXISTS (SELECT 1 FROM account_primary_callsign p
                         WHERE p.account_id = c.account_id AND p.callsign_id = c.id)
           FROM callsign c
          WHERE c.account_id = $1 AND c.lifecycle_status <> 'RETIRED'
          ORDER BY c.created_at",
    )
    .bind(caller.account_id)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;
    let items: Vec<CallsignView> = rows
        .into_iter()
        .map(
            |(id, value, status, verified_at, valid_from, valid_to, primary)| CallsignView {
                id,
                value,
                status,
                verified_at,
                valid_from,
                valid_to,
                primary,
            },
        )
        .collect();
    Ok(Json(serde_json::json!({ "items": items, "nextCursor": null })).into_response())
}

/// `POST /v1/me/callsigns`
async fn add_callsign(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<CallsignCreate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    let Json(body) = body.map_err(body_problem)?;
    let value = body.value.trim().to_uppercase();
    check_callsign(&value)?;
    if !matches!(
        body.evidence_type.as_str(),
        "licence" | "official_listing" | "other"
    ) {
        return Err(validation(
            "evidenceType must be `licence`, `official_listing` or `other`.".to_string(),
        ));
    }

    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM callsign WHERE account_id = $1 AND value = $2)",
    )
    .bind(caller.account_id)
    .bind(&value)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;
    if exists {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That callsign is already on this account.",
        ));
    }

    let id = Uuid::new_v4();
    let mut transaction = state.pool.begin().await.map_err(internal)?;
    sqlx::query(
        "INSERT INTO callsign (id, account_id, value, lifecycle_status, valid_from, valid_to)
         VALUES ($1, $2, $3, 'UNVERIFIED', $4, $5)",
    )
    .bind(id)
    .bind(caller.account_id)
    .bind(&value)
    .bind(body.valid_from)
    .bind(body.valid_to)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    sqlx::query(
        "INSERT INTO callsign_evidence (id, callsign_id, evidence_type, source)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(id)
    .bind(&body.evidence_type)
    .bind(body.evidence_object_key.as_deref())
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    // The first callsign is primary: an operator with one licence has one home callsign, and
    // asking them to choose would be a step with one possible answer.
    sqlx::query(
        "INSERT INTO account_primary_callsign (account_id, callsign_id)
         VALUES ($1, $2) ON CONFLICT (account_id) DO NOTHING",
    )
    .bind(caller.account_id)
    .bind(id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;

    let primary: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM account_primary_callsign
                         WHERE account_id = $1 AND callsign_id = $2)",
    )
    .bind(caller.account_id)
    .bind(id)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    Ok((
        StatusCode::CREATED,
        Json(CallsignView {
            id,
            value,
            status: "UNVERIFIED".to_string(),
            verified_at: None,
            valid_from: body.valid_from,
            valid_to: body.valid_to,
            primary,
        }),
    )
        .into_response())
}

/// `PUT /v1/me/callsigns/primary`
async fn set_primary_callsign(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<PrimaryCallsign>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;
    let Json(body) = body.map_err(body_problem)?;

    let callsign = sqlx::query_as::<_, (String, String, Option<DateTime<Utc>>)>(
        "SELECT value, lifecycle_status, verified_at FROM callsign
          WHERE id = $1 AND account_id = $2 AND lifecycle_status <> 'RETIRED'",
    )
    .bind(body.callsign_id)
    .bind(caller.account_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such callsign on this account."))?;

    if callsign.1 != "VERIFIED" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "Only a verified callsign can be primary: it is the one that appears on an award.",
        ));
    }

    sqlx::query(
        "INSERT INTO account_primary_callsign (account_id, callsign_id) VALUES ($1, $2)
         ON CONFLICT (account_id) DO UPDATE
             SET callsign_id = EXCLUDED.callsign_id, updated_at = now()",
    )
    .bind(caller.account_id)
    .bind(body.callsign_id)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    Ok(Json(CallsignView {
        id: body.callsign_id,
        value: callsign.0,
        status: callsign.1,
        verified_at: callsign.2,
        valid_from: None,
        valid_to: None,
        primary: true,
    })
    .into_response())
}

/// `DELETE /v1/me/callsigns/{callsignId}`
async fn remove_callsign(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(callsign_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let caller = caller(&state, &headers).await?;

    let primary: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM account_primary_callsign
                         WHERE account_id = $1 AND callsign_id = $2)",
    )
    .bind(caller.account_id)
    .bind(callsign_id)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;
    if primary {
        return Err(Problem::new(
            ProblemType::Conflict,
            "Choose another primary callsign before removing this one.",
        ));
    }

    let updated = sqlx::query(
        "UPDATE callsign SET lifecycle_status = 'RETIRED', updated_at = now()
          WHERE id = $1 AND account_id = $2 AND lifecycle_status <> 'RETIRED'",
    )
    .bind(callsign_id)
    .bind(caller.account_id)
    .execute(&state.pool)
    .await
    .map_err(internal)?;
    if updated.rows_affected() == 0 {
        return Err(Problem::new(
            ProblemType::NotFound,
            "No such callsign on this account.",
        ));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// Creates a participant session and returns its view.
async fn issue_session(
    state: &AppState,
    account_id: Uuid,
    client: &ClientContext,
) -> Result<(ParticipantSessionView, String), Problem> {
    let access_jti = Uuid::new_v4();
    let (row, refresh) = session::create(
        &state.pool,
        &state.config,
        account_id,
        "participant",
        client,
        access_jti,
    )
    .await
    .map_err(internal)?;
    let (token, expires) = state
        .tokens
        .issue(account_id, row.id, access_jti, "participant", &[]);
    Ok((
        ParticipantSessionView {
            account_id,
            audience: "participant",
            session_id: row.id,
            access_token: token,
            access_token_expires_at: DateTime::from_timestamp(expires, 0).unwrap_or_else(Utc::now),
            refresh_expires_at: row.absolute_expires_at,
        },
        refresh.token,
    ))
}

/// The response for a sign-in: the view, and the refresh cookie.
async fn response_with_session(
    state: &AppState,
    (view, refresh): (ParticipantSessionView, String),
) -> Response {
    session_response(state, view, refresh)
}

/// The response for a sign-in or a rotation: the JSON view and the `Set-Cookie`.
fn session_response(state: &AppState, view: ParticipantSessionView, refresh: String) -> Response {
    let mut response = Json(view).into_response();
    let cookie = session::participant_cookie(
        &refresh,
        Duration::seconds(state.config.refresh_idle.as_secs() as i64),
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn client_context(headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> ClientContext {
    let forwarded = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .and_then(|value| value.trim().parse().ok());
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    ClientContext::new(
        forwarded.or_else(|| peer.map(|address| address.ip())),
        user_agent,
    )
}

fn normalise_email(raw: &str) -> Result<String, Problem> {
    let address = raw.trim().to_ascii_lowercase();
    let looks_valid = address.len() <= 320
        && address.matches('@').count() == 1
        && address
            .split_once('@')
            .map(|(local, domain)| {
                !local.is_empty() && domain.contains('.') && !domain.ends_with('.')
            })
            .unwrap_or(false)
        && !address.contains(char::is_whitespace);
    if looks_valid {
        Ok(address)
    } else {
        Err(validation("That is not an email address.".to_string()))
    }
}

fn check_display_name(raw: &str) -> Result<String, Problem> {
    let name = raw.trim();
    let length = name.chars().count();
    if !(2..=120).contains(&length) {
        return Err(validation(
            "A display name is between 2 and 120 characters.".to_string(),
        ));
    }
    Ok(name.to_string())
}

fn check_callsign(value: &str) -> Result<(), Problem> {
    let length = value.chars().count();
    let well_formed = (3..=10).contains(&length)
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '/');
    if well_formed {
        Ok(())
    } else {
        Err(validation(
            "A callsign is 3 to 10 letters, digits or slashes.".to_string(),
        ))
    }
}

fn rate_key(operation: &str, value: &str) -> String {
    format!("{operation}:{value}")
}

async fn rate_limited(
    pool: &PgPool,
    key: &str,
    limit: i64,
    window: Duration,
) -> Result<(), Problem> {
    let allowed = ratelimit::hit(pool, key, limit, window)
        .await
        .map_err(internal)?;
    if allowed {
        Ok(())
    } else {
        Err(Problem::new(
            ProblemType::RateLimited,
            "Too many attempts. Try again later.",
        ))
    }
}

fn validation(message: String) -> Problem {
    Problem::new(ProblemType::ValidationFailed, message)
}

fn token_problem(error: TokenError) -> Problem {
    match error {
        TokenError::NotFound => Problem::new(
            ProblemType::NotFound,
            "This link is not valid. Request a new one.",
        ),
        TokenError::Purpose { .. } | TokenError::Address { .. } => {
            Problem::new(ProblemType::ValidationFailed, error.detail())
        }
        TokenError::Spent => Problem::new(ProblemType::Gone, error.detail()),
    }
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "a participant query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_normalised_and_a_broken_one_is_refused() {
        assert_eq!(
            normalise_email("  Ada@Example.ORG ").unwrap(),
            "ada@example.org"
        );
        for broken in [
            "",
            "ada",
            "ada@",
            "@example.org",
            "ada@example",
            "a b@example.org",
            "a@b@c.org",
        ] {
            assert!(normalise_email(broken).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn a_display_name_has_bounds() {
        assert!(check_display_name("A").is_err());
        assert!(check_display_name("Ada Lovelace").is_ok());
        assert!(check_display_name(&"a".repeat(121)).is_err());
    }

    #[test]
    fn a_callsign_is_three_to_ten_and_uppercase_able() {
        assert!(check_callsign("EA7KLK").is_ok());
        assert!(check_callsign("EA7/KLK").is_ok());
        assert!(check_callsign("EA").is_err());
        assert!(check_callsign("EA7 KLK").is_err());
    }

    #[test]
    fn a_purpose_mismatch_is_a_four_hundred_and_a_spent_token_is_gone() {
        assert_eq!(
            token_problem(TokenError::Purpose {
                issued_for: "verify_email".into()
            })
            .status,
            400
        );
        assert_eq!(token_problem(TokenError::Spent).status, 410);
        assert_eq!(token_problem(TokenError::NotFound).status, 404);
    }
}
