//! Email tokens: issuing them, and spending them exactly once.
//!
//! One table for all three flows (verification, reset, address change) and one function
//! pair to work it. Four tables would be four copies of the same logic, and the differences
//! that matter — purpose, address, expiry — are columns rather than schemas.
//!
//! ## The four properties, all enforced here
//!
//! - **The raw token exists only in the email.** The row holds a SHA-256 of it, so a dump of
//!   `myota_core` cannot be turned into an account takeover.
//! - **The purpose is re-checked on use**, and a mismatch is a refusal rather than a
//!   reinterpretation: a verification token must never reset a password.
//! - **The address is re-checked on use**, by the caller, against the token's `email`. A
//!   token issued to an old address does not apply after the address changed.
//! - **Single use**, by marking `used_at` in the transaction that performs the action, with
//!   `WHERE used_at IS NULL` in the update so two concurrent redemptions cannot both win.
//!
//! Issuing invalidates the previous unredeemed token *for the same account, purpose and
//! address*, so a resend does not leave two live links — but the address is part of the key,
//! because an address change legitimately issues two live tokens: the confirmation to the new
//! address and the cancellation notice to the old one.

use std::net::IpAddr;

use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::hex_lower;

/// How long each kind of token lives.
pub const VERIFY_TTL: Duration = Duration::hours(24);
/// A reset link is shorter-lived: it is the one that changes a credential.
pub const RESET_TTL: Duration = Duration::hours(2);
/// An address-change confirmation is as short-lived as a reset.
pub const CHANGE_TTL: Duration = Duration::hours(2);

/// What a token may be spent on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Prove that an address is reachable, and activate the account.
    VerifyEmail,
    /// Choose a new password.
    ResetPassword,
    /// Move the account to another address — or cancel that move.
    ChangeEmail,
}

impl Purpose {
    /// The value stored in `verification_token.purpose`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VerifyEmail => "verify_email",
            Self::ResetPassword => "reset_password",
            Self::ChangeEmail => "change_email",
        }
    }

    /// How long this purpose's tokens live.
    #[must_use]
    pub fn ttl(self) -> Duration {
        match self {
            Self::VerifyEmail => VERIFY_TTL,
            Self::ResetPassword => RESET_TTL,
            Self::ChangeEmail => CHANGE_TTL,
        }
    }

    /// What the holder was trying to do, for a refusal that reads like a sentence.
    #[must_use]
    pub fn noun(self) -> &'static str {
        match self {
            Self::VerifyEmail => "confirm an address",
            Self::ResetPassword => "reset a password",
            Self::ChangeEmail => "change an address",
        }
    }
}

/// A token that was issued.
pub struct Issued {
    /// The raw value, which goes in the email and nowhere else.
    pub raw: String,
    /// The address it was issued for.
    pub email: String,
}

/// Why a token was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// No row has this hash.
    NotFound,
    /// The row exists, for another purpose.
    Purpose {
        /// The purpose it was issued for.
        issued_for: String,
    },
    /// Expired, or already spent. The two are one answer: "request a new link".
    Spent,
    /// The address the token was issued for is not the address it is being spent on.
    Address {
        /// The address the token was issued for.
        issued_for: String,
    },
}

impl TokenError {
    /// The sentence a client is shown. The console and the participant app both display it.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::NotFound => "This link is not valid. Request a new one.".to_string(),
            Self::Purpose { issued_for } => {
                format!("This link was issued to {issued_for}, so it cannot be used here.")
            }
            Self::Spent => {
                "This link has expired or has already been used. Request a new one.".to_string()
            }
            // The address is not echoed: the holder of a token is not necessarily the
            // holder of the mailbox it was sent to.
            Self::Address { .. } => {
                "This link was issued for a different address. Request a new one.".to_string()
            }
        }
    }
}

/// A token that was spent.
pub struct Redeemed {
    /// The account it belonged to.
    pub account_id: Uuid,
    /// The address it was issued for.
    pub email: String,
}

