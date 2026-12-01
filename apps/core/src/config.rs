//! Configuration for `core`, read once from the environment.
//!
//! Two rules, both learned from the gateway's configuration package:
//!
//!   * **Configuration, never a secret stored in the image.** The database URL and
//!     the two keys arrive in the environment from Kubernetes Secrets. Nothing here
//!     is committed.
//!   * **A bad value stops the process.** A service that starts with a 10-second
//!     access-token lifetime, or with a key of the wrong length, produces behaviour
//!     nobody can explain later. Refusing to start is the honest failure.

use std::time::Duration;

use base64::Engine as _;

/// Default listen address. Matches every other service and the Service object.
pub const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:8080";

/// The lifetime of an administrator access token: ten minutes.
pub const DEFAULT_ACCESS_TTL: Duration = Duration::from_secs(600);
/// Idle lifetime of a **participant** session: thirty minutes without use.
pub const DEFAULT_REFRESH_IDLE: Duration = Duration::from_secs(30 * 60);
/// Absolute lifetime of a **participant** session: eight hours from sign-in, used or not.
pub const DEFAULT_REFRESH_ABSOLUTE: Duration = Duration::from_secs(8 * 60 * 60);

/// Idle lifetime of an **administrator** session: two hours without use.
///
/// Administrators work in shifts with a console open, and a thirty-minute idle timeout meant
/// signing in with a second factor several times an afternoon. The trade is explicit: a longer
/// window is a longer stolen-cookie window, so privileged operations still require a **fresh**
/// proof — `fresh_until` asks for the password and a code within five minutes of any role
/// change, MFA reset or destructive action (ADR-0022).
pub const DEFAULT_ADMIN_REFRESH_IDLE: Duration = Duration::from_secs(2 * 60 * 60);
/// Absolute lifetime of an administrator session: seven days from sign-in, used or not.
///
/// The outer bound on a leaked refresh token: however regularly it is used, it dies seven days
/// after sign-in.
pub const DEFAULT_ADMIN_REFRESH_ABSOLUTE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long a replay of a rotated refresh token is treated as a race rather than as theft.
///
/// A browser with two tabs, or a request retried on a flaky connection, refreshes twice with
/// one token; the second attempt is a replay through nobody's fault. Inside this window the
/// replay is refused **without** revoking the session — the client already holds the new cookie
/// from whichever request won — and outside it the session is revoked as stolen (ADR-0022).
pub const DEFAULT_REFRESH_REUSE_GRACE: Duration = Duration::from_secs(15);
/// How long a second-factor challenge stays answerable.
pub const DEFAULT_CHALLENGE_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a pending MFA enrolment can be confirmed before it must be restarted.
pub const DEFAULT_ENROLMENT_TTL: Duration = Duration::from_secs(15 * 60);

/// Failed administrator logins allowed per key inside one window.
pub const DEFAULT_LOGIN_RATE_LIMIT: i64 = 5;
/// The window for [`DEFAULT_LOGIN_RATE_LIMIT`].
pub const DEFAULT_LOGIN_RATE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Wrong passwords that lock an account.
pub const DEFAULT_LOCKOUT_THRESHOLD: i32 = 5;
/// How long an account stays locked.
pub const DEFAULT_LOCKOUT_DURATION: Duration = Duration::from_secs(15 * 60);

/// Wrong second-factor codes allowed per challenge before it is burned.
pub const CHALLENGE_ATTEMPT_LIMIT: i32 = 5;

/// How long a presigned URL stays valid: fifteen minutes.
///
/// Long enough for one part on a poor mobile connection, short enough that a leaked URL is
/// not a standing grant. A read URL for a reviewer uses a shorter one — see
/// `http::evidence`.
pub const DEFAULT_PRESIGN_TTL: Duration = Duration::from_secs(15 * 60);

/// The issuer claim. The gateway refuses any other value, so it is a constant of
/// the deployment rather than a per-environment setting.
pub const TOKEN_ISSUER: &str = "myota-core";

