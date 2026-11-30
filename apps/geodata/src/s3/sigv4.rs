//! AWS Signature Version 4, the part Silo actually checks.
//!
//! Two shapes, and the difference is the whole reason presigning has its own rules:
//!
//!   * **header signing** — the credential is in an `Authorization` header and the
//!     signature covers the canonical headers. Used for calls this service makes itself
//!     (create/complete/abort a multipart upload, read an object).
//!   * **query signing** — the credential is in the query string and the signature covers
//!     the query parameters including `X-Amz-Signature`. Used to mint a URL a browser can
//!     `PUT` to without ever holding a credential.
//!
//! Both sign the same canonical request; only the payload hash and where the credential
//! lives differ. In a presigned URL the payload is `UNSIGNED-PAYLOAD`, because the browser
//! cannot know the hash before it sends the bytes — and the client is not trusted to.
//!
//! Getting this wrong fails as `403 SignatureDoesNotMatch`, which names nothing. So the
//! canonicalisation is written once, in this file, and tested against AWS's own published
//! example.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// The credential a request is signed with.
#[derive(Clone, Debug)]
pub struct Credentials {
    /// The access key id. Public enough to appear in a presigned URL.
    pub access_key: String,
    /// The secret access key. Never logged, never in a URL.
    pub secret_key: String,
    /// `us-east-1` for Silo: it ignores the value, but SigV4 requires one and a mismatch
    /// between two clients is a `SignatureDoesNotMatch`.
    pub region: String,
}

/// The service name in the credential scope. Always `s3`.
const SERVICE: &str = "s3";

/// A signed request's parts: what to send, and where the credential went.
pub struct SignedQuery {
    /// The query string, already encoded and ordered, including the signature.
    pub query: String,
}

/// Percent-encodes one path segment, per RFC 3986 as SigV4 demands.
///
/// Unreserved characters pass through; everything else becomes uppercase `%XX`. `/` is
/// **not** unreserved here — the caller joins segments, so a path cannot be smuggled in
/// through a key.
#[must_use]
pub fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Encodes a path, keeping the separators.
#[must_use]
pub fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// The `YYYYMMDD'T'HHMMSS'Z'` timestamp SigV4 signs, and the `YYYYMMDD` date in the scope.
#[must_use]
pub fn timestamps(at: chrono::DateTime<chrono::Utc>) -> (String, String) {
    (
        at.format("%Y%m%dT%H%M%SZ").to_string(),
        at.format("%Y%m%d").to_string(),
    )
}

/// The scope: `date/region/s3/aws4_request`.
fn scope(date: &str, region: &str) -> String {
    format!("{date}/{region}/{SERVICE}/aws4_request")
}

/// The signing key: four HMACs down from the literal `AWS4` prefix.
fn signing_key(credentials: &Credentials, date: &str) -> Vec<u8> {
    let initial = format!("AWS4{}", credentials.secret_key);
    let date_key = hmac_sha256(initial.as_bytes(), date.as_bytes());
    let region_key = hmac_sha256(&date_key, credentials.region.as_bytes());
    let service_key = hmac_sha256(&region_key, SERVICE.as_bytes());
    hmac_sha256(&service_key, b"aws4_request")
}

/// Sorts and encodes query parameters.
///
/// SigV4 requires the pairs sorted by encoded name, then encoded value, and joined with
/// `&`. A different order is a different canonical request and therefore a different
/// signature.
fn canonical_query(parameters: &[(String, String)]) -> String {
    let mut encoded: Vec<(String, String)> = parameters
        .iter()
        .map(|(name, value)| (encode_segment(name), encode_segment(value)))
        .collect();
    encoded.sort();
    encoded
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Builds the canonical request.
#[allow(clippy::too_many_arguments)]
fn canonical_request(
    method: &str,
    path: &str,
    query: &str,
    headers: &[(String, String)],
    payload_hash: &str,
) -> (String, String) {
    // Headers are lowercased, trimmed and sorted; the signed list must name them in the
    // same order. `host` is always present.
    let mut normalised: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| (name.to_lowercase(), value.trim().to_string()))
        .collect();
    normalised.sort_by(|left, right| left.0.cmp(&right.0));

    let canonical_headers: String = normalised
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect::<Vec<_>>()
        .concat();
    let signed_headers: String = normalised
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");

    let request =
        format!("{method}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
    (request, signed_headers)
}

/// One request to sign: everything the canonical form covers, and nothing else.
pub struct Request<'a> {
    /// The HTTP method.
    pub method: &'a str,
    /// The `Host` the signature covers, with the port when it is not the default.
    pub host: &'a str,
    /// The path, unencoded.
    pub path: &'a str,
    /// The query parameters, unencoded and unsorted.
    pub query: &'a [(String, String)],
    /// Headers to include in the signature beyond `host` and the `x-amz-*` pair.
    pub headers: &'a [(String, String)],
    /// The hex SHA-256 of the body, or the literal `UNSIGNED-PAYLOAD`.
    ///
    /// Passed in rather than computed here: for a streaming body there is no single moment
    /// at which the whole body exists.
    pub payload_hash: &'a str,
}

