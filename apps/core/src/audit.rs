//! The audit log: `security_event`.
//!
//! Every sign-in outcome, refusal, lockout and enrolment writes a row. The table is
//! append-only and indexed by account and by type, which is what makes two very
//! different questions answerable: "what happened to this account" and "is someone
//! trying passwords against us".
//!
//! ## Why audit failures do not fail the request
//!
//! A failed insert is a database problem, and the sign-in has already happened. The
//! alternatives are worse: refusing a valid sign-in because the *audit* row could
//! not be written turns a logging outage into an authentication outage, and
//! silently dropping the error leaves no trace. So the error is logged at `error`
//! with the event type and the account, which is a signal an operator can act on,
//! and the request proceeds.
//!
//! ## Event types
//!
//! Names are `<subject>.<past-tense fact>` in the same shape as the outbox events,
//! so a reader who knows one naming convention knows both. The set is documented in
//! `docs/architecture/auth-model.md`; `security_event` is an audit table, not the
//! outbox, so it is not part of the event catalogue that `tools/check_events.py`
//! validates.
//!
//! | Type | When |
//! | --- | --- |
//! | `auth.password_verified` | the password was right |
//! | `auth.login_failed` | wrong password, or no such account |
//! | `auth.lockout` | the wrong-password count reached the threshold |
//! | `auth.refused_status` | the account is not active |
//! | `auth.refused_no_admin_role` | the account holds no administrator role |
//! | `auth.refused_no_mfa` | the account has no confirmed second factor |
//! | `auth.challenge_issued` | a second-factor challenge was created |
//! | `auth.challenge_failed` | a wrong second-factor code |
//! | `auth.challenge_burned` | too many wrong codes; the challenge is spent |
//! | `auth.session_issued` | a session was created |
//! | `auth.refresh_failed` | a refresh token that is not a session |
//! | `auth.session_revoked` | sign-out, or the session was revoked |
//! | `auth.mfa_enrolment_started` | a pending TOTP factor was written |
//! | `auth.mfa_enrolled` | the factor was confirmed with a code |
//!
//! The programme, authority and notification events below this one are the same table under
//! the same rule: a fact worth being able to answer a question about later.

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// The event types above, as constants so a typo is a compile error rather than a
/// row nothing queries for.
pub mod event {
    /// The password was correct.
    pub const PASSWORD_VERIFIED: &str = "auth.password_verified";
    /// Wrong password, or an address with no account.
    pub const LOGIN_FAILED: &str = "auth.login_failed";
    /// The failure count reached the threshold and the account locked.
    pub const LOCKOUT: &str = "auth.lockout";
    /// The account exists and the password was right, but its status forbids entry.
    pub const REFUSED_STATUS: &str = "auth.refused_status";
    /// The password was right and the account holds no administrator role.
    pub const REFUSED_NO_ADMIN_ROLE: &str = "auth.refused_no_admin_role";
    /// The password was right and no second factor is confirmed.
    pub const REFUSED_NO_MFA: &str = "auth.refused_no_mfa";
    /// A second-factor challenge was created.
    pub const CHALLENGE_ISSUED: &str = "auth.challenge_issued";
    /// A second-factor code was wrong.
    pub const CHALLENGE_FAILED: &str = "auth.challenge_failed";
    /// Too many wrong codes; the challenge is spent.
    pub const CHALLENGE_BURNED: &str = "auth.challenge_burned";
    /// A session was created.
    pub const SESSION_ISSUED: &str = "auth.session_issued";
    /// A refresh token that matched no open session.
    pub const REFRESH_FAILED: &str = "auth.refresh_failed";
    /// A rotated refresh token was presented again, outside the grace window: the session was
    /// revoked on the assumption that the token is in somebody else's hands (X10, ADR-0022).
    pub const REFRESH_REUSE: &str = "auth.refresh_reuse";
    /// A rotated refresh token was presented again *inside* the grace window: a browser race,
    /// not theft. Recorded so the rate is visible, and not treated as an incident.
    pub const REFRESH_REUSE_GRACE: &str = "auth.refresh_reuse_grace";
    /// A session was revoked.
    pub const SESSION_REVOKED: &str = "auth.session_revoked";
    /// A pending TOTP factor was written.
    pub const MFA_ENROLMENT_STARTED: &str = "auth.mfa_enrolment_started";
    /// The factor was confirmed.
    pub const MFA_ENROLLED: &str = "auth.mfa_enrolled";
    /// A role was granted.
    pub const ROLE_GRANTED: &str = "authority.role_granted";
    /// A role was revoked.
    pub const ROLE_REVOKED: &str = "authority.role_revoked";
    /// The session proved its holder's identity again.
    pub const REAUTHENTICATED: &str = "auth.reauthenticated";
    /// A re-authentication attempt failed.
    pub const REAUTH_FAILED: &str = "auth.reauth_failed";
    /// A second factor was reset by another administrator.
    pub const MFA_RESET: &str = "authority.mfa_reset";
    /// An account was suspended.
    pub const ACCOUNT_SUSPENDED: &str = "authority.account_suspended";
    /// An account was brought back from suspension.
    pub const ACCOUNT_REACTIVATED: &str = "authority.account_reactivated";
    /// A callsign's evidence was accepted.
    pub const CALLSIGN_VERIFIED: &str = "identity.callsign_verified";
    /// A callsign's evidence was rejected.
    pub const CALLSIGN_REJECTED: &str = "identity.callsign_rejected";
    /// A callsign was verified without evidence, with the reviewer's stated reason.
    pub const CALLSIGN_VERIFIED_WITHOUT_EVIDENCE: &str =
        "identity.callsign_verified_without_evidence";
    /// A participant declared an evidence upload and was given a presigned URL.
    pub const EVIDENCE_UPLOAD_DECLARED: &str = "identity.evidence_upload_declared";
    /// An evidence upload completed and the object matched the declaration.
    pub const EVIDENCE_UPLOADED: &str = "identity.evidence_uploaded";
    /// An evidence upload completed with an object that was not what was declared, and was
    /// deleted rather than recorded.
    pub const EVIDENCE_UPLOAD_REFUSED: &str = "identity.evidence_upload_refused";
    /// An administrator opened a participant's evidence. The read is personal data, so the
    /// fact that somebody looked is a security event.
    pub const EVIDENCE_VIEWED: &str = "identity.evidence_viewed";
    /// A participant account was closed.
    pub const PARTICIPANT_CLOSED: &str = "authority.participant_closed";
    /// A closed participant account was reopened.
    pub const PARTICIPANT_REOPENED: &str = "authority.participant_reopened";
    /// A verification email was queued again.
    pub const VERIFICATION_RESENT: &str = "identity.verification_resent";
    /// A programme was created.
    pub const PROGRAMME_CREATED: &str = "programmes.programme_created";
    /// A policy draft was rejected.
    pub const POLICY_REJECTED: &str = "programmes.policy_rejected";
    /// A programme was published.
    pub const PROGRAMME_PUBLISHED: &str = "programmes.programme_published";
    /// A category code was introduced into the vocabulary.
    pub const CATEGORY_CREATED: &str = "programmes.category_created";
    /// A category's label, description or default geometry policy changed.
    pub const CATEGORY_UPDATED: &str = "programmes.category_updated";
    /// A participant registered. Recorded whether or not the address was new.
    pub const ACCOUNT_REGISTERED: &str = "auth.account_registered";
    /// A registration was refused because the address already had an account. The event is
    /// the signal an operator watches for a stuffing run; nothing is disclosed to the client.
    pub const REGISTRATION_DUPLICATE: &str = "auth.registration_duplicate";
    /// An address was confirmed and the account activated.
    pub const EMAIL_VERIFIED: &str = "auth.email_verified";
    /// A password was reset through a recovery link; every session was revoked.
    pub const PASSWORD_RESET: &str = "auth.password_reset";
    /// The account moved to another address.
    pub const EMAIL_CHANGED: &str = "auth.email_changed";
    /// The old address cancelled an address change.
    pub const EMAIL_CHANGE_CANCELLED: &str = "auth.email_change_cancelled";
    /// A category was retired: no new programme may accept it.
    pub const CATEGORY_RETIRED: &str = "programmes.category_retired";
    /// A programme was archived.
    pub const PROGRAMME_ARCHIVED: &str = "programmes.programme_archived";
    /// A programme that had never left `draft` was deleted outright (ADR-0028).
    pub const PROGRAMME_PURGED: &str = "programmes.programme_purged";
    /// A policy draft was published as an immutable version.
    pub const POLICY_PUBLISHED: &str = "programmes.policy_published";
    /// A session was revoked by someone other than its owner.
    pub const SESSION_REVOKED_BY_ADMIN: &str = "authority.session_revoked";
    /// A role grant was refused because the actor did not hold one of its scopes.
    pub const ROLE_GRANT_REFUSED: &str = "authority.role_grant_refused";
    /// A revocation was refused because it was the actor's last administrator role.
    pub const ROLE_REVOKE_REFUSED: &str = "authority.role_revoke_refused";
    /// A notification was queued for another delivery by an operator (A16).
    pub const NOTIFICATION_REDRIVEN: &str = "notifications.notification_redriven";
    /// An address was suppressed by hand, so all mail to it stops.
    pub const EMAIL_SUPPRESSED: &str = "notifications.email_suppressed";
    /// A suppression was lifted, so mail may flow again.
    pub const EMAIL_SUPPRESSION_RELEASED: &str = "notifications.email_suppression_released";
}

/// Writes one audit row.
///
/// Never returns an error to the caller — see the module comment. The payload is a
/// JSON object with whatever explains the decision; it must never contain a
/// password, a code, a token or a seed.
pub async fn record(pool: &PgPool, account_id: Option<Uuid>, event_type: &str, payload: Value) {
    let result = sqlx::query(
        "INSERT INTO security_event (id, account_id, event_type, payload)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(account_id)
    .bind(event_type)
    .bind(payload)
    .execute(pool)
    .await;

    if let Err(error) = result {
        tracing::error!(
            %error,
            event_type,
            account_id = account_id.map(|id| id.to_string()).as_deref().unwrap_or("-"),
            "could not write the security event; the request continues"
        );
    }
}