/// Everything `core` needs to run.
#[derive(Clone)]
pub struct Config {
    /// Address to listen on.
    pub listen_addr: String,
    /// `myota_core` connection URL. Points at the pooler, never at PostgreSQL.
    pub database_url: String,
    /// Ed25519 seed used to sign access tokens. The gateway fetches the public half.
    pub token_seed: [u8; 32],
    /// Key id published with the signature, so the gateway can pick the right key
    /// during a rollover.
    pub token_key_id: String,
    /// AES-256-GCM key that encrypts TOTP seeds at rest.
    pub mfa_key: [u8; 32],
    /// The label a TOTP app shows: `otpauth://totp/Myota:admin@example.org`.
    pub otp_issuer: String,
    /// Access-token lifetime.
    pub access_ttl: Duration,
    /// Participant refresh idle lifetime — extended on every rotation.
    pub refresh_idle: Duration,
    /// Participant refresh absolute lifetime — never extended.
    pub refresh_absolute: Duration,
    /// Administrator refresh idle lifetime.
    pub admin_refresh_idle: Duration,
    /// Administrator refresh absolute lifetime.
    pub admin_refresh_absolute: Duration,
    /// How long a rotated token's replay counts as a race rather than theft.
    pub refresh_reuse_grace: Duration,
    /// Challenge lifetime.
    pub challenge_ttl: Duration,
    /// Pending-enrolment lifetime.
    pub enrolment_ttl: Duration,
    /// Failed logins allowed per key per window.
    pub login_rate_limit: i64,
    /// The rate-limit window.
    pub login_rate_window: Duration,
    /// Wrong passwords before an account locks.
    pub lockout_threshold: i32,
    /// How long a locked account stays locked.
    pub lockout_duration: Duration,
    /// Service credentials, by service name.
    ///
    /// A service that can present one of these gets a sixty-second token from
    /// `/internal/token`. Empty means no service may call an internal endpoint, which is
    /// the correct default: a caller that was never issued a credential cannot obtain
    /// authority by asking for it.
    ///
    /// Held as plaintext because they arrive in an environment variable from a Secret
    /// either way, and the comparison is constant-time. Hashing them here would protect
    /// nothing a `kubectl describe pod` does not already reveal to anyone who can read
    /// the pod.
    pub service_clients: std::collections::BTreeMap<String, String>,
    /// The participant application's origin. Links in email are built from it — a link
    /// built from the request's `Host` would be whatever the caller's proxy said.
    pub public_base_url: String,
    /// `development`, `test` or `production`. Only one decision depends on it today: the
    /// maildrop transport is refused in production.
    pub environment: String,
    /// The envelope sender for mail.
    pub mail_from: String,
    /// The display name on `From:`.
    pub mail_from_name: String,
    /// How to send mail, or `None` when the deployment has no transport (the worker
    /// refuses to start; the API keeps queuing).
    pub mail_transport: Option<crate::mail::Transport>,
    /// Whether to take the client address from `X-Forwarded-For`. True behind the
    /// gateway, false when the service is addressed directly — otherwise a caller
    /// could choose its own rate-limit bucket by inventing a header.
    pub trust_forwarded_for: bool,
    /// Where `geodata` is, for the consumer. Empty means this deployment does not consume its
    /// feed, and `core puller` refuses to start rather than polling a URL that is not there.
    pub geodata_url: String,
    /// Object storage, when it is configured.
    ///
    /// `None` when nothing is set, which is a valid deployment: the service starts, serves
    /// everything, and refuses an evidence upload with a sentence naming what is missing.
    /// That is the same rule `geodata` follows, and for the same reason — a missing
    /// credential must not take the catalogue down.
    pub storage: Option<StorageConfig>,
}

impl std::fmt::Debug for Config {
    /// Deliberately omits the database password and both keys: a `Debug` that
    /// prints them is a `tracing::debug!` away from a credential in a log.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Config")
            .field("listen_addr", &self.listen_addr)
            .field("database_url", &"<redacted>")
            .field("token_key_id", &self.token_key_id)
            .field("otp_issuer", &self.otp_issuer)
            .field("access_ttl", &self.access_ttl)
            .field("refresh_idle", &self.refresh_idle)
            .field("refresh_absolute", &self.refresh_absolute)
            .field("admin_refresh_idle", &self.admin_refresh_idle)
            .field("admin_refresh_absolute", &self.admin_refresh_absolute)
            .field("refresh_reuse_grace", &self.refresh_reuse_grace)
            .field("trust_forwarded_for", &self.trust_forwarded_for)
            .field("public_base_url", &self.public_base_url)
            .field("environment", &self.environment)
            .field("mail_from", &self.mail_from)
            .field("mail_transport", &self.mail_transport)
            .field(
                "service_clients",
                &self.service_clients.keys().collect::<Vec<_>>(),
            )
            .field("storage", &self.storage)
            .finish()
    }
}