/// A fresh token: 32 bytes from the CSPRNG, URL-safe base64.
///
/// 256 bits, because the link travels by email and a guessable token is a pre-authenticated
/// account takeover: there is no rate limit in front of a mail client.
#[must_use]
pub fn fresh() -> String {
    use base64::Engine as _;
    use rand::RngCore as _;
    let mut bytes = [0_u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The hash stored for a raw token.
#[must_use]
pub fn hash(raw: &str) -> String {
    hex_lower(&Sha256::digest(raw.as_bytes()))
}

/// Issues a token, invalidating the previous one for the same account, purpose and address.
pub async fn issue(
    pool: &PgPool,
    account_id: Uuid,
    purpose: Purpose,
    email: &str,
    ip: Option<IpAddr>,
) -> Result<Issued, sqlx::Error> {
    let raw = fresh();
    let mut transaction = pool.begin().await?;
    invalidate(&mut transaction, account_id, purpose, email).await?;
    insert(&mut transaction, &raw, account_id, purpose, email, ip).await?;
    transaction.commit().await?;
    Ok(Issued {
        raw,
        email: email.to_string(),
    })
}

/// Issues a token inside a transaction the caller is already running.
///
/// Registration uses this: the account, the credential, the token and the queued email
/// commit together, so a crash cannot leave an account with no way to activate it.
pub async fn issue_in(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
    purpose: Purpose,
    email: &str,
    ip: Option<IpAddr>,
) -> Result<Issued, sqlx::Error> {
    let raw = fresh();
    invalidate(transaction, account_id, purpose, email).await?;
    insert(transaction, &raw, account_id, purpose, email, ip).await?;
    Ok(Issued {
        raw,
        email: email.to_string(),
    })
}

async fn invalidate(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
    purpose: Purpose,
    email: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE verification_token SET used_at = now(), updated_at = now()
          WHERE account_id = $1 AND purpose = $2 AND email = $3 AND used_at IS NULL",
    )
    .bind(account_id)
    .bind(purpose.as_str())
    .bind(email)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn insert(
    transaction: &mut Transaction<'_, Postgres>,
    raw: &str,
    account_id: Uuid,
    purpose: Purpose,
    email: &str,
    ip: Option<IpAddr>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO verification_token
             (token_hash, account_id, purpose, email, expires_at, issued_ip)
         VALUES ($1, $2, $3, $4, $5, $6::inet)",
    )
    .bind(hash(raw))
    .bind(account_id)
    .bind(purpose.as_str())
    .bind(email)
    .bind(Utc::now() + purpose.ttl())
    .bind(ip.map(|value| value.to_string()))
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// Spends a token for `purpose`, returning the account and address it was issued for.
///
/// The row is locked for the length of the caller's transaction, and marked used in it: a
/// caller that rolls back leaves the token spendable, and a caller that commits has spent
/// it. The comparison of the token's address is the caller's, because only the caller knows
/// which address it expects — the new one for a confirmation, the current one for a
/// cancellation.
pub async fn redeem(
    transaction: &mut Transaction<'_, Postgres>,
    raw: &str,
    purpose: Purpose,
) -> Result<Redeemed, TokenError> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            chrono::DateTime<Utc>,
            Option<chrono::DateTime<Utc>>,
        ),
    >(
        "SELECT account_id, purpose, email::text, expires_at, used_at
           FROM verification_token
          WHERE token_hash = $1
          FOR UPDATE",
    )
    .bind(hash(raw))
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| {
        tracing::error!(%error, "reading a token");
        TokenError::NotFound
    })?
    .ok_or(TokenError::NotFound)?;

    let (account_id, stored_purpose, email, expires_at, used_at) = row;
    if stored_purpose != purpose.as_str() {
        return Err(TokenError::Purpose {
            issued_for: stored_purpose,
        });
    }
    if used_at.is_some() || expires_at < Utc::now() {
        return Err(TokenError::Spent);
    }

    let updated = sqlx::query(
        "UPDATE verification_token SET used_at = now(), updated_at = now()
          WHERE token_hash = $1 AND used_at IS NULL",
    )
    .bind(hash(raw))
    .execute(&mut **transaction)
    .await
    .map_err(|error| {
        tracing::error!(%error, "spending a token");
        TokenError::NotFound
    })?;
    if updated.rows_affected() == 0 {
        // Another request spent it between the read and the update.
        return Err(TokenError::Spent);
    }

    Ok(Redeemed { account_id, email })
}

/// Refuses a token whose address is not the one the caller expects.
pub fn expect_address(redeemed: &Redeemed, expected: &str) -> Result<(), TokenError> {
    if redeemed.email.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(TokenError::Address {
            issued_for: redeemed.email.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_256_bits_and_url_safe() {
        let token = fresh();
        assert_eq!(token.len(), 43, "32 bytes in unpadded base64url: {token}");
        assert!(token
            .chars()
            .all(|character| character.is_ascii_alphanumeric()
                || character == '-'
                || character == '_'));
        assert_ne!(token, fresh(), "two tokens are never equal");
    }

    #[test]
    fn the_hash_is_stable_and_not_the_token() {
        let token = fresh();
        assert_eq!(hash(&token), hash(&token));
        assert_ne!(hash(&token), token);
        assert_eq!(hash(&token).len(), 64, "sha-256 in hex");
    }

    #[test]
    fn each_purpose_has_its_own_lifetime_and_stored_name() {
        assert_eq!(Purpose::VerifyEmail.as_str(), "verify_email");
        assert_eq!(Purpose::ResetPassword.as_str(), "reset_password");
        assert_eq!(Purpose::ChangeEmail.as_str(), "change_email");
        assert_eq!(Purpose::VerifyEmail.ttl(), Duration::hours(24));
        assert_eq!(Purpose::ResetPassword.ttl(), Duration::hours(2));
        assert_eq!(Purpose::ChangeEmail.ttl(), Duration::hours(2));
    }

    #[test]
    fn a_refusal_reads_like_a_sentence_and_never_echoes_the_address() {
        let mismatch = TokenError::Purpose {
            issued_for: "verify_email".to_string(),
        };
        assert!(mismatch.detail().contains("verify_email"));
        let address = TokenError::Address {
            issued_for: "old@example.org".to_string(),
        };
        assert!(!address.detail().contains("old@example.org"));
        assert_eq!(
            expect_address(
                &Redeemed {
                    account_id: Uuid::nil(),
                    email: "A@b.org".to_string()
                },
                "a@B.org"
            ),
            Ok(())
        );
    }
}
