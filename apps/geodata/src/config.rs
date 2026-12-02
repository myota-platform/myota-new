//! Configuration, read once at startup from the environment.
//!
//! Everything here is either a ConfigMap key or a Secret key, and the split is the one
//! `docs/architecture/secrets-and-config.md` states: endpoints, buckets and the service's
//! own name are reviewed in a diff; the database password, the service secret and the S3
//! keys arrive from Secrets and never appear in a bundle.
//!
//! ## Why the S3 client is optional
//!
//! A deployment without object storage cannot accept an upload, and it says so per request
//! (503 with a sentence naming the missing keys) rather than refusing to start. The rest of
//! the service — the catalogue, the review screen, the runs already staged — keeps working,
//! and a misconfigured bucket does not take the whole service down with it.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

/// What a handler needs to know about this process.
#[derive(Clone)]
pub struct Config {
    /// Where to listen when serving.
    pub listen_addr: String,
    /// The database, with the password in it. Composed from parts, never logged.
    pub database_url: String,
    /// `core`'s in-cluster base URL, for `/internal/auth/jwks` and `/internal/authorize`.
    pub core_url: String,
    /// This service's name as `core` knows it, for the client-credentials exchange.
    pub service_name: String,
    /// Its secret. Absent means no internal call may be made, and every authenticated
    /// route refuses — fail closed, never "trust the caller".
    pub service_secret: Option<String>,
    /// The issuer `core` signs with. A token signed by a key of ours but issued by
    /// something else is not a Myota session.
    pub issuer: String,
    /// How long a fetched JWKS is trusted before it is fetched again.
    pub jwks_ttl: Duration,
    /// The S3 configuration, when it is complete.
    pub storage: Option<StorageConfig>,
    /// Why storage is configured and unusable, when it is — logged at startup so an
    /// operator sees the missing Secret rather than a 503 they have to interpret.
    pub storage_problem: Option<String>,
    /// Which remote services this deployment may fetch (`wfs_geojson`, `arcgis`). Empty means
    /// none, which is the default: a deployment that has not decided cannot fetch.
    pub fetch: crate::adapters::remote::FetchPolicy,
    /// `info`, `debug`, …
    pub log_level: String,
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The database URL carries the password and `service_secret` is a credential, so
        // neither is printed. This is the `Debug` a log line or a panic message uses.
        formatter
            .debug_struct("Config")
            .field("listen_addr", &self.listen_addr)
            .field("database_url", &"<redacted>")
            .field("core_url", &self.core_url)
            .field("service_name", &self.service_name)
            .field(
                "service_secret",
                &self.service_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("issuer", &self.issuer)
            .field("jwks_ttl", &self.jwks_ttl)
            .field("storage", &self.storage)
            .field("storage_problem", &self.storage_problem)
            .field("log_level", &self.log_level)
            .finish()
    }
}

/// Everything the S3 client needs, from ConfigMap keys and one Secret.
#[derive(Clone)]
pub struct StorageConfig {
    /// Server-side reads and writes. Never used to mint a URL.
    pub endpoint: String,
    /// Presigned URLs only: the browser must be able to reach it, and the signature
    /// covers the host.
    pub signing_endpoint: String,
    /// `us-east-1`. Silo ignores it; SigV4 requires one, and a mismatch is a
    /// `SignatureDoesNotMatch`.
    pub region: String,
    /// The import bucket: where a source's bytes are streamed from.
    pub imports_bucket: String,
    /// The content bucket, where an entity's attachment bytes go (A18).
    ///
    /// A second bucket, not the imports one: imports expire after thirty days and an
    /// attachment lives as long as its entity. The service writes two buckets now — the
    /// sentence here used to say one, and the change is worth knowing about.
    pub content_bucket: Option<String>,
    /// Access key id. A credential, so it arrives from the Secret.
    pub access_key: String,
    /// Secret access key. A credential.
    pub secret_key: String,
    /// How long a presigned part URL stays valid. Fifteen minutes: long enough for one
    /// part on a poor connection, short enough that a leaked URL is not a standing grant.
    pub presign_ttl: Duration,
}

impl fmt::Debug for StorageConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Neither the secret key nor the access key is printed. A log line that carries a
        // credential is a credential in a log aggregator.
        formatter
            .debug_struct("StorageConfig")
            .field("endpoint", &self.endpoint)
            .field("signing_endpoint", &self.signing_endpoint)
            .field("region", &self.region)
            .field("imports_bucket", &self.imports_bucket)
            .field("content_bucket", &self.content_bucket)
            .field("access_key", &"<redacted>")
            .field("secret_key", &"<redacted>")
            .finish()
    }
}