/// A configuration value that cannot be used, named well enough to fix.
#[derive(Debug, thiserror::Error)]
#[error("config: {0}")]
pub struct ConfigError(pub String);

impl Config {
    /// Reads the configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads the configuration from a lookup function, so tests need no environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let database_url = database_url(&lookup)?;

        Ok(Self {
            listen_addr: lookup("CORE_LISTEN_ADDR")
                .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string()),
            database_url,
            token_seed: key(&lookup, "CORE_JWT_SEED_BASE64", 32)?,
            token_key_id: lookup("CORE_JWT_KEY_ID").unwrap_or_else(|| "core-1".to_string()),
            mfa_key: key(&lookup, "CORE_MFA_KEY_BASE64", 32)?,
            otp_issuer: lookup("CORE_OTP_ISSUER").unwrap_or_else(|| "Myota".to_string()),
            access_ttl: seconds(&lookup, "CORE_ACCESS_TTL_SECONDS", DEFAULT_ACCESS_TTL)?,
            refresh_idle: seconds(&lookup, "CORE_REFRESH_IDLE_SECONDS", DEFAULT_REFRESH_IDLE)?,
            refresh_absolute: seconds(
                &lookup,
                "CORE_REFRESH_ABSOLUTE_SECONDS",
                DEFAULT_REFRESH_ABSOLUTE,
            )?,
            admin_refresh_idle: seconds(
                &lookup,
                "CORE_ADMIN_REFRESH_IDLE_SECONDS",
                DEFAULT_ADMIN_REFRESH_IDLE,
            )?,
            admin_refresh_absolute: seconds(
                &lookup,
                "CORE_ADMIN_REFRESH_ABSOLUTE_SECONDS",
                DEFAULT_ADMIN_REFRESH_ABSOLUTE,
            )?,
            refresh_reuse_grace: seconds(
                &lookup,
                "CORE_REFRESH_REUSE_GRACE_SECONDS",
                DEFAULT_REFRESH_REUSE_GRACE,
            )?,
            challenge_ttl: seconds(&lookup, "CORE_CHALLENGE_TTL_SECONDS", DEFAULT_CHALLENGE_TTL)?,
            enrolment_ttl: seconds(&lookup, "CORE_ENROLMENT_TTL_SECONDS", DEFAULT_ENROLMENT_TTL)?,
            login_rate_limit: integer(&lookup, "CORE_LOGIN_RATE_LIMIT", DEFAULT_LOGIN_RATE_LIMIT)?,
            login_rate_window: seconds(
                &lookup,
                "CORE_LOGIN_RATE_WINDOW_SECONDS",
                DEFAULT_LOGIN_RATE_WINDOW,
            )?,
            lockout_threshold: integer_i32(
                &lookup,
                "CORE_LOCKOUT_THRESHOLD",
                DEFAULT_LOCKOUT_THRESHOLD,
            )?,
            lockout_duration: seconds(&lookup, "CORE_LOCKOUT_SECONDS", DEFAULT_LOCKOUT_DURATION)?,
            public_base_url: lookup("CORE_PUBLIC_BASE_URL")
                .unwrap_or_else(|| "http://localhost:5173".to_string())
                .trim_end_matches('/')
                .to_string(),
            environment: lookup("CORE_ENVIRONMENT")
                .unwrap_or_else(|| "development".to_string())
                .trim()
                .to_lowercase(),
            mail_from: lookup("CORE_MAIL_FROM")
                .unwrap_or_else(|| "no-reply@myota.local".to_string()),
            mail_from_name: lookup("CORE_MAIL_FROM_NAME").unwrap_or_else(|| "MyOTA".to_string()),
            mail_transport: mail_transport(&lookup)?,
            service_clients: service_clients(&lookup)?,
            trust_forwarded_for: boolean(&lookup, "CORE_TRUST_FORWARDED_FOR", true)?,
            geodata_url: lookup("CORE_GEODATA_URL")
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_string(),
            storage: StorageConfig::from_lookup(&lookup)?,
        })
    }
}

