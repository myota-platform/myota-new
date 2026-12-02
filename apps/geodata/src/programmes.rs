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

/// One programme as `GET /v1/programmes/{id}` serves it.
///
/// Only the two fields a proposal needs. `entityTypes` carries each accepted category's
/// geometry policy for *this* programme, which is the rule a proposed place is validated
/// against; `defaultEntityType` is the category a place gets when nobody classifies it, and a
/// participant never classifies.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgrammeDetail {
    /// The programme.
    pub id: Uuid,
    /// The category a new place arrives as, when the programme names one.
    #[serde(default)]
    pub default_entity_type: Option<String>,
    /// The categories the programme accepts, with their geometry policies.
    #[serde(default)]
    pub entity_types: Vec<ProgrammeEntityType>,
}

/// One accepted category in one programme.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgrammeEntityType {
    /// The category code.
    pub code: String,
    /// Which geometry types it accepts here. Empty means the catalogue's default applies.
    #[serde(default)]
    pub geometry_policy: Option<GeometryPolicy>,
}

/// The `geometryPolicy` object.
#[derive(Debug, Clone, Deserialize)]
pub struct GeometryPolicy {
    /// The accepted geometry types, in the contract's spelling.
    #[serde(default)]
    pub allowed: Vec<String>,
}

impl ProgrammeDetail {
    /// The geometry types this programme accepts for a category, or an empty list.
    #[must_use]
    pub fn geometry_policy(&self, category: &str) -> Vec<String> {
        self.entity_types
            .iter()
            .find(|entity_type| entity_type.code == category)
            .and_then(|entity_type| entity_type.geometry_policy.as_ref())
            .map(|policy| policy.allowed.clone())
            .unwrap_or_default()
    }
}

/// The slug-to-id index.
pub struct Programmes {
    url: String,
    detail_url: String,
    http: reqwest::Client,
    cache: RwLock<Option<(Instant, HashMap<String, Uuid>)>>,
    /// Programme details, by id. A proposal reads one; the review queue does not, so this
    /// stays small by construction.
    details: RwLock<HashMap<Uuid, (Instant, ProgrammeDetail)>>,
}

impl Programmes {
    /// Builds the client for one `core` base URL.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            url: format!("{}/v1/programmes?limit={PAGE_SIZE}", config.core_url),
            detail_url: format!("{}/v1/programmes", config.core_url),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default(),
            cache: RwLock::new(None),
            details: RwLock::new(HashMap::new()),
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

    /// One programme, cached for the same five minutes as the index.
    ///
    /// Read from `core` rather than taken from an event: `geodata` caches the **category**
    /// projection from the event feed, and a programme's default entity type and per-type
    /// geometry policies are not in it. One HTTP read per approval, cached, is cheaper than
    /// widening the projection for a field only this path asks for.
    pub async fn detail(&self, id: Uuid) -> Result<ProgrammeDetail, ProgrammeError> {
        if let Some((at, detail)) = self
            .details
            .read()
            .ok()
            .and_then(|cache| cache.get(&id).cloned())
        {
            if at.elapsed() < CACHE_TTL {
                return Ok(detail);
            }
        }

        let response = self
            .http
            .get(format!("{}/{id}", self.detail_url))
            .send()
            .await
            .map_err(|error| ProgrammeError(error.to_string()))?;
        if !response.status().is_success() {
            return Err(ProgrammeError(format!(
                "GET /v1/programmes/{id} answered {}",
                response.status()
            )));
        }
        let detail: ProgrammeDetail = response
            .json()
            .await
            .map_err(|error| ProgrammeError(error.to_string()))?;
        if let Ok(mut cache) = self.details.write() {
            cache.insert(id, (Instant::now(), detail.clone()));
        }
        Ok(detail)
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
    fn a_programme_geometry_policy_is_per_category_and_empty_when_unstated() {
        let detail = ProgrammeDetail {
            id: Uuid::nil(),
            default_entity_type: Some("summit".to_string()),
            entity_types: vec![
                ProgrammeEntityType {
                    code: "summit".to_string(),
                    geometry_policy: Some(GeometryPolicy {
                        allowed: vec!["Point".to_string()],
                    }),
                },
                ProgrammeEntityType {
                    code: "park".to_string(),
                    geometry_policy: None,
                },
            ],
        };
        assert_eq!(detail.geometry_policy("summit"), vec!["Point".to_string()]);
        // No stated policy means the catalogue's default applies, which is what an empty list
        // signals to `inspect_geometry` — not "accept nothing".
        assert!(detail.geometry_policy("park").is_empty());
        assert!(detail.geometry_policy("unknown").is_empty());
    }

    #[test]
    fn a_slug_is_matched_case_insensitively() {
        // Slugs are lower case by construction; a client typing `POTA` should still find it
        // rather than get an empty page that looks like "no entities".
        let index: HashMap<String, Uuid> =
            [("pota".to_string(), Uuid::nil())].into_iter().collect();
        assert_eq!(index.get(&"POTA".to_lowercase()), Some(&Uuid::nil()));
    }
}