/// Why configuration could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A required key is missing or empty.
    #[error("configuration: `{0}` is required")]
    Missing(&'static str),
    /// A numeric or boolean value did not parse.
    #[error("configuration: `{name}` is not valid: {reason}")]
    Invalid {
        /// The key.
        name: &'static str,
        /// What was wrong.
        reason: String,
    },
}

impl Config {
    /// Reads configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads configuration from a lookup, so tests can supply one without touching the
    /// environment (which is process-global and makes tests order-dependent).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |name: &'static str| lookup(name).filter(|value| !value.trim().is_empty());

        let database_url = database_url(&get)?;
        let core_url = get("GEODATA_CORE_URL")
            .ok_or(ConfigError::Missing("GEODATA_CORE_URL"))?
            .trim_end_matches('/')
            .to_string();

        let service_name = get("GEODATA_SERVICE_NAME").unwrap_or_else(|| "geodata".to_string());
        // Either a secret of its own, or the same `clients.json` object `core` holds — the
        // exchange it authenticates is with `core`, so one file describes both sides.
        let service_secret = match get("GEODATA_SERVICE_SECRET") {
            Some(secret) => Some(secret),
            None => service_secret_from_clients(
                get("GEODATA_SERVICE_CLIENTS").as_deref(),
                &service_name,
            ),
        };

        let (storage, storage_problem) = StorageConfig::from_lookup(&lookup)?;

        Ok(Self {
            listen_addr: get("GEODATA_LISTEN_ADDR").unwrap_or_else(|| "0.0.0.0:8080".to_string()),
            database_url,
            core_url,
            service_name,
            service_secret,
            issuer: get("GEODATA_TOKEN_ISSUER").unwrap_or_else(|| "myota-core".to_string()),
            jwks_ttl: Duration::from_secs(parse_u64(&lookup, "GEODATA_JWKS_TTL_SECONDS", 300)?),
            fetch: crate::adapters::remote::FetchPolicy::from_lookup(&lookup),
            storage,
            storage_problem,
            log_level: get("GEODATA_LOG_LEVEL").unwrap_or_else(|| "info".to_string()),
        })
    }

    /// Whether an upload can be accepted.
    pub fn storage(&self) -> Result<&StorageConfig, ConfigError> {
        self.storage
            .as_ref()
            .ok_or(ConfigError::Missing("GEODATA_S3_ENDPOINT"))
    }
}

impl StorageConfig {
    /// The part of this that the shared client needs: where storage is and who we are.
    ///
    /// The bucket stays behind — the client is built with it, so a bucket name cannot arrive
    /// with a request.
    #[must_use]
    pub fn settings(&self) -> myota_storage::Settings {
        myota_storage::Settings {
            endpoint: self.endpoint.clone(),
            signing_endpoint: self.signing_endpoint.clone(),
            region: self.region.clone(),
            access_key: self.access_key.clone(),
            secret_key: self.secret_key.clone(),
            presign_ttl: self.presign_ttl,
        }
    }

    /// Reads the storage configuration.
    ///
    /// Returns `(None, None)` when nothing is configured, `(Some(..), None)` when it is
    /// complete, and `(None, Some(reason))` when the endpoint is set and the credential is
    /// not. The third case is a deployment that has not applied `s3-credentials` yet: it
    /// starts, serves the catalogue and the review screens, and refuses an upload with a
    /// sentence naming what is missing. Crashing would take the whole catalogue down for a
    /// credential the catalogue does not use.
    fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<(Option<Self>, Option<String>), ConfigError> {
        let get = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());

        // All or nothing: a half-configured client is a client that signs for one host and
        // reads from another, which fails as `SignatureDoesNotMatch` somewhere far from the
        // configuration that caused it.
        let Some(endpoint) = get("GEODATA_S3_ENDPOINT") else {
            return Ok((None, None));
        };
        let required = |name: &'static str| get(name).ok_or(ConfigError::Missing(name));

        if get("GEODATA_S3_ACCESS_KEY").is_none() || get("GEODATA_S3_SECRET_KEY").is_none() {
            return Ok((
                None,
                Some(
                    "object storage is configured without a credential: the `s3-credentials` \
                     Secret is missing its `access-key` or `secret-key`. Uploads are refused \
                     until it is applied."
                        .to_string(),
                ),
            ));
        }