/// Object storage, as `core` needs it: where storage is, who we are, and which bucket
/// holds the records.
///
/// The credential is shared with `geodata` (one user per environment, ADR-0009) and the
/// bucket is not: `geodata` writes import sources, `core` writes callsign evidence, and the
/// two live in different buckets so a mistake in one cannot reach the other.
#[derive(Clone)]
pub struct StorageConfig {
    /// Everything the shared client needs.
    pub settings: myota_storage::Settings,
    /// The bucket evidence and certificates live in.
    pub records_bucket: String,
}

impl std::fmt::Debug for StorageConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StorageConfig")
            .field("settings", &self.settings)
            .field("records_bucket", &self.records_bucket)
            .finish()
    }
}

impl StorageConfig {
    /// Reads the storage configuration.
    ///
    /// `None` when `CORE_S3_ENDPOINT` is unset — an environment that has not provisioned
    /// Silo yet. A partial configuration is an error rather than a silent `None`: a client
    /// that signs for one host and reads from another fails as `SignatureDoesNotMatch`
    /// somewhere far from the value that caused it.
    fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ConfigError> {
        let get = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());

        let Some(endpoint) = get("CORE_S3_ENDPOINT") else {
            // A credential without an endpoint is a half-configured deployment, and it is
            // worth saying so rather than starting as though nothing were configured.
            if get("CORE_S3_ACCESS_KEY").is_some() {
                return Err(ConfigError(
                    "CORE_S3_ACCESS_KEY is set but CORE_S3_ENDPOINT is not: storage is \
                     half-configured"
                        .into(),
                ));
            }
            return Ok(None);
        };

        let required = |name: &'static str| {
            get(name).ok_or_else(|| {
                ConfigError(format!("{name} is required when CORE_S3_ENDPOINT is set"))
            })
        };
        Ok(Some(Self {
            settings: myota_storage::Settings {
                endpoint: endpoint.trim_end_matches('/').to_string(),
                signing_endpoint: required("CORE_S3_SIGNING_ENDPOINT")?
                    .trim_end_matches('/')
                    .to_string(),
                region: get("CORE_S3_REGION").unwrap_or_else(|| "us-east-1".to_string()),
                access_key: required("CORE_S3_ACCESS_KEY")?,
                secret_key: required("CORE_S3_SECRET_KEY")?,
                presign_ttl: seconds(lookup, "CORE_S3_PRESIGN_TTL_SECONDS", DEFAULT_PRESIGN_TTL)?,
            },
            records_bucket: required("CORE_S3_BUCKET_RECORDS")?,
        }))
    }
}

/// The connection URL, from `CORE_DATABASE_URL` or from its parts.
///
/// Two forms because they serve different readers. A URL is what an operator has in
/// a shell; discrete variables are what a Deployment can assemble from a Secret,
/// since a container environment cannot concatenate a password into a string.
/// AGENTS.md rule 8 prefers the discrete form for exactly this reason — the password
/// stays in the Secret, and the host, port and database name stay configuration.
fn database_url(lookup: &impl Fn(&str) -> Option<String>) -> Result<String, ConfigError> {
    if let Some(url) = lookup("CORE_DATABASE_URL").filter(|value| !value.trim().is_empty()) {
        if !url.starts_with("postgres://") && !url.starts_with("postgresql://") {
            return Err(ConfigError(
                "CORE_DATABASE_URL must be a postgres:// or postgresql:// URL".into(),
            ));
        }
        return Ok(url);
    }

    let host = required(lookup, "CORE_DB_HOST")?;
    let name = required(lookup, "CORE_DB_NAME")?;
    let user = required(lookup, "CORE_DB_USER")?;
    // The password is required here even though a trust-authenticated local server
    // does not use one: in the cluster it always exists, and a missing Secret key
    // should stop the pod rather than produce a URL that fails at the first query.
    let password = required(lookup, "CORE_DB_PASSWORD")?;
    let port = lookup("CORE_DB_PORT").unwrap_or_else(|| "5432".to_string());
    let sslmode = lookup("CORE_DB_SSLMODE").unwrap_or_else(|| "disable".to_string());

    Ok(format!(
        "postgres://{}:{}@{}:{}/{}?sslmode={}",
        urlencode(&user),
        urlencode(&password),
        host,
        port,
        name,
        sslmode
    ))
}

