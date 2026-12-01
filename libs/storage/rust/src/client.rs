//! The client: multipart upload sessions, presigned part URLs, and reads.
//!
//! One `Client` is one bucket and one credential pair. A service that stores files in two
//! buckets builds two clients; nothing here takes a bucket per call, because a bucket name
//! that arrives from a request is a bucket name an attacker chooses.
//!
//! See the crate documentation for why the signer is hand-written and why reads use a
//! different host from presigned URLs.

use std::io::Read as _;
use std::time::Duration;

use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::sigv4::{self, Credentials};

/// How many bytes to read at a time when hashing an object. 64 KiB is one block on most
/// storage; larger buffers buy nothing and hold memory the worker could use for a batch.
const HASH_CHUNK_BYTES: usize = 64 * 1024;

/// Why an S3 call failed.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// The request could not be built or sent.
    #[error("storage: the request failed: {0}")]
    Transport(String),
    /// The server answered a non-2xx. The body is included because S3 puts the reason in
    /// an XML `<Code>` element and nothing else.
    #[error("storage: {operation} answered {status}: {body}")]
    Refused {
        /// Which call.
        operation: &'static str,
        /// The status code.
        status: u16,
        /// The first part of the body, which carries S3's own reason.
        body: String,
    },
    /// A multipart upload was created but the response carried no `UploadId`, which means
    /// the endpoint is not speaking multipart at all.
    #[error("storage: the endpoint returned no UploadId for the multipart upload")]
    NoUploadId,
    /// The object could not be read for checksum verification.
    #[error("storage: reading the object failed: {0}")]
    Read(String),
}

/// Where storage is and who we are, without saying which bucket.
///
/// Split from [`Client`] because a service usually has one of these and more than one
/// bucket: `core` will presign evidence and read certificates with the same credential.
#[derive(Clone)]
pub struct Settings {
    /// Server-side reads and writes. Never used to mint a URL.
    pub endpoint: String,
    /// Presigned URLs only: the browser must be able to reach it, and the signature covers
    /// the host.
    pub signing_endpoint: String,
    /// `us-east-1`. Silo ignores it; SigV4 requires one, and a mismatch is a
    /// `SignatureDoesNotMatch`.
    pub region: String,
    /// Access key id. A credential, so it arrives from the Secret.
    pub access_key: String,
    /// Secret access key. A credential.
    pub secret_key: String,
    /// How long a presigned URL stays valid. Fifteen minutes by default at the call site:
    /// long enough for one part on a poor connection, short enough that a leaked URL is not
    /// a standing grant.
    pub presign_ttl: Duration,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Neither key is printed. A log line that carries a credential is a credential in a
        // log aggregator.
        formatter
            .debug_struct("Settings")
            .field("endpoint", &self.endpoint)
            .field("signing_endpoint", &self.signing_endpoint)
            .field("region", &self.region)
            .field("access_key", &"<redacted>")
            .field("secret_key", &"<redacted>")
            .field("presign_ttl", &self.presign_ttl)
            .finish()
    }
}

/// A client for one bucket, with one credential pair.
#[derive(Clone)]
pub struct Client {
    settings: Settings,
    bucket: String,
    credentials: Credentials,
    http: reqwest::Client,
}

/// One part as S3 reported it, and as completion has to echo it back.
#[derive(Debug, Clone)]
pub struct CompletedPart {
    /// 1-based.
    pub part_number: i32,
    /// The ETag exactly as the upload returned it, quotes included.
    pub etag: String,
}

/// What a `HEAD` says about an object that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
    /// The size the server recorded, which is the one that counts: a client's declared size
    /// is a promise, and this is the answer.
    pub bytes: u64,
    /// The media type storage recorded. Empty when the upload sent none, which is itself a
    /// reason to refuse.
    pub content_type: String,
    /// The ETag, quotes included, or empty when the endpoint did not send one.
    pub etag: String,
}