        Ok((
            Some(Self {
                endpoint: endpoint.trim_end_matches('/').to_string(),
                signing_endpoint: required("GEODATA_S3_SIGNING_ENDPOINT")?
                    .trim_end_matches('/')
                    .to_string(),
                region: get("GEODATA_S3_REGION").unwrap_or_else(|| "us-east-1".to_string()),
                imports_bucket: required("GEODATA_S3_BUCKET_IMPORTS")?,
                // Read through the same lookup as everything else: a `std::env::var` here
                // would work in the deployment and be silently absent in every test that
                // builds a config from a map.
                content_bucket: get("GEODATA_S3_BUCKET_CONTENT"),
                access_key: required("GEODATA_S3_ACCESS_KEY")?,
                secret_key: required("GEODATA_S3_SECRET_KEY")?,
                presign_ttl: Duration::from_secs(parse_u64(
                    lookup,
                    "GEODATA_S3_PRESIGN_TTL_SECONDS",
                    900,
                )?),
            }),
            None,
        ))
    }
}

/// The database URL, from one value or from the parts the chart supplies.
///
/// Discrete variables rather than a DSN in the deployment, so the password is a Secret
/// reference and everything else is readable configuration — the same split `core` uses.
fn database_url(get: &impl Fn(&'static str) -> Option<String>) -> Result<String, ConfigError> {
    if let Some(url) = get("GEODATA_DATABASE_URL") {
        return Ok(url);
    }
    let part = |name: &'static str| get(name).ok_or(ConfigError::Missing(name));
    let host = part("GEODATA_DB_HOST")?;
    let port = part("GEODATA_DB_PORT")?;
    let name = part("GEODATA_DB_NAME")?;
    let user = part("GEODATA_DB_USER")?;
    let password = part("GEODATA_DB_PASSWORD")?;
    Ok(format!(
        "postgres://{}:{}@{}:{}/{}",
        urlencode(&user),
        urlencode(&password),
        host,
        port,
        name
    ))
}

/// Percent-encodes what a URL's userinfo may not contain verbatim.
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Picks this service's secret out of the `clients.json` object.
fn service_secret_from_clients(raw: Option<&str>, service: &str) -> Option<String> {
    let raw = raw?;
    let parsed: HashMap<String, String> = serde_json::from_str(raw).ok()?;
    parsed.get(service).cloned()
}

fn parse_u64(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: u64,
) -> Result<u64, ConfigError> {
    match lookup(name).filter(|value| !value.trim().is_empty()) {
        None => Ok(default),
        Some(raw) => raw
            .trim()
            .parse::<u64>()
            .map_err(|error| ConfigError::Invalid {
                name,
                reason: error.to_string(),
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_lookup(name: &str) -> Option<String> {
        match name {
            "GEODATA_DATABASE_URL" => Some("postgres://u:p@localhost/geo".to_string()),
            "GEODATA_CORE_URL" => Some("http://core:8080/".to_string()),
            _ => None,
        }
    }

    #[test]
    fn the_minimum_configuration_is_the_database_and_core() {
        let config = Config::from_lookup(base_lookup).expect("valid");
        assert_eq!(
            config.core_url, "http://core:8080",
            "the trailing slash is trimmed"
        );
        assert!(
            config.storage.is_none(),
            "no storage configured is a valid state"
        );
        assert_eq!(config.issuer, "myota-core");
        assert_eq!(config.listen_addr, "0.0.0.0:8080");
    }

    #[test]
    fn a_missing_database_is_refused_by_name() {
        // The chart supplies the parts, so the first one missing is what the operator is
        // told to set — a message naming an umbrella key nobody sets would be useless.
        let error = Config::from_lookup(|name| match name {
            "GEODATA_CORE_URL" => Some("http://core:8080".to_string()),
            _ => None,
        })
        .expect_err("refused");
        assert!(error.to_string().contains("GEODATA_DB_HOST"), "{error}");
    }

    #[test]
    fn the_database_url_is_assembled_from_the_parts_with_the_password_encoded() {
        let config = Config::from_lookup(|name| match name {
            "GEODATA_CORE_URL" => Some("http://core:8080".to_string()),
            "GEODATA_DB_HOST" => Some("myota-geo-pgbouncer".to_string()),
            "GEODATA_DB_PORT" => Some("6432".to_string()),
            "GEODATA_DB_NAME" => Some("myota_geo".to_string()),
            "GEODATA_DB_USER" => Some("myota".to_string()),
            "GEODATA_DB_PASSWORD" => Some("p@ss/word".to_string()),
            _ => None,
        })
        .expect("valid");
        assert_eq!(
            config.database_url,
            "postgres://myota:p%40ss%2Fword@myota-geo-pgbouncer:6432/myota_geo"
        );
    }

    #[test]
    fn the_service_secret_can_come_from_the_clients_object_core_holds() {
        let config = Config::from_lookup(|name| match name {
            "GEODATA_CORE_URL" => Some("http://core:8080".to_string()),
            "GEODATA_DATABASE_URL" => Some("postgres://x".to_string()),
            "GEODATA_SERVICE_CLIENTS" => {
                Some(r#"{"geodata":"for-geodata","activity":"for-activity"}"#.to_string())
            }
            _ => None,
        })
        .expect("valid");
        assert_eq!(config.service_secret.as_deref(), Some("for-geodata"));
    }

    #[test]
    fn an_explicit_secret_wins_over_the_clients_object() {
        let config = Config::from_lookup(|name| match name {
            "GEODATA_CORE_URL" => Some("http://core:8080".to_string()),
            "GEODATA_DATABASE_URL" => Some("postgres://x".to_string()),
            "GEODATA_SERVICE_SECRET" => Some("its-own".to_string()),
            "GEODATA_SERVICE_CLIENTS" => Some(r#"{"geodata":"from-the-file"}"#.to_string()),
            _ => None,
        })
        .expect("valid");
        assert_eq!(config.service_secret.as_deref(), Some("its-own"));
    }

    #[test]
    fn a_bucket_without_a_credential_starts_and_says_why_uploads_are_refused() {
        // A deployment that has not applied `s3-credentials` yet must still serve the
        // catalogue: the credential is for uploads, and crashing would take the whole
        // service down for something it does not use on a read.
        let config = Config::from_lookup(|name| match name {
            "GEODATA_S3_ENDPOINT" => Some("http://silo.silo:9000".to_string()),
            "GEODATA_S3_SIGNING_ENDPOINT" => Some("https://silo-api.example".to_string()),
            "GEODATA_S3_BUCKET_IMPORTS" => Some("myota-test-imports".to_string()),
            other => base_lookup(other),
        })
        .expect("valid");
        assert!(config.storage.is_none());
        assert!(
            config
                .storage_problem
                .as_deref()
                .unwrap_or_default()
                .contains("s3-credentials"),
            "{:?}",
            config.storage_problem
        );
    }

    #[test]
    fn a_bucket_without_a_signing_endpoint_is_still_refused() {
        // The endpoint and the bucket are configuration, not credentials: a typo there is
        // an error an operator fixes, not a state the service can serve through.
        let error = Config::from_lookup(|name| match name {
            "GEODATA_S3_ENDPOINT" => Some("http://silo:9000".to_string()),
            "GEODATA_S3_ACCESS_KEY" => Some("key".to_string()),
            "GEODATA_S3_SECRET_KEY" => Some("secret".to_string()),
            "GEODATA_S3_BUCKET_IMPORTS" => Some("myota-test-imports".to_string()),
            other => base_lookup(other),
        })
        .expect_err("refused");
        assert!(
            error.to_string().contains("GEODATA_S3_SIGNING_ENDPOINT"),
            "{error}"
        );
    }

    #[test]
    fn a_complete_storage_configuration_is_accepted() {
        let config = Config::from_lookup(|name| match name {
            "GEODATA_S3_ENDPOINT" => Some("http://silo.silo.svc.cluster.local:9000".to_string()),
            "GEODATA_S3_SIGNING_ENDPOINT" => Some("https://silo-api.spainip.es".to_string()),
            "GEODATA_S3_BUCKET_IMPORTS" => Some("myota-test-imports".to_string()),
            "GEODATA_S3_ACCESS_KEY" => Some("key".to_string()),
            "GEODATA_S3_SECRET_KEY" => Some("a-secret-value-nobody-should-log".to_string()),
            other => base_lookup(other),
        })
        .expect("valid");
        let storage = config.storage().expect("storage");
        assert_eq!(storage.imports_bucket, "myota-test-imports");
        assert_eq!(storage.presign_ttl, Duration::from_secs(900));
        // The Debug rendering must not carry the credential.
        let rendered = format!("{storage:?}");
        assert!(
            !rendered.contains("a-secret-value-nobody-should-log"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("key\""),
            "the access key id is redacted too: {rendered}"
        );
    }

    #[test]
    fn a_non_numeric_ttl_names_the_key() {
        let error = Config::from_lookup(|name| match name {
            "GEODATA_JWKS_TTL_SECONDS" => Some("often".to_string()),
            other => base_lookup(other),
        })
        .expect_err("refused");
        assert!(
            error.to_string().contains("GEODATA_JWKS_TTL_SECONDS"),
            "{error}"
        );
    }
}