/// Percent-encodes the characters that would end the user-info section of a URL.
///
/// A password is arbitrary bytes-as-text and will eventually contain one of these;
/// a DSN that breaks on an `@` in a password is a deploy that fails for a reason
/// nobody can see in the values file.
fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn required(lookup: &impl Fn(&str) -> Option<String>, name: &str) -> Result<String, ConfigError> {
    match lookup(name) {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(ConfigError(format!("{name} is not set"))),
    }
}

/// Reads `CORE_SERVICE_CLIENTS`: a JSON object of service name to secret.
///
/// A JSON object rather than one variable per service because the set is deployment
/// data, not a schema: adding a service should not need a code change, and a malformed
/// value should stop the process rather than silently authorising nobody.
/// How this deployment sends mail, or `None` when it has no way to.
///
/// `maildrop` is refused in production: a transport that writes mail to a file and reports
/// it delivered is a way to have every verification email silently go nowhere on the one
/// environment where that matters.
fn mail_transport(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<Option<crate::mail::Transport>, ConfigError> {
    use crate::mail::{SmtpSettings, Tls, Transport};
    use std::path::PathBuf;

    let environment = lookup("CORE_ENVIRONMENT")
        .unwrap_or_else(|| "development".to_string())
        .trim()
        .to_lowercase();
    let raw = lookup("CORE_MAIL_TRANSPORT")
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());

    match raw.as_deref() {
        None => Ok(None),
        Some("maildrop") => {
            if environment == "production" {
                return Err(ConfigError(
                    "CORE_MAIL_TRANSPORT=maildrop is refused in production: it writes mail to \
                     a file and reports it delivered. Configure SMTP for this deployment."
                        .into(),
                ));
            }
            let directory = lookup("CORE_MAIL_DIR")
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "/var/lib/myota/maildrop".to_string());
            Ok(Some(Transport::Maildrop(PathBuf::from(directory))))
        }
        Some("smtp") => {
            let host = required(lookup, "CORE_SMTP_HOST")?;
            let port: u16 = required(lookup, "CORE_SMTP_PORT")?
                .parse()
                .map_err(|_| ConfigError("CORE_SMTP_PORT is not a port number".into()))?;
            let tls = match lookup("CORE_SMTP_TLS")
                .unwrap_or_else(|| "starttls".to_string())
                .trim()
                .to_lowercase()
                .as_str()
            {
                "starttls" => Tls::StartTls,
                "implicit" => Tls::Implicit,
                "none" => Tls::None,
                other => {
                    return Err(ConfigError(format!(
                        "CORE_SMTP_TLS is {other:?}; use starttls, implicit or none"
                    )))
                }
            };
            // A relay on loopback or a private network may be plaintext; one across the
            // internet may not. Refusing the combination is the difference between a
            // configured relay and a credential sent in the clear.
            if tls == Tls::None
                && !looks_private(&host)
                && lookup("CORE_SMTP_ALLOW_PLAINTEXT")
                    .map(|value| value.trim().to_lowercase())
                    .as_deref()
                    != Some("true")
            {
                return Err(ConfigError(format!(
                    "CORE_SMTP_TLS=none for the non-local host {host:?}; set \
                     CORE_SMTP_ALLOW_PLAINTEXT=true to accept sending credentials in the clear"
                )));
            }
            let username = lookup("CORE_SMTP_USERNAME").filter(|value| !value.trim().is_empty());
            let password = lookup("CORE_SMTP_PASSWORD").filter(|value| !value.trim().is_empty());
            if username.is_some() != password.is_some() {
                return Err(ConfigError(
                    "CORE_SMTP_USERNAME and CORE_SMTP_PASSWORD are set one without the other"
                        .into(),
                ));
            }
            Ok(Some(Transport::Smtp(SmtpSettings {
                host,
                port,
                tls,
                username,
                password,
                from: lookup("CORE_MAIL_FROM")
                    .unwrap_or_else(|| "no-reply@myota.local".to_string()),
                from_name: lookup("CORE_MAIL_FROM_NAME").unwrap_or_else(|| "MyOTA".to_string()),
            })))
        }
        Some(other) => Err(ConfigError(format!(
            "CORE_MAIL_TRANSPORT is {other:?}; use smtp or maildrop"
        ))),
    }
}