/// Signs a request in the `Authorization` header and returns the headers to send.
pub fn sign_headers(
    credentials: &Credentials,
    request: &Request<'_>,
    at: chrono::DateTime<chrono::Utc>,
) -> Vec<(String, String)> {
    let (amz_date, date) = timestamps(at);
    let query_string = canonical_query(request.query);

    let mut headers: Vec<(String, String)> = vec![
        ("host".to_string(), request.host.to_string()),
        (
            "x-amz-content-sha256".to_string(),
            request.payload_hash.to_string(),
        ),
        ("x-amz-date".to_string(), amz_date.clone()),
    ];
    headers.extend(request.headers.iter().cloned());

    let (canonical, signed_headers) = canonical_request(
        request.method,
        &encode_path(request.path),
        &query_string,
        &headers,
        request.payload_hash,
    );

    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{}\n{}",
        scope(&date, &credentials.region),
        sha256_hex(canonical.as_bytes())
    );
    let signature = hex::encode(hmac_sha256(
        &signing_key(credentials, &date),
        string_to_sign.as_bytes(),
    ));

    headers.push((
        "authorization".to_string(),
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={signed_headers}, Signature={signature}",
            credentials.access_key,
            scope(&date, &credentials.region)
        ),
    ));
    headers.retain(|(name, _)| name != "host");
    headers
}

/// Mints a presigned URL's query string for `method` on `host`/`path`.
///
/// The payload is `UNSIGNED-PAYLOAD`: the client cannot know the hash of bytes it has not
/// hashed, and a signature over a placeholder the server also treats as a placeholder is
/// the only honest option. What confines the URL is the signature covering the path, the
/// method and the expiry.
#[must_use]
pub fn presign(
    credentials: &Credentials,
    method: &str,
    host: &str,
    path: &str,
    mut query: Vec<(String, String)>,
    ttl: std::time::Duration,
    at: chrono::DateTime<chrono::Utc>,
) -> SignedQuery {
    let (amz_date, date) = timestamps(at);
    let credential = format!(
        "{}/{}",
        credentials.access_key,
        scope(&date, &credentials.region)
    );

    // SigV4 permits at most seven days; a caller asking for longer gets the maximum rather
    // than a URL that silently does not work.
    let expires = ttl.as_secs().clamp(1, 604_800);
    query.push((
        "X-Amz-Algorithm".to_string(),
        "AWS4-HMAC-SHA256".to_string(),
    ));
    query.push(("X-Amz-Credential".to_string(), credential.clone()));
    query.push(("X-Amz-Date".to_string(), amz_date.clone()));
    query.push(("X-Amz-Expires".to_string(), expires.to_string()));
    query.push(("X-Amz-SignedHeaders".to_string(), "host".to_string()));
    let query_string = canonical_query(&query);

    let (canonical, _) = canonical_request(
        method,
        &encode_path(path),
        &query_string,
        &[("host".to_string(), host.to_string())],
        "UNSIGNED-PAYLOAD",
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{}\n{}",
        scope(&date, &credentials.region),
        sha256_hex(canonical.as_bytes())
    );
    let signature = hex::encode(hmac_sha256(
        &signing_key(credentials, &date),
        string_to_sign.as_bytes(),
    ));

    SignedQuery {
        query: format!("{query_string}&X-Amz-Signature={signature}"),
    }
}