impl Client {
    /// Builds a client for one bucket from configuration.
    ///
    /// # Panics
    ///
    /// Never for a valid configuration; `reqwest` only fails a builder when TLS cannot be
    /// initialised, which is a broken image rather than a bad value.
    #[must_use]
    pub fn new(settings: Settings, bucket: impl Into<String>) -> Self {
        let credentials = Credentials {
            access_key: settings.access_key.clone(),
            secret_key: settings.secret_key.clone(),
            region: settings.region.clone(),
        };
        let http = reqwest::Client::builder()
            // One upload's worth of patience, not a request that hangs forever. A part is
            // 8 MiB and completion reads at most the object.
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            settings,
            bucket: bucket.into(),
            credentials,
            http,
        }
    }

    /// The bucket this client writes to.
    #[must_use]
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// How long a presigned URL stays valid, for the response's `expiresAt`.
    #[must_use]
    pub fn presign_ttl(&self) -> Duration {
        self.settings.presign_ttl
    }

    /// Opens a multipart upload and returns its id.
    pub async fn create_multipart(&self, key: &str) -> Result<String, StorageError> {
        let path = format!("/{}/{}", self.bucket, key);
        let query = vec![("uploads".to_string(), String::new())];
        let response = self
            .send(
                "POST",
                &self.settings.endpoint,
                &path,
                &query,
                Vec::new(),
                Vec::new(),
            )
            .await?;
        let body = response
            .text()
            .await
            .map_err(|error| StorageError::Transport(error.to_string()))?;
        extract_element(&body, "UploadId").ok_or(StorageError::NoUploadId)
    }

    /// Mints a presigned URL for one part.
    ///
    /// Signed against the **public** host. The URL is a capability: it names one key, one
    /// part and one expiry, and editing any of them invalidates the signature.
    #[must_use]
    pub fn presign_part(&self, key: &str, upload_id: &str, part_number: i32) -> String {
        let path = format!("/{}/{}", self.bucket, key);
        let host = host_of(&self.settings.signing_endpoint);
        let query = vec![
            ("partNumber".to_string(), part_number.to_string()),
            ("uploadId".to_string(), upload_id.to_string()),
        ];
        let signed = sigv4::presign(
            &self.credentials,
            "PUT",
            &host,
            &path,
            query,
            self.settings.presign_ttl,
            Utc::now(),
        );
        format!("{}{path}?{}", self.settings.signing_endpoint, signed.query)
    }

    /// Mints a presigned URL for a single-shot `PUT`, signed against the **public** host.
    ///
    /// One object, one method, one expiry. The signature covers the host and the path, so
    /// editing either invalidates it; it does not cover the content type, which is why a
    /// caller that cares checks the object with [`Client::head`] before trusting it.
    #[must_use]
    pub fn presign_put(&self, key: &str) -> String {
        let path = format!("/{}/{}", self.bucket, key);
        let host = host_of(&self.settings.signing_endpoint);
        let signed = sigv4::presign(
            &self.credentials,
            "PUT",
            &host,
            &path,
            Vec::new(),
            self.settings.presign_ttl,
            Utc::now(),
        );
        format!("{}{path}?{}", self.settings.signing_endpoint, signed.query)
    }

    /// Writes an object from this process, signed with the in-cluster endpoint.
    ///
    /// For the one case where the bytes are ours rather than a client's: a fetched remote source
    /// is stored as the snapshot, so a run has something to checksum and replay. A browser upload
    /// never comes through here — that is [`Client::presign_put`], and the difference matters,
    /// because this one puts the bytes in this service's memory.
    pub async fn put_object(
        &self,
        key: &str,
        body: Vec<u8>,
        content_type: &str,
    ) -> Result<(), StorageError> {
        let path = format!("/{}/{}", self.bucket, key);
        let headers = vec![("content-type".to_string(), content_type.to_string())];
        self.send("PUT", &self.settings.endpoint, &path, &[], body, headers)
            .await?;
        Ok(())
    }

    /// Mints a presigned `GET` for one key, valid for `ttl`.
    ///
    /// The TTL is the caller's rather than the client's, because the two capabilities are
    /// not the same: an upload URL is handed to the person who is uploading, and a read URL
    /// for a licence scan is a short-lived permission to see personal data.
    #[must_use]
    pub fn presign_get_for(&self, key: &str, ttl: Duration) -> String {
        let path = format!("/{}/{}", self.bucket, key);
        let host = host_of(&self.settings.signing_endpoint);
        let signed = sigv4::presign(
            &self.credentials,
            "GET",
            &host,
            &path,
            Vec::new(),
            ttl,
            Utc::now(),
        );
        format!("{}{path}?{}", self.settings.signing_endpoint, signed.query)
    }

    /// Reads an object's size and media type, or `None` when it does not exist.
    ///
    /// This is what makes "the bytes that arrived are the bytes that were declared" a check
    /// rather than a claim: the declared size and type are a client's promise, and this is
    /// the server's answer.
    pub async fn head(&self, key: &str) -> Result<Option<ObjectMeta>, StorageError> {
        let path = format!("/{}/{}", self.bucket, key);
        let response = match self
            .send(
                "HEAD",
                &self.settings.endpoint,
                &path,
                &[],
                Vec::new(),
                Vec::new(),
            )
            .await
        {
            Ok(response) => response,
            // A missing object is an answer, not a failure: the caller is checking whether
            // an upload happened, and "it did not" is the useful result.
            Err(StorageError::Refused { status: 404, .. }) => return Ok(None),
            Err(error) => return Err(error),
        };

        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        Ok(Some(ObjectMeta {
            bytes: header("content-length").parse().unwrap_or(0),
            content_type: header("content-type"),
            etag: header("etag"),
        }))
    }

    /// Deletes one object. A missing object is success: the caller wanted it gone.
    pub async fn delete_object(&self, key: &str) -> Result<(), StorageError> {
        let path = format!("/{}/{}", self.bucket, key);
        match self
            .send(
                "DELETE",
                &self.settings.endpoint,
                &path,
                &[],
                Vec::new(),
                Vec::new(),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(StorageError::Refused { status: 404, .. }) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Completes a multipart upload with the parts the client reported.
    pub async fn complete_multipart(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
    ) -> Result<(), StorageError> {
        let path = format!("/{}/{}", self.bucket, key);
        let query = vec![("uploadId".to_string(), upload_id.to_string())];

        let mut xml = String::from("<CompleteMultipartUpload>");
        for part in parts {
            xml.push_str(&format!(
                "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
                part.part_number,
                escape_xml(&part.etag)
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");

        self.send(
            "POST",
            &self.settings.endpoint,
            &path,
            &query,
            xml.into_bytes(),
            Vec::new(),
        )
        .await?;
        Ok(())
    }

    /// Aborts a multipart upload. Best effort: an abort on a session with no parts is a
    /// no-op on the server, and a failure here leaves an incomplete upload that the bucket's
    /// lifecycle rule expires.
    pub async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<(), StorageError> {
        let path = format!("/{}/{}", self.bucket, key);
        let query = vec![("uploadId".to_string(), upload_id.to_string())];
        self.send(
            "DELETE",
            &self.settings.endpoint,
            &path,
            &query,
            Vec::new(),
            Vec::new(),
        )
        .await?;
        Ok(())
    }

    /// Streams an object through SHA-256 and reports the digest and its size, reading it in
    /// bounded chunks.
    ///
    /// The size comes from the same pass as the digest, which is what makes "the bytes that
    /// arrived are the bytes the client meant to send" one claim rather than two: a
    /// separate `HEAD` can disagree with the read if an object was replaced in between.
    ///
    /// Runs on a blocking thread: the caller wraps it in `spawn_blocking`, because a 1 GiB
    /// read on an async executor's worker is a starvation bug.
    pub fn read_and_hash_blocking(&self, key: &str) -> Result<(String, u64), StorageError> {
        let mut response = self.get_blocking(key)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0_u8; HASH_CHUNK_BYTES];
        let mut total: u64 = 0;
        loop {
            let read = response
                .read(&mut buffer)
                .map_err(|error| StorageError::Read(error.to_string()))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            total += read as u64;
        }
        Ok((hex::encode(hasher.finalize()), total))
    }

    /// Opens an object for streaming reads, from the in-cluster endpoint.
    pub fn get_blocking(&self, key: &str) -> Result<reqwest::blocking::Response, StorageError> {
        let path = format!("/{}/{}", self.bucket, key);
        let url = format!("{}{path}", self.settings.endpoint);
        let host = host_of(&self.settings.endpoint);
        let signed = sigv4::sign_headers(
            &self.credentials,
            &sigv4::Request {
                method: "GET",
                host: &host,
                path: &path,
                query: &[],
                headers: &[],
                payload_hash: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            },
            Utc::now(),
        );

        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|error| StorageError::Transport(error.to_string()))?;
        let mut request = client.get(&url);
        for (name, value) in &signed {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request
            .send()
            .map_err(|error| StorageError::Transport(error.to_string()))?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().unwrap_or_default();
            return Err(StorageError::Refused {
                operation: "get",
                status,
                body: trim_body(&body),
            });
        }
        Ok(response)
    }

    /// Sends one signed request on the async client.
    async fn send(
        &self,
        method: &str,
        base: &str,
        path: &str,
        query: &[(String, String)],
        body: Vec<u8>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<reqwest::Response, StorageError> {
        let hash = sigv4::payload_hash(&body);
        let host = host_of(base);
        let signed = sigv4::sign_headers(
            &self.credentials,
            &sigv4::Request {
                method,
                host: &host,
                path,
                query,
                headers: &extra_headers,
                payload_hash: &hash,
            },
            Utc::now(),
        );

        let mut url = format!("{base}{path}");
        if !query.is_empty() {
            let encoded = query
                .iter()
                .map(|(name, value)| {
                    format!(
                        "{}={}",
                        sigv4::encode_segment(name),
                        sigv4::encode_segment(value)
                    )
                })
                .collect::<Vec<_>>()
                .join("&");
            url.push('?');
            url.push_str(&encoded);
        }

        let request = self
            .http
            .request(method.parse().unwrap_or(reqwest::Method::GET), &url)
            .body(body);
        let request = signed.iter().fold(request, |request, (name, value)| {
            request.header(name.as_str(), value.as_str())
        });

        let response = request
            .send()
            .await
            .map_err(|error| StorageError::Transport(error.to_string()))?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let text = response.text().await.unwrap_or_default();
            return Err(StorageError::Refused {
                operation: match method {
                    "POST" => "post",
                    "PUT" => "put",
                    "DELETE" => "delete",
                    _ => "get",
                },
                status,
                body: trim_body(&text),
            });
        }
        Ok(response)
    }
}

/// The host, with the port when there is one: a signature covers `host[:port]`, and a
/// non-default port omitted from it is a `SignatureDoesNotMatch`.
fn host_of(endpoint: &str) -> String {
    endpoint
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(endpoint)
        .split('/')
        .next()
        .unwrap_or(endpoint)
        .to_string()
}

/// Extracts the text of the first `<name>…</name>` element. Enough for the one XML field
/// this service reads; a general XML parser would be a dependency for a string.
fn extract_element(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].to_string())
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The first couple of hundred characters of an error body. S3 puts the reason in an XML
/// `<Code>`, and a full 10 kB body in a log line is noise.
fn trim_body(body: &str) -> String {
    body.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            endpoint: "http://silo.silo.svc.cluster.local:9000".to_string(),
            signing_endpoint: "https://silo-api.spainip.es".to_string(),
            region: "us-east-1".to_string(),
            access_key: "key".to_string(),
            secret_key: "secret".to_string(),
            presign_ttl: Duration::from_secs(900),
        }
    }

    fn client() -> Client {
        Client::new(settings(), "myota-test-imports")
    }

    #[test]
    fn a_presigned_part_names_the_bucket_the_key_and_the_part() {
        let client = client();
        let url = client.presign_part("imports/abc/source", "upload-1", 7);
        assert!(
            url.starts_with("https://silo-api.spainip.es/myota-test-imports/imports/abc/source?")
        );
        assert!(url.contains("partNumber=7"));
        assert!(url.contains("uploadId=upload-1"));
        assert!(url.contains("X-Amz-Signature="));
    }

    /// The bucket is the client's, never a caller's: a bucket name that arrives with a
    /// request is one an attacker chose.
    #[test]
    fn the_client_names_its_bucket_and_offers_no_way_to_change_it() {
        let client = client();
        assert_eq!(client.bucket(), "myota-test-imports");
        assert_eq!(client.presign_ttl(), Duration::from_secs(900));
    }

    #[test]
    fn the_settings_debug_does_not_print_the_keys() {
        let rendered = format!("{:?}", settings());
        assert!(!rendered.contains("key\""), "{rendered}");
        assert!(!rendered.contains("secret\""), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }

    #[test]
    fn a_host_with_a_port_keeps_it() {
        assert_eq!(host_of("http://silo.silo:9000"), "silo.silo:9000");
        assert_eq!(
            host_of("https://silo-api.spainip.es/"),
            "silo-api.spainip.es"
        );
    }

    #[test]
    fn the_upload_id_is_read_out_of_the_response() {
        let xml = "<?xml version=\"1.0\"?><InitiateMultipartUploadResult><Bucket>b</Bucket><Key>k</Key><UploadId>abc-123</UploadId></InitiateMultipartUploadResult>";
        assert_eq!(extract_element(xml, "UploadId").as_deref(), Some("abc-123"));
        assert_eq!(extract_element(xml, "Missing"), None);
    }

    #[test]
    fn an_etag_with_quotes_is_escaped_in_the_completion_body() {
        assert_eq!(escape_xml("\"abc\""), "&quot;abc&quot;");
    }
}