/// Whether a host is loopback or a cluster-local name, where plaintext is acceptable.
fn looks_private(host: &str) -> bool {
    host == "localhost"
        || host == "127.0.0.1"
        || host == "::1"
        || host.ends_with(".svc.cluster.local")
        || host.ends_with(".local")
}

/// Reads `CORE_MAIL_TRANSPORT`'s maildrop directory, for the chart's own documentation.
fn service_clients(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<std::collections::BTreeMap<String, String>, ConfigError> {
    let Some(raw) = lookup("CORE_SERVICE_CLIENTS").filter(|value| !value.trim().is_empty()) else {
        return Ok(std::collections::BTreeMap::new());
    };

    let parsed: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&raw).map_err(|error| {
            ConfigError(format!(
                "CORE_SERVICE_CLIENTS is not a JSON object: {error}"
            ))
        })?;

    for (service, secret) in &parsed {
        if service.is_empty()
            || !service
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(ConfigError(format!(
                "CORE_SERVICE_CLIENTS names {service:?}, which is not a lowercase service name"
            )));
        }
        // 32 characters is the shortest a secret of this kind should be: it is compared
        // for equality, and a short one is guessable by a caller who can reach the
        // endpoint at all.
        if secret.len() < 32 {
            return Err(ConfigError(format!(
                "CORE_SERVICE_CLIENTS gives {service} a secret shorter than 32 characters"
            )));
        }
    }

    Ok(parsed)
}

fn boolean(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: bool,
) -> Result<bool, ConfigError> {
    match lookup(name) {
        None => Ok(default),
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            other => Err(ConfigError(format!("{name} = {other:?} is not a boolean"))),
        },
    }
}

fn integer(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: i64,
) -> Result<i64, ConfigError> {
    match lookup(name) {
        None => Ok(default),
        Some(value) => {
            let parsed: i64 = value
                .trim()
                .parse()
                .map_err(|_| ConfigError(format!("{name} = {value:?} is not an integer")))?;
            if parsed <= 0 {
                return Err(ConfigError(format!(
                    "{name} must be positive, got {parsed}"
                )));
            }
            Ok(parsed)
        }
    }
}

fn integer_i32(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: i32,
) -> Result<i32, ConfigError> {
    let value = integer(lookup, name, i64::from(default))?;
    i32::try_from(value).map_err(|_| ConfigError(format!("{name} = {value} is out of range")))
}

fn seconds(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: Duration,
) -> Result<Duration, ConfigError> {
    let value = integer(lookup, name, default.as_secs() as i64)?;
    Ok(Duration::from_secs(value as u64))
}

/// Reads a base64 key of an exact length.
///
/// Both key encodings are accepted — standard and URL-safe, with or without
/// padding — because an operator generating one with `head -c 32 | base64` and an
/// operator generating one with `openssl rand -base64 32 | tr '+/' '-_'` should not
/// get different answers. The length check is not a formality: a 16-byte AES key
/// silently changes the cipher to AES-128 in some APIs, and this one insists.
fn key(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    length: usize,
) -> Result<[u8; 32], ConfigError> {
    let encoded = required(lookup, name)?;
    let trimmed = encoded.trim();

    let decoded = [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ]
    .iter()
    .find_map(|engine| engine.decode(trimmed).ok())
    .ok_or_else(|| ConfigError(format!("{name} is not valid base64")))?;

    if decoded.len() != length {
        return Err(ConfigError(format!(
            "{name} must decode to {length} bytes, got {}",
            decoded.len()
        )));
    }
    let mut bytes = [0_u8; 32];
    bytes.copy_from_slice(&decoded);
    Ok(bytes)
}

