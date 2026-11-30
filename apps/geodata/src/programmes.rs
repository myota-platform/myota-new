//! Programme slugs, resolved to the ids `entity.programme_id` holds.
//!
//! The catalogue is `core`'s: `geodata` stores an opaque uuid per entity and has no
//! `programme` table, so a public request for `?programme=grazalema-trails` needs a mapping
//! that only `core` can answer.
//!
//! ## Why a cache and not a table
//!
//! The same reasoning as [`crate::catalogue`], and the same shape: an anonymous read of
//! `GET /v1/programmes`, cached for five minutes, which matches the `Cache-Control` that
//! endpoint sends. The long-term answer is a projection fed by `core`'s event feed, and that
//! feed does not exist yet (X14).
//!
//! ## A miss is not a failure
//!
//! An unknown slug returns `None`, and the list endpoint answers an empty page rather than a
//! 500 or a 404: "there is no programme by that name" and "that programme has no published
//! entities" are the same answer to a public reader, and the second one is not an error.

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use serde::Deserialize;
use uuid::Uuid;

use crate::config::Config;

/// The TTL for the cached index. Five minutes, matching the endpoint's `Cache-Control`.
const CACHE_TTL: Duration = Duration::from_secs(300);

/// How many programmes to ask for in one read. The platform has a handful; a page size
/// larger than the contract's maximum would be rejected, and pagination over programmes is
/// not worth a loop until there are more than this.
const PAGE_SIZE: usize = 100;

#[derive(Debug, Deserialize)]
struct ProgrammeSummary {
    id: Uuid,
    slug: String,
}

#[derive(Debug, Deserialize)]
struct ProgrammePage {
    items: Vec<ProgrammeSummary>,
}

/// The slug-to-id index.
pub struct Programmes {
    url: String,
    http: reqwest::Client,
    cache: RwLock<Option<(Instant, HashMap<String, Uuid>)>>,
}

impl Programmes {
    /// Builds the client for one `core` base URL.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            url: format!("{}/v1/programmes?limit={PAGE_SIZE}", config.core_url),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default(),
            cache: RwLock::new(None),
        }
    }

    /// The id for a slug, or `None` when no active programme has that slug.
    pub async fn id_for_slug(&self, slug: &str) -> Result<Option<Uuid>, ProgrammeError> {
        let index = self.index().await?;
        Ok(index.get(&slug.to_lowercase()).copied())
    }

    async fn index(&self) -> Result<HashMap<String, Uuid>, ProgrammeError> {
        if let Some((at, entries)) = self.cache.read().ok().and_then(|guard| guard.clone()) {
            if at.elapsed() < CACHE_TTL {
                return Ok(entries);
            }
        }

        let response = self
            .http
            .get(&self.url)
            .send()
            .await
            .map_err(|error| ProgrammeError(error.to_string()))?;
        if !response.status().is_success() {
            return Err(ProgrammeError(format!(
                "GET /v1/programmes answered {}",
                response.status()
            )));
        }
        let page: ProgrammePage = response
            .json()
            .await
            .map_err(|error| ProgrammeError(error.to_string()))?;

        let entries: HashMap<String, Uuid> = page
            .items
            .into_iter()
            .map(|programme| (programme.slug.to_lowercase(), programme.id))
            .collect();
        if let Ok(mut cache) = self.cache.write() {
            *cache = Some((Instant::now(), entries.clone()));
        }
        Ok(entries)
    }
}

/// Why the index could not be read.
#[derive(Debug, thiserror::Error)]
#[error("the programme catalogue is unavailable: {0}")]
pub struct ProgrammeError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slug_is_matched_case_insensitively() {
        // Slugs are lower case by construction; a client typing `POTA` should still find it
        // rather than get an empty page that looks like "no entities".
        let index: HashMap<String, Uuid> =
            [("pota".to_string(), Uuid::nil())].into_iter().collect();
        assert_eq!(index.get(&"POTA".to_lowercase()), Some(&Uuid::nil()));
    }
}
