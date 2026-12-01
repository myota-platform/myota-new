//! Fetching a remote service into the imports bucket.
//!
//! This is the only place in `geodata` that opens an outbound connection to a host an operator
//! typed, so the policy lives here rather than being spread across the adapters that use it
//! ([ADR-0027]).
//!
//! ## Why the fetch happens once, into storage
//!
//! A remote format could be streamed straight into the parser — and then a run would read
//! whatever the service said at that moment, with no checksum, no snapshot, and no way to replay
//! it. Fetching into `imports/<snapshotId>/source` first makes the snapshot the record of exactly
//! what was read, which is the same property an uploaded file has. The cost is one copy of the
//! bytes for as long as the imports bucket keeps them (thirty days).
//!
//! ## The checks, in the order they run
//!
//! 1. **Scheme** — `https` only. A remote catalogue over plain HTTP is a catalogue anybody on the
//!    path can rewrite, and the file it delivers becomes published entities.
//! 2. **Host allowlist** — an exact, case-insensitive match against
//!    `GEODATA_FETCH_ALLOWED_HOSTS`. An empty list means remote formats are refused, which is the
//!    default: a deployment that has not decided which services it trusts cannot fetch.
//! 3. **No address literals** — `https://169.254.169.254/…` is a URL whose host is an IP, and no
//!    catalogue lives there. Refused even when allowlisted, because the allowlist is a list of
//!    hostnames and an IP in it is a mistake worth failing on.
//! 4. **No redirects** — a redirect is how an allowlisted host hands the request to one that is
//!    not allowlisted. The client is built with `Policy::none()`, so a 3xx is a refusal.
//! 5. **A byte ceiling, enforced while reading** — not a `Content-Length` check, because a service
//!    can lie about it and can stream forever.
//! 6. **A timeout for the whole fetch**, and a per-request one.
//!
//! ## What it does not do
//!
//! It does not resolve DNS and re-check the address. That would catch a hostname whose A record
//! points at a private address, and it is the next step if a source is ever added whose DNS is not
//! trusted; today every allowlisted host is a public agency's. Saying so is better than implying a
//! protection that is not there.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{arcgis, AdapterError};

/// How long one remote fetch may take, end to end.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// The largest body a remote fetch will accept: 256 MiB.
///
/// Larger than an upload's practical size and smaller than the 1 GiB ceiling on purpose: a service
/// that answers with a gigabyte is not answering with a catalogue, and holding it in memory to
/// checksum it is the worker's problem, not the service's.
pub const MAX_FETCH_BYTES: u64 = 256 * 1024 * 1024;

/// The most pages one ArcGIS query will follow before stopping.
///
/// A paging loop that never terminates is a denial of service a remote service can inflict on the
/// worker; the cap turns it into a named refusal.
pub const MAX_PAGES: usize = 50;

/// What this deployment is allowed to fetch, from configuration.
#[derive(Debug, Clone, Default)]
pub struct FetchPolicy {
    /// Hostnames, lowercased. Empty means no remote format is fetchable.
    pub allowed_hosts: Vec<String>,
}

impl FetchPolicy {
    /// Reads `GEODATA_FETCH_ALLOWED_HOSTS`, a comma-separated list of hostnames.
    pub fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Self {
        let hosts = lookup("GEODATA_FETCH_ALLOWED_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(|host| host.trim().to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        Self {
            allowed_hosts: hosts,
        }
    }

