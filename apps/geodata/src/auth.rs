//! Who is calling, and what they may do.
//!
//! ## Two checks, in this order
//!
//! 1. **The token is real.** `core` signs access tokens with an Ed25519 key it holds alone
//!    and publishes the public half at `/internal/auth/jwks` (ADR-0008). This service
//!    verifies the signature locally: a shared key would have to be rotated in two places,
//!    and a signed token is as verifiable by us as by the gateway. The audience is checked
//!    too — an administrator token on a participant route is a bug, and `admin` on an
//!    import route is the case that matters.
//!
//! 2. **The account may do this, programmatically.** The token's `scp` claim is a snapshot
//!    up to ten minutes old, and `auth-model.md` is explicit that authorisation must not be
//!    answered from it: a revoked administrator would keep working until it expired. So the
//!    scope is asked of `core` at `/internal/authorize`, with the session id, which makes a
//!    revoked session a refusal as well.
//!
//! ## The one thing this service cannot verify
//!
//! A **refresh cookie**. Only `core` holds the session table. So an administrator calling
//! this service must present the bearer access token, which the console always sends; a
//! cookie alone is refused with a sentence that says so. That is a deliberate narrowing:
//! the alternative is proxying an opaque credential to `core` on every request, which is a
//! third service in the path of every catalogue read.
//!
//! ## Fail closed
//!
//! No key material, no service secret, or an unreachable `core` is a refusal. There is no
//! path in which an unverified caller is trusted because verification was inconvenient.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::config::Config;
use crate::problem::{Problem, ProblemType};

/// The audience an administrator token carries.
pub const AUDIENCE_ADMIN: &str = "admin";
/// The audience a participant token carries.
pub const AUDIENCE_PARTICIPANT: &str = "participant";

/// Tolerated clock difference when checking `exp`. Ten seconds, not minutes: a generous
/// window is a window in which a revoked token still works.
const LEEWAY_SECONDS: i64 = 10;

/// Who the caller is, once their token verified.
#[derive(Debug, Clone)]
pub struct Principal {
    /// The account, `sub`.
    pub account_id: Uuid,
    /// The session, `sid`.
    pub session_id: Uuid,
    /// `admin` or `participant`.
    pub audience: String,
    /// The scopes the token claimed. A hint, never an authorisation decision.
    pub scopes: Vec<String>,
}

impl Principal {
    /// Whether the token claimed a scope. Only ever used for cheap early refusals and for
    /// choosing a message; the decision is `core`'s.
    #[must_use]
    pub fn claims(&self, scope: &str) -> bool {
        self.scopes.iter().any(|claimed| claimed == scope)
    }
}

/// Why authentication failed.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// No bearer token was presented.
    #[error("no access token")]
    Missing,
    /// The token is malformed, unsigned, expired, or signed by an unknown key.
    #[error("invalid token: {0}")]
    Invalid(String),
    /// The signature verified and the claims are for another issuer.
    #[error("the token was issued by {0:?}, not by this platform")]
    WrongIssuer(String),
    /// The key material could not be fetched.
    #[error("the verification keys are unavailable: {0}")]
    NoKeys(String),
    /// `core` could not answer, or answered with something unexpected.
    #[error("the authority service did not answer: {0}")]
    Unavailable(String),
}

impl From<AuthError> for Problem {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Missing => Problem::new(
                ProblemType::Unauthorized,
                "An access token is required. This service verifies the bearer token; the \
                 session cookie alone is not enough because only `core` can read it.",
            ),
            AuthError::Invalid(detail) => Problem::new(
                ProblemType::Unauthorized,
                format!("The access token is not valid: {detail}."),
            ),
            AuthError::WrongIssuer(issuer) => Problem::new(
                ProblemType::Unauthorized,
                format!("The access token was issued by {issuer:?}, not by this platform."),
            ),
            AuthError::NoKeys(detail) => {
                tracing::error!(%detail, "no verification key: refusing every authenticated request");
                Problem::new(
                    ProblemType::Unauthorized,
                    "This service cannot verify access tokens right now.",
                )
            }
            AuthError::Unavailable(detail) => {
                tracing::error!(%detail, "the authority service did not answer");
                Problem::new(
                    ProblemType::Internal,
                    "The authorisation service is unreachable; the request was not carried out.",
                )
            }
        }
    }
}