impl Config {
    /// The idle and absolute lifetimes for a session of `audience`.
    ///
    /// One function rather than a `match` at each call site: the two logins are configured
    /// separately (ADR-0022), and a third caller that forgot which is which would hand an
    /// administrator session a participant's timeout.
    #[must_use]
    pub fn session_lifetimes(&self, audience: &str) -> (Duration, Duration) {
        match audience {
            "admin" => (self.admin_refresh_idle, self.admin_refresh_absolute),
            _ => (self.refresh_idle, self.refresh_absolute),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn base() -> HashMap<String, String> {
        HashMap::from([
            (
                "CORE_DATABASE_URL".to_string(),
                "postgres://u@h/db".to_string(),
            ),
            ("CORE_JWT_SEED_BASE64".to_string(), base64_key(&[7_u8; 32])),
            ("CORE_MFA_KEY_BASE64".to_string(), base64_key(&[9_u8; 32])),
        ])
    }

    fn base64_key(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn lookup(map: HashMap<String, String>) -> impl Fn(&str) -> Option<String> {
        move |name: &str| map.get(name).cloned()
    }

    #[test]
    fn defaults_match_the_documented_session_lifetimes() {
        let config = Config::from_lookup(lookup(base())).expect("valid");
        assert_eq!(config.access_ttl, Duration::from_secs(600));
        // Participant: thirty minutes idle, eight hours absolute.
        assert_eq!(config.refresh_idle, Duration::from_secs(1800));
        assert_eq!(config.refresh_absolute, Duration::from_secs(8 * 60 * 60));
        // Administrator: two hours idle, seven days absolute (ADR-0022).
        assert_eq!(config.admin_refresh_idle, Duration::from_secs(2 * 60 * 60));
        assert_eq!(
            config.admin_refresh_absolute,
            Duration::from_secs(7 * 24 * 60 * 60)
        );
        // The grace window a browser race gets before a replay counts as theft.
        assert_eq!(config.refresh_reuse_grace, Duration::from_secs(15));
        assert_eq!(config.lockout_threshold, 5);
        assert_eq!(config.lockout_duration, Duration::from_secs(900));
        assert_eq!(config.login_rate_limit, 5);
    }

    #[test]
    fn a_missing_database_configuration_is_refused() {
        let mut map = base();
        map.remove("CORE_DATABASE_URL");
        let error = Config::from_lookup(lookup(map)).expect_err("refused");
        assert!(error.to_string().contains("CORE_DB_HOST"), "{error}");
    }

    #[test]
    fn discrete_database_variables_build_the_url_with_the_password_encoded() {
        let mut map = base();
        map.remove("CORE_DATABASE_URL");
        map.insert("CORE_DB_HOST".into(), "myota-core-pgbouncer".into());
        map.insert("CORE_DB_PORT".into(), "6432".into());
        map.insert("CORE_DB_NAME".into(), "myota_core".into());
        map.insert("CORE_DB_USER".into(), "myota".into());
        map.insert("CORE_DB_PASSWORD".into(), "p@ss:w/rd".into());

        let config = Config::from_lookup(lookup(map)).expect("valid");
        assert_eq!(
            config.database_url,
            "postgres://myota:p%40ss%3Aw%2Frd@myota-core-pgbouncer:6432/myota_core?sslmode=disable"
        );
    }

    #[test]
    fn a_password_is_required_beside_the_other_parts() {
        let mut map = base();
        map.remove("CORE_DATABASE_URL");
        map.insert("CORE_DB_HOST".into(), "h".into());
        map.insert("CORE_DB_NAME".into(), "n".into());
        map.insert("CORE_DB_USER".into(), "u".into());
        let error = Config::from_lookup(lookup(map)).expect_err("refused");
        assert!(error.to_string().contains("CORE_DB_PASSWORD"), "{error}");
    }

    #[test]
    fn a_key_of_the_wrong_length_is_refused_rather_than_truncated() {
        let mut map = base();
        map.insert("CORE_MFA_KEY_BASE64".into(), base64_key(&[1_u8; 16]));
        let error = Config::from_lookup(lookup(map)).expect_err("refused");
        assert!(error.to_string().contains("32 bytes"), "{error}");
    }

    #[test]
    fn a_non_postgres_url_is_refused() {
        let mut map = base();
        map.insert("CORE_DATABASE_URL".into(), "mysql://u@h/db".into());
        let error = Config::from_lookup(lookup(map)).expect_err("refused");
        assert!(error.to_string().contains("postgres://"), "{error}");
    }

    #[test]
    fn session_lifetimes_are_chosen_by_audience() {
        // One function rather than a `match` at each call site: a caller that forgot which
        // login it was creating would otherwise hand an administrator a participant timeout.
        let config = Config::from_lookup(lookup(base())).expect("valid");
        assert_eq!(
            config.session_lifetimes("admin"),
            (
                Duration::from_secs(2 * 60 * 60),
                Duration::from_secs(7 * 24 * 60 * 60)
            )
        );
        assert_eq!(
            config.session_lifetimes("participant"),
            (
                Duration::from_secs(30 * 60),
                Duration::from_secs(8 * 60 * 60)
            )
        );
        // An unknown audience gets the shorter pair: a typo must not grant the long window.
        assert_eq!(
            config.session_lifetimes("somebody-elses-name"),
            (
                Duration::from_secs(30 * 60),
                Duration::from_secs(8 * 60 * 60)
            )
        );
    }

    #[test]
    fn overrides_are_read() {
        let mut map = base();
        map.insert("CORE_ACCESS_TTL_SECONDS".into(), "120".into());
        map.insert("CORE_TRUST_FORWARDED_FOR".into(), "false".into());
        let config = Config::from_lookup(lookup(map)).expect("valid");
        assert_eq!(config.access_ttl, Duration::from_secs(120));
        assert!(!config.trust_forwarded_for);
    }

    #[test]
    fn a_zero_lifetime_is_refused() {
        let mut map = base();
        map.insert("CORE_ACCESS_TTL_SECONDS".into(), "0".into());
        let error = Config::from_lookup(lookup(map)).expect_err("refused");
        assert!(error.to_string().contains("positive"), "{error}");
    }

    #[test]
    fn service_clients_parse_and_are_redacted_in_debug() {
        let mut map = base();
        map.insert(
            "CORE_SERVICE_CLIENTS".into(),
            r#"{"geodata":"a-secret-at-least-thirty-two-chars-long"}"#.into(),
        );
        let config = Config::from_lookup(lookup(map)).expect("valid");
        assert_eq!(
            config.service_clients.get("geodata").map(String::as_str),
            Some("a-secret-at-least-thirty-two-chars-long")
        );
        let rendered = format!("{config:?}");
        assert!(rendered.contains("geodata"), "{rendered}");
        assert!(!rendered.contains("a-secret-at-least"), "{rendered}");
    }

    #[test]
    fn a_short_service_secret_is_refused() {
        let mut map = base();
        map.insert(
            "CORE_SERVICE_CLIENTS".into(),
            r#"{"geodata":"short"}"#.into(),
        );
        let error = Config::from_lookup(lookup(map)).expect_err("refused");
        assert!(error.to_string().contains("32 characters"), "{error}");
    }

    #[test]
    fn malformed_service_clients_are_refused_rather_than_ignored() {
        let mut map = base();
        map.insert("CORE_SERVICE_CLIENTS".into(), "geodata=secret".into());
        let error = Config::from_lookup(lookup(map)).expect_err("refused");
        assert!(error.to_string().contains("JSON object"), "{error}");
    }

    #[test]
    fn no_service_clients_configured_is_a_valid_empty_set() {
        let config = Config::from_lookup(lookup(base())).expect("valid");
        assert!(config.service_clients.is_empty());
    }

    #[test]
    fn the_debug_output_never_contains_the_database_url_or_keys() {
        let config = Config::from_lookup(lookup(base())).expect("valid");
        let rendered = format!("{config:?}");
        assert!(!rendered.contains("postgres://"), "{rendered}");
        assert!(!rendered.contains(&base64_key(&[9_u8; 32])), "{rendered}");
    }
}