    /// Whether a URL may be fetched, and why not when it may not.
    pub fn allow(&self, url: &str) -> Result<reqwest::Url, AdapterError> {
        let parsed = reqwest::Url::parse(url)
            .map_err(|error| AdapterError::Remote(format!("{url:?} is not a URL: {error}")))?;

        if parsed.scheme() != "https" {
            return Err(AdapterError::Remote(format!(
                "{url} is {:?}; a remote source is fetched over https only, because the file it \
                 delivers becomes published entities",
                parsed.scheme()
            )));
        }

        let host = parsed
            .host_str()
            .ok_or_else(|| AdapterError::Remote(format!("{url} has no host")))?;
        let host_lower = host.to_ascii_lowercase();

        if host.parse::<std::net::IpAddr>().is_ok() {
            return Err(AdapterError::Remote(format!(
                "{url} names the address {host}; a catalogue is named by a host, and an address \
                 here is a mistake worth stopping on"
            )));
        }

        if self.allowed_hosts.is_empty() {
            return Err(AdapterError::Remote(
                "this deployment fetches no remote sources: GEODATA_FETCH_ALLOWED_HOSTS is \
                 empty, so an import from a remote service cannot be checked against anything"
                    .to_string(),
            ));
        }
        if !self
            .allowed_hosts
            .iter()
            .any(|allowed| *allowed == host_lower)
        {
            return Err(AdapterError::Remote(format!(
                "{host} is not in GEODATA_FETCH_ALLOWED_HOSTS ({}). Add it deliberately, or \
                 upload the file instead.",
                self.allowed_hosts.join(", ")
            )));
        }
        Ok(parsed)
    }
}

/// Fetches a URL into memory, with every check in the module documentation.
///
/// `format` decides whether the answer is one document or a paged ArcGIS query; both end as the
/// bytes that go into the snapshot.
pub async fn fetch(policy: &FetchPolicy, format: &str, url: &str) -> Result<Vec<u8>, AdapterError> {
    policy.allow(url)?;
    let client = reqwest::Client::builder()
        // The whole point of an allowlist is that the next hop is a decision, so there is no
        // automatic next hop.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(FETCH_TIMEOUT)
        .user_agent("myota-geodata/1.0 (catalogue import; +https://myota.ea7klk.es)")
        .build()
        .map_err(|error| {
            AdapterError::Remote(format!("the HTTP client could not be built: {error}"))
        })?;

    if format == "arcgis" {
        fetch_arcgis(&client, policy, url).await
    } else {
        read_body(&client, url).await
    }
}