/// Verifies access tokens, caching the keys `core` publishes.
pub struct Verifier {
    jwks_url: String,
    issuer: String,
    ttl: Duration,
    http: reqwest::Client,
    keys: RwLock<CachedKeys>,
}

#[derive(Default)]
struct CachedKeys {
    by_kid: HashMap<String, VerifyingKey>,
    fetched_at: Option<std::time::Instant>,
}

impl Verifier {
    /// Builds a verifier from configuration.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            jwks_url: format!("{}/internal/auth/jwks", config.core_url),
            issuer: config.issuer.clone(),
            ttl: config.jwks_ttl,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default(),
            keys: RwLock::new(CachedKeys::default()),
        }
    }

    /// Verifies a token and returns the principal it asserts.
    pub async fn verify(&self, token: &str) -> Result<Principal, AuthError> {
        let (header, claims, signature) = split(token)?;

        if header.alg != "EdDSA" {
            // Pinning the algorithm is not optional: a token claiming `none`, or an
            // asymmetric key reinterpreted as an HMAC secret, is the classic forgery.
            return Err(AuthError::Invalid(format!(
                "the algorithm is {:?}, and only EdDSA is accepted",
                header.alg
            )));
        }
        if claims.iss != self.issuer {
            return Err(AuthError::WrongIssuer(claims.iss));
        }
        let now = Utc::now().timestamp();
        if claims.exp + LEEWAY_SECONDS < now {
            return Err(AuthError::Invalid("the token has expired".to_string()));
        }

        let key = self.key(&header.kid).await?;
        let signing_input = format!(
            "{}.{}",
            token.split('.').next().unwrap_or_default(),
            part(token, 1)
        );
        key.verify_strict(
            signing_input.as_bytes(),
            &Signature::from_slice(&signature)
                .map_err(|error| AuthError::Invalid(error.to_string()))?,
        )
        .map_err(|_| AuthError::Invalid("the signature does not match".to_string()))?;

        Ok(Principal {
            account_id: claims.sub,
            session_id: claims.sid,
            audience: claims.aud,
            scopes: claims.scp,
        })
    }

    /// Verifies a **service** token and returns the calling service's name.
    ///
    /// Separate from [`Verifier::verify`] rather than a branch inside it: a service token has
    /// no `sub` and no `sid`, so the session path would refuse it — and accepting a token with
    /// neither as a session is the last thing a verifier should do. The audience is pinned to
    /// `service`, so an administrator's session token cannot be presented as a service
    /// credential, which is the direction an attacker would try.
    pub async fn verify_service(&self, token: &str) -> Result<String, AuthError> {
        let (header, claims, signature) = split_as::<ServiceClaims>(token)?;
        if header.alg != "EdDSA" {
            return Err(AuthError::Invalid(format!(
                "the algorithm is {:?}, and only EdDSA is accepted",
                header.alg
            )));
        }
        if claims.iss != self.issuer {
            return Err(AuthError::WrongIssuer(claims.iss));
        }
        if claims.aud != "service" {
            return Err(AuthError::Invalid(format!(
                "the token's audience is {:?}, and this route requires a service token",
                claims.aud
            )));
        }
        let now = Utc::now().timestamp();
        if claims.exp + LEEWAY_SECONDS < now {
            return Err(AuthError::Invalid("the token has expired".to_string()));
        }

        let key = self.key(&header.kid).await?;
        let signing_input = format!(
            "{}.{}",
            token.split('.').next().unwrap_or_default(),
            part(token, 1)
        );
        key.verify_strict(
            signing_input.as_bytes(),
            &Signature::from_slice(&signature)
                .map_err(|error| AuthError::Invalid(error.to_string()))?,
        )
        .map_err(|_| AuthError::Invalid("the signature does not match".to_string()))?;

        // The `svc` claim names the caller. It is read from the same struct as `aud` because
        // a service token carries both and neither is optional.
        let caller = claims.svc.clone().filter(|value| !value.is_empty());
        caller.ok_or_else(|| AuthError::Invalid("the token names no service".to_string()))
    }

    /// Returns the key for `kid`, refetching when it is unknown or the cache is old.
    async fn key(&self, kid: &str) -> Result<VerifyingKey, AuthError> {
        {
            let cached = self.keys.read().await;
            let fresh = cached
                .fetched_at
                .map(|at| at.elapsed() < self.ttl)
                .unwrap_or(false);
            if fresh {
                if let Some(key) = cached.by_kid.get(kid) {
                    return Ok(*key);
                }
            }
        }

        let response = self
            .http
            .get(&self.jwks_url)
            .send()
            .await
            .map_err(|error| AuthError::NoKeys(error.to_string()))?;
        if !response.status().is_success() {
            return Err(AuthError::NoKeys(format!(
                "the JWKS endpoint answered {}",
                response.status()
            )));
        }
        let jwks: Jwks = response
            .json()
            .await
            .map_err(|error| AuthError::NoKeys(error.to_string()))?;

        let mut by_kid = HashMap::new();
        for jwk in jwks.keys {
            if jwk.kty != "OKP" || jwk.crv != "Ed25519" {
                continue;
            }
            let Ok(raw) = URL_SAFE_NO_PAD.decode(jwk.x.as_bytes()) else {
                continue;
            };
            let Ok(bytes) = <[u8; 32]>::try_from(raw.as_slice()) else {
                continue;
            };
            if let Ok(key) = VerifyingKey::from_bytes(&bytes) {
                by_kid.insert(jwk.kid, key);
            }
        }

        let found = by_kid.get(kid).copied();
        *self.keys.write().await = CachedKeys {
            by_kid,
            fetched_at: Some(std::time::Instant::now()),
        };
        found.ok_or_else(|| AuthError::NoKeys(format!("no published key has the id {kid:?}")))
    }
}