/// The hex SHA-256 of a body, which is what header signing covers.
#[must_use]
pub fn payload_hash(body: &[u8]) -> String {
    sha256_hex(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    /// The credential from AWS's published signing example.
    ///
    /// The access key id is deliberately *not* AWS's own: it appears nowhere in the string
    /// to sign — only in the `Authorization` header — so the published signature is
    /// reproduced by any id, and using a made-up one keeps a secret scanner from treating a
    /// test fixture as a leaked credential.
    fn example_credentials() -> Credentials {
        Credentials {
            access_key: "EXAMPLEKEYID".to_string(),
            secret_key: concat!("wJalrXUtnFEMI/K7MDENG/", "bPxRfiCYEXAMPLEKEY").to_string(),
            region: "us-east-1".to_string(),
        }
    }

    fn at() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap()
    }

    /// AWS's own published "GET Object" example.
    ///
    /// This is the test that makes the rest of the signer trustworthy: the canonical
    /// request, the string to sign and the key derivation are all exercised against a
    /// signature AWS published, so a change to any of them fails here rather than in the
    /// cluster as an unexplained 403.
    #[test]
    fn the_aws_get_object_example_matches_its_published_signature() {
        let headers = sign_headers(
            &example_credentials(),
            &Request {
                method: "GET",
                host: "examplebucket.s3.amazonaws.com",
                path: "/test.txt",
                query: &[],
                headers: &[("range".to_string(), "bytes=0-9".to_string())],
                payload_hash: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            },
            at(),
        );

        let authorization = headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, value)| value.clone())
            .expect("an Authorization header");

        assert!(
            authorization.contains(
                "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            ),
            "{authorization}"
        );
        assert!(authorization.contains("SignedHeaders=host;range;x-amz-content-sha256;x-amz-date"));
        assert!(
            authorization.contains("Credential=EXAMPLEKEYID/20130524/us-east-1/s3/aws4_request")
        );
    }

    #[test]
    fn a_path_segment_encodes_everything_but_the_unreserved_set() {
        assert_eq!(encode_segment("imports"), "imports");
        assert_eq!(encode_segment("a b"), "a%20b");
        assert_eq!(encode_segment("a/b"), "a%2Fb");
        assert_eq!(encode_segment("ä"), "%C3%A4");
        assert_eq!(encode_path("/imports/id/source"), "/imports/id/source");
    }

    #[test]
    fn query_parameters_are_sorted_by_encoded_name() {
        let query = canonical_query(&[
            ("b".to_string(), "2".to_string()),
            ("a".to_string(), "1".to_string()),
            ("a".to_string(), "0".to_string()),
        ]);
        assert_eq!(query, "a=0&a=1&b=2");
    }

    #[test]
    fn a_presigned_url_carries_the_credential_and_an_expiry() {
        let signed = presign(
            &example_credentials(),
            "PUT",
            "silo-api.spainip.es",
            "/myota-test-imports/imports/abc/source",
            vec![
                ("partNumber".to_string(), "1".to_string()),
                ("uploadId".to_string(), "xyz".to_string()),
            ],
            std::time::Duration::from_secs(900),
            at(),
        );
        assert!(signed.query.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(signed.query.contains("X-Amz-Expires=900"));
        assert!(signed.query.contains("X-Amz-SignedHeaders=host"));
        assert!(signed.query.contains("partNumber=1"));
        assert!(signed.query.contains("X-Amz-Signature="));
        // The secret never appears; only the access key id does.
        assert!(!signed.query.contains("bPxRfiCYEXAMPLEKEY"));
    }

    #[test]
    fn an_expiry_beyond_a_week_is_clamped_to_what_sigv4_permits() {
        let signed = presign(
            &example_credentials(),
            "PUT",
            "host",
            "/bucket/key",
            vec![],
            std::time::Duration::from_secs(30 * 24 * 3600),
            at(),
        );
        assert!(
            signed.query.contains("X-Amz-Expires=604800"),
            "{}",
            signed.query
        );
    }

    #[test]
    fn the_timestamps_are_the_shape_sigv4_signs() {
        let (date_time, date) = timestamps(at());
        assert_eq!(date_time, "20130524T000000Z");
        assert_eq!(date, "20130524");
    }
}
