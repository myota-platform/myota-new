//! The category vocabulary, read from `core`.
//!
//! `geodata` validates an entity's category against the codes a programme accepts, and the
//! codes themselves live in `myota_core` (A9). This is the read side: the public
//! `GET /v1/categories`, cached for five minutes.
//!
//! ## Why a cache rather than a table
//!
//! The alternative is a projection of `core`'s catalogue maintained from events, which is
//! the right long-term shape and needs the event feed (`GET /internal/events`) that X14
//! records as missing. Until then, an anonymous HTTP read of data that changes when an
//! administrator decides something is cheaper than a projection with no feed to fill it,
//! and the TTL bounds how long a retired code keeps validating.
//!
//! A failed fetch is **not** a licence to skip validation: the worker fails the run with a
//! named error rather than importing features whose categories nobody checked.

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::config::Config;

/// The TTL for the cached vocabulary. Five minutes matches the `Cache-Control` the endpoint
/// sends, so the cache and the origin agree about how stale an answer may be.
const CACHE_TTL: Duration = Duration::from_secs(300);

/// One category, as `core` serves it.
#[derive(Debug, Clone, Deserialize)]
pub struct Category {
    /// The code.
    pub code: String,
    /// What a person calls it.
    pub label: String,
    /// The geometry it accepts by default.
    #[serde(default, rename = "defaultGeometryPolicy")]
    pub default_geometry_policy: Option<GeometryPolicy>,
}

/// `{"allowed": ["Point", …]}`.
#[derive(Debug, Clone, Deserialize)]
pub struct GeometryPolicy {
    /// The geometry types the category accepts.
    #[serde(default)]
    pub allowed: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct CataloguePage {
    items: Vec<Category>,
}

/// The cached vocabulary.
pub struct Catalogue {
    url: String,
    http: reqwest::Client,
    cache: RwLock<Option<(Instant, HashMap<String, Category>)>>,
}

impl Catalogue {
    /// Builds the client for one `core` base URL.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            url: format!("{}/v1/categories", config.core_url),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default(),
            cache: RwLock::new(None),
        }
    }

    /// Every active code, with its category.
    pub async fn active(&self) -> Result<HashMap<String, Category>, CatalogueError> {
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
            .map_err(|error| CatalogueError(error.to_string()))?;
        if !response.status().is_success() {
            return Err(CatalogueError(format!(
                "GET /v1/categories answered {}",
                response.status()
            )));
        }
        let page: CataloguePage = response
            .json()
            .await
            .map_err(|error| CatalogueError(error.to_string()))?;

        let entries: HashMap<String, Category> = page
            .items
            .into_iter()
            .map(|category| (category.code.clone(), category))
            .collect();
        if let Ok(mut cache) = self.cache.write() {
            *cache = Some((Instant::now(), entries.clone()));
        }
        Ok(entries)
    }

    /// The geometry a category accepts by default, when the vocabulary says.
    ///
    /// A category with no default policy accepted anything: the vocabulary is a starting
    /// point, and refusing every geometry for a category nobody described would be the
    /// vocabulary's absence deciding an import.
    pub async fn allowed_geometry(&self, code: &str) -> Result<Vec<String>, CatalogueError> {
        let entries = self.active().await?;
        Ok(entries
            .get(code)
            .and_then(|category| category.default_geometry_policy.as_ref())
            .map(|policy| policy.allowed.clone())
            .unwrap_or_default())
    }
}

/// Why the vocabulary could not be read.
#[derive(Debug, thiserror::Error)]
#[error("the category catalogue is unavailable: {0}")]
pub struct CatalogueError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_category_without_a_policy_accepts_any_geometry() {
        let category: Category =
            serde_json::from_value(serde_json::json!({"code": "park", "label": "Park"}))
                .expect("parses");
        assert!(category.default_geometry_policy.is_none());
    }

    #[test]
    fn the_policy_is_read_from_the_camel_case_field() {
        let category: Category = serde_json::from_value(serde_json::json!({
            "code": "summit",
            "label": "Summit",
            "defaultGeometryPolicy": {"allowed": ["Point"]},
        }))
        .expect("parses");
        assert_eq!(
            category.default_geometry_policy.expect("policy").allowed,
            vec!["Point"]
        );
    }
}