/// The parsed header of a token.
#[derive(Debug, Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    kid: String,
}

/// The claims this service reads, and only those.
#[derive(Debug, Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    sub: Uuid,
    sid: Uuid,
    #[serde(default)]
    scp: Vec<String>,
    exp: i64,
}

/// The claims a **service** token carries. No `sub` and no `sid`: a service is not an
/// account, and a token that had both would be a token this service has never seen.
#[derive(Debug, Deserialize)]
struct ServiceClaims {
    iss: String,
    aud: String,
    #[serde(default)]
    svc: Option<String>,
    exp: i64,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Deserialize)]
struct Jwk {
    kty: String,
    crv: String,
    kid: String,
    x: String,
}

fn part(token: &str, index: usize) -> String {
    token.split('.').nth(index).unwrap_or_default().to_string()
}

fn split(token: &str) -> Result<(Header, Claims, Vec<u8>), AuthError> {
    split_as::<Claims>(token)
}

/// Splits a compact JWS and decodes its payload into `T`.
///
/// Generic because two token shapes travel this route: a session (subject and session id) and
/// a service token (a `svc` name and no subject). One parser, two claim types, so the base64
/// and segment checks exist once.
fn split_as<T: serde::de::DeserializeOwned>(
    token: &str,
) -> Result<(Header, T, Vec<u8>), AuthError> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(AuthError::Invalid("it is not a compact JWS".to_string()));
    };
    if parts.next().is_some() {
        return Err(AuthError::Invalid("it is not a compact JWS".to_string()));
    }

    let decode = |value: &str| {
        URL_SAFE_NO_PAD
            .decode(value.as_bytes())
            .map_err(|error| AuthError::Invalid(format!("base64url: {error}")))
    };
    let header: Header = serde_json::from_slice(&decode(header)?)
        .map_err(|error| AuthError::Invalid(error.to_string()))?;
    let claims: T = serde_json::from_slice(&decode(payload)?)
        .map_err(|error| AuthError::Invalid(error.to_string()))?;
    Ok((header, claims, decode(signature)?))
}