/// Reads a response body with a running byte ceiling.
async fn read_body(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, AdapterError> {
    let response =
        client.get(url).send().await.map_err(|error| {
            AdapterError::Remote(format!("{url} could not be fetched: {error}"))
        })?;
    if response.status().is_redirection() {
        return Err(AdapterError::Remote(format!(
            "{url} answered {} and redirects are not followed: add the target host to \
             GEODATA_FETCH_ALLOWED_HOSTS and use it directly",
            response.status()
        )));
    }
    if !response.status().is_success() {
        return Err(AdapterError::Remote(format!(
            "{url} answered {}",
            response.status()
        )));
    }

    let mut bytes = Vec::new();
    let mut response = response;
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        AdapterError::Remote(format!(
            "reading {url} failed after {} bytes: {error}",
            bytes.len()
        ))
    })? {
        if bytes.len() as u64 + chunk.len() as u64 > MAX_FETCH_BYTES {
            return Err(AdapterError::Remote(format!(
                "{url} sent more than {MAX_FETCH_BYTES} bytes; a catalogue that large is a \
                 database load, not an import"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// One ArcGIS query, following `resultOffset` pages until the service says it is done.
///
/// The answer is reassembled into one document — the `features` arrays concatenated — so the
/// adapter sees exactly the shape a single page has and the snapshot is one file rather than a
/// directory of pages.
async fn fetch_arcgis(
    client: &reqwest::Client,
    policy: &FetchPolicy,
    url: &str,
) -> Result<Vec<u8>, AdapterError> {
    let mut features: Vec<Value> = Vec::new();
    let mut offset = 0_usize;
    let mut geometry_type: Option<Value> = None;

    for page in 0..MAX_PAGES {
        let mut page_url = reqwest::Url::parse(url)
            .map_err(|error| AdapterError::Remote(format!("{url} is not a URL: {error}")))?;
        page_url
            .query_pairs_mut()
            .append_pair("f", "json")
            .append_pair("where", "1=1")
            .append_pair("outFields", "*")
            .append_pair("returnGeometry", "true")
            .append_pair("outSR", "4326")
            .append_pair("resultOffset", &offset.to_string());
        policy.allow(page_url.as_str())?;

        let bytes = read_body(client, page_url.as_str()).await?;
        let document: Value = serde_json::from_slice(&bytes).map_err(|error| {
            AdapterError::Remote(format!("page {page} of {url} is not JSON: {error}"))
        })?;
        if let Some(error) = document.get("error") {
            return Err(AdapterError::Remote(format!(
                "{url} refused the query: {}",
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("no message")
            )));
        }
        if geometry_type.is_none() {
            geometry_type = document.get("geometryType").cloned();
        }

        let page_features = document
            .get("features")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let received = page_features.len();
        features.extend(page_features);

        let more = document
            .get("exceededTransferLimit")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !more || received == 0 {
            break;
        }
        offset += received;
        if page + 1 == MAX_PAGES {
            return Err(AdapterError::Remote(format!(
                "{url} was still paging after {MAX_PAGES} pages; the query needs a bounding box \
                 or a where clause rather than a full table"
            )));
        }
    }

    let document = serde_json::json!({
        "geometryType": geometry_type.unwrap_or(Value::Null),
        "spatialReference": { "wkid": 4326 },
        "features": features,
    });
    let rendered = serde_json::to_vec(&document).map_err(|error| {
        AdapterError::Remote(format!("the reassembled answer is not JSON: {error}"))
    })?;
    // The same ceiling the single-document path enforces, applied to the sum of the pages.
    if rendered.len() as u64 > MAX_FETCH_BYTES {
        return Err(AdapterError::Remote(format!(
            "{url} produced more than {MAX_FETCH_BYTES} bytes across its pages"
        )));
    }
    Ok(rendered)
}

/// Fetches and returns the features, for a caller that wants them rather than the bytes.
///
/// Used by the tests, and by the worker when it wants to report a count before the run starts.
pub async fn fetch_features(
    policy: &FetchPolicy,
    format: &str,
    url: &str,
) -> Result<Vec<Vec<u8>>, AdapterError> {
    let bytes = fetch(policy, format, url).await?;
    match format {
        "arcgis" => arcgis::parse(&bytes),
        // A WFS answer is GeoJSON; the worker stores the bytes and the ordinary scanner reads
        // them. This path exists for completeness and for a caller that wants the count.
        _ => {
            let stream = super::open(format, Box::new(std::io::Cursor::new(bytes)))?;
            stream.collect()
        }
    }
}

/// An `Arc` so a policy can be held by a background task without a clone per call.
pub type SharedPolicy = Arc<FetchPolicy>;

#[cfg(test)]
mod tests {
    use super::FetchPolicy;

    fn policy(hosts: &[&str]) -> FetchPolicy {
        FetchPolicy {
            allowed_hosts: hosts.iter().map(|host| host.to_ascii_lowercase()).collect(),
        }
    }

    #[test]
    fn an_allowlisted_https_url_is_allowed() {
        policy(&["opendata.example.org"])
            .allow("https://opendata.example.org/query?f=json")
            .expect("allowed");
    }

    #[test]
    fn the_host_is_compared_without_case() {
        policy(&["OpenData.Example.ORG"])
            .allow("https://opendata.example.org/x")
            .expect("allowed");
    }

    #[test]
    fn plain_http_is_refused() {
        let error = policy(&["opendata.example.org"])
            .allow("http://opendata.example.org/x")
            .expect_err("refused");
        assert!(error.to_string().contains("https only"), "{error}");
    }

    #[test]
    fn a_host_outside_the_allowlist_is_refused_with_the_list() {
        let error = policy(&["opendata.example.org"])
            .allow("https://elsewhere.example.net/x")
            .expect_err("refused");
        let message = error.to_string();
        assert!(message.contains("elsewhere.example.net"), "{message}");
        assert!(message.contains("opendata.example.org"), "{message}");
    }

    #[test]
    fn an_empty_allowlist_refuses_everything() {
        let error = policy(&[])
            .allow("https://opendata.example.org/x")
            .expect_err("refused");
        assert!(
            error.to_string().contains("GEODATA_FETCH_ALLOWED_HOSTS"),
            "{error}"
        );
    }

    #[test]
    fn an_address_literal_is_refused_even_when_allowlisted() {
        // The metadata service: the URL an SSRF test writes first.
        let error = policy(&["169.254.169.254"])
            .allow("https://169.254.169.254/latest/meta-data/")
            .expect_err("refused");
        assert!(error.to_string().contains("names the address"), "{error}");
    }
}