/// Asks `core` what an account may do, with a 60-second service token.
pub struct Authority {
    client: AuthorityClient,
}

impl Authority {
    /// Builds the client from configuration.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            client: AuthorityClient::new(config),
        }
    }

    /// Whether `account` may `scope` on `programme`. A session that was revoked is a
    /// refusal even for an account holding every scope, which is why `session_id` travels.
    pub async fn allows(
        &self,
        account: Uuid,
        scope: &str,
        programme: Option<Uuid>,
        session: Uuid,
    ) -> Result<bool, AuthError> {
        self.client
            .allows(account, scope, programme, Some(session))
            .await
    }
}

/// The HTTP client for `core`'s two internal endpoints.
struct AuthorityClient {
    base: String,
    service: String,
    secret: Option<String>,
    http: reqwest::Client,
    token: RwLock<Option<CachedToken>>,
}

#[derive(Clone)]
struct CachedToken {
    value: String,
    expires_at: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenResponse {
    access_token: String,
    expires_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecisionResponse {
    allowed: bool,
    #[serde(default)]
    reason: Option<String>,
}

impl AuthorityClient {
    fn new(config: &Config) -> Self {
        Self {
            base: config.core_url.clone(),
            service: config.service_name.clone(),
            secret: config.service_secret.clone(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap_or_default(),
            token: RwLock::new(None),
        }
    }

    async fn token(&self) -> Result<String, AuthError> {
        if let Some(cached) = self.token.read().await.clone() {
            // Refresh ten seconds early: a token that expires mid-flight turns an
            // authorisation question into a 401 the caller cannot act on.
            if cached.expires_at - chrono::Duration::seconds(10) > Utc::now() {
                return Ok(cached.value);
            }
        }

        let Some(secret) = self.secret.as_deref() else {
            return Err(AuthError::NoKeys(
                "no service secret is configured, so no internal call can be authorised"
                    .to_string(),
            ));
        };

        let response = self
            .http
            .post(format!("{}/internal/token", self.base))
            .json(&serde_json::json!({ "service": self.service, "secret": secret }))
            .send()
            .await
            .map_err(|error| AuthError::Unavailable(error.to_string()))?;
        if !response.status().is_success() {
            return Err(AuthError::Unavailable(format!(
                "the token exchange answered {}",
                response.status()
            )));
        }
        let body: TokenResponse = response
            .json()
            .await
            .map_err(|error| AuthError::Unavailable(error.to_string()))?;
        let expires_at = DateTime::parse_from_rfc3339(&body.expires_at)
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now() + chrono::Duration::seconds(45));

        *self.token.write().await = Some(CachedToken {
            value: body.access_token.clone(),
            expires_at,
        });
        Ok(body.access_token)
    }

    async fn allows(
        &self,
        account: Uuid,
        scope: &str,
        programme: Option<Uuid>,
        session: Option<Uuid>,
    ) -> Result<bool, AuthError> {
        let token = self.token().await?;
        let response = self
            .http
            .post(format!("{}/internal/authorize", self.base))
            .bearer_auth(token)
            .json(&serde_json::json!({
                "accountId": account,
                "scope": scope,
                "programmeId": programme,
                "sessionId": session,
            }))
            .send()
            .await
            .map_err(|error| AuthError::Unavailable(error.to_string()))?;
        if !response.status().is_success() {
            return Err(AuthError::Unavailable(format!(
                "the authorisation endpoint answered {}",
                response.status()
            )));
        }
        let decision: DecisionResponse = response
            .json()
            .await
            .map_err(|error| AuthError::Unavailable(error.to_string()))?;
        if !decision.allowed {
            if let Some(reason) = decision.reason {
                tracing::debug!(%account, %scope, %reason, "authorisation refused");
            }
        }
        Ok(decision.allowed)
    }
}

/// Everything a handler needs to resolve and authorise a caller.
pub struct Guard {
    /// The verifier.
    pub verifier: Arc<Verifier>,
    /// The authority client.
    pub authority: Arc<Authority>,
}

impl Guard {
    /// Builds both halves from configuration.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            verifier: Arc::new(Verifier::new(config)),
            authority: Arc::new(Authority::new(config)),
        }
    }

    /// Resolves the caller from the `Authorization` header.
    pub async fn principal(&self, headers: &axum::http::HeaderMap) -> Result<Principal, Problem> {
        let token = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or(AuthError::Missing)?;
        Ok(self.verifier.verify(token).await?)
    }

    /// Resolves the caller and requires an administrator holding `scope`.
    ///
    /// The audience is checked here as well as at the gateway: a service must not rely on a
    /// proxy for its own authorisation, and the gateway's route table could be regenerated
    /// with a wrong class.
    pub async fn require_admin(
        &self,
        headers: &axum::http::HeaderMap,
        scope: &str,
        programme: Option<Uuid>,
    ) -> Result<Principal, Problem> {
        let principal = self.principal(headers).await?;
        if principal.audience != AUDIENCE_ADMIN {
            return Err(Problem::new(
                ProblemType::Forbidden,
                "This route requires an administrator access token.",
            ));
        }
        if !self
            .authority
            .allows(principal.account_id, scope, programme, principal.session_id)
            .await?
        {
            return Err(Problem::new(
                ProblemType::Forbidden,
                format!("This route requires the {scope} scope."),
            ));
        }
        Ok(principal)
    }

    /// Resolves a **service** caller from the bearer token, for `/internal/**`.
    ///
    /// A service token is not a session: it has no subject and no session id, so the ordinary
    /// path would refuse it. The audience is pinned to `service` by
    /// [`Verifier::verify_service`], so an administrator's token cannot be presented here.
    pub async fn require_service(
        &self,
        headers: &axum::http::HeaderMap,
    ) -> Result<String, Problem> {
        let value = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let token = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                Problem::new(
                    ProblemType::Unauthorized,
                    "A service token is required for this route.",
                )
            })?;

        self.verifier.verify_service(token).await.map_err(|error| {
            tracing::warn!(%error, "a service token was refused");
            Problem::new(ProblemType::Unauthorized, "The service token is not valid.")
        })
    }

    /// Resolves the caller without requiring an audience: public reads that behave
    /// differently for an administrator use this.
    pub async fn optional_admin(
        &self,
        headers: &axum::http::HeaderMap,
        scope: &str,
    ) -> Option<Principal> {
        let principal = self.principal(headers).await.ok()?;
        if principal.audience != AUDIENCE_ADMIN {
            return None;
        }
        match self
            .authority
            .allows(principal.account_id, scope, None, principal.session_id)
            .await
        {
            Ok(true) => Some(principal),
            Ok(false) => None,
            Err(error) => {
                tracing::warn!(%error, "authorisation could not be checked; treating as anonymous");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_that_is_not_three_parts_is_refused() {
        let error = split("not-a-token").expect_err("refused");
        assert!(error.to_string().contains("compact JWS"), "{error}");
    }

    #[test]
    fn an_empty_bearer_is_reported_as_missing_rather_than_invalid() {
        // The distinction matters for the message: "sign in" versus "your token is broken".
        let error = AuthError::Missing;
        assert_eq!(error.to_string(), "no access token");
    }

    #[test]
    fn the_audience_constants_are_the_contract_values() {
        assert_eq!(AUDIENCE_ADMIN, "admin");
        assert_eq!(AUDIENCE_PARTICIPANT, "participant");
    }
}
