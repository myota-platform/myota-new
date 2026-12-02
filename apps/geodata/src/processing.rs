//! What the worker does with each feature: validate, score a match, promote.
//!
//! ## Validation never aborts a run
//!
//! A malformed feature becomes an `import_error` row and an invalid candidate. The operator
//! sees a complete error report after one pass instead of finding problems one at a time,
//! and a systematic problem — every feature missing a name, say — is visible as a pattern
//! rather than as a failed run with no report.
//!
//! ## Conflation is a proposal, not a decision
//!
//! A plausible match is written with its score **and the components that produced it**, so
//! a reviewer sees why. Above the threshold it is `unresolved` and blocks publication until
//! somebody decides; below it the candidate is new and needs no decision. A match nobody
//! looked at is the one way a bulk import doubles a catalogue.
//!
//! ## Promotion is one transaction
//!
//! Entities, provenance, outbox events and candidate states commit together or not at all.
//! A partially published batch has to be reconciled by hand, which is what the legacy
//! system's per-candidate queue produced.

use std::collections::HashMap;

use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::catalogue::Category;
use crate::imports::Counts;

/// How far a candidate may be from an entity and still be proposed as a match: one
/// kilometre. Beyond that, two places with the same name are two places.
const CONFLATION_RADIUS_METRES: f64 = 1000.0;
/// The score at which a match is worth a human decision. Below it the candidate is new.
const CONFLATION_THRESHOLD: f64 = 0.5;

/// How much each component of a proposed match counts.
///
/// The components are a convex combination — they sum to one — so the score is in `[0, 1]`
/// and `CONFLATION_THRESHOLD` means the same thing whatever the weights are. A category's
/// weights are a `conflation_weight` row; the built-in values below are what applies when
/// nobody has configured one ([ADR-0026]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Weights {
    /// The share of `pg_trgm`'s name similarity.
    pub name: f64,
    /// The share of proximity: 1 at zero metres, 0 at the radius.
    pub distance: f64,
    /// The share of "the categories agree".
    pub kind: f64,
}

/// The weights used when no row applies: the values every score used before they were
/// configurable, kept as the default because they are what the existing candidates were
/// scored with and a comparison across a retune needs a fixed point.
pub const DEFAULT_WEIGHTS: Weights = Weights {
    name: 0.5,
    distance: 0.4,
    kind: 0.1,
};

/// Where the weights that scored a candidate came from.
///
/// Recorded verbatim in `conflation_candidate.reason`, because "why did this score 0.62\n/// when it scored 0.41 last month" has to be answerable after somebody retuned a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightsFrom {
    /// A row for this programme and this category.
    ProgrammeCategory,
    /// A row for this category, applying to every programme.
    Category,
    /// The built-in constants.
    Default,
}

impl WeightsFrom {
    /// The wire spelling, for the `reason` payload.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProgrammeCategory => "programmeCategory",
            Self::Category => "category",
            Self::Default => "default",
        }
    }
}

/// The weights to score this programme's candidates in this category with.
///
/// Resolution is exact → category default → built-in, in one query rather than three
/// round trips: `ORDER BY` puts the row that applies to the most specific scope first and
/// `LIMIT 1` takes it. `programme_id IS NULL` matches the `NULL` that means "every
/// programme", which is why the comparison is `IS NOT DISTINCT FROM`.
pub async fn weights_for(
    pool: &PgPool,
    programme_id: Uuid,
    category_code: &str,
) -> Result<(Weights, WeightsFrom), sqlx::Error> {
    let row = sqlx::query_as::<_, (f64, f64, f64, bool)>(
        "SELECT weight_name::float8,
                weight_distance::float8,
                weight_type::float8,
                programme_id IS NOT NULL AS scoped
           FROM conflation_weight
          WHERE category_code = $2
            AND (programme_id = $1 OR programme_id IS NULL)
          ORDER BY (programme_id IS NULL) ASC
          LIMIT 1",
    )
    .bind(programme_id)
    .bind(category_code)
    .fetch_optional(pool)
    .await?;

    Ok(match row {
        Some((name, distance, kind, true)) => (
            Weights {
                name,
                distance,
                kind,
            },
            WeightsFrom::ProgrammeCategory,
        ),
        Some((name, distance, kind, false)) => (
            Weights {
                name,
                distance,
                kind,
            },
            WeightsFrom::Category,
        ),
        None => (DEFAULT_WEIGHTS, WeightsFrom::Default),
    })
}

/// What PostGIS says about one feature's geometry.
pub struct Verdict {
    /// The geometry type, in the contract's spelling (`Point`, `MultiPolygon`, …).
    pub geometry_type: String,
    /// Valid GeoJSON of the repaired geometry.
    pub geometry: Value,
    /// Valid GeoJSON of its centroid.
    pub centroid: Value,
    /// Whether the input had to be repaired, and therefore wants a warning row.
    pub repaired: bool,
}

/// Why a geometry could not be used.
#[derive(Debug)]
pub struct GeometryRefusal {
    /// A stable code for `import_error.code`.
    pub code: &'static str,
    /// What happened.
    pub message: String,
}

/// Validates a geometry in PostGIS: parse, emptiness, topology, type.
///
/// A self-intersecting polygon is **repaired** with `ST_MakeValid` rather than refused: the
/// source data is almost always right about *where* the place is and wrong about the winding
/// order, and dropping it would lose a real entity to a fixable defect. The repair is
/// recorded as a warning so the reviewer knows.
pub async fn inspect_geometry(
    pool: &PgPool,
    geometry: &Value,
    allowed_types: &[String],
) -> Result<Verdict, GeometryRefusal> {
    let raw = geometry.to_string();
    let row = sqlx::query_as::<_, (String, bool, bool, String, String)>(
        "WITH input AS (
             SELECT ST_SetSRID(ST_GeomFromGeoJSON($1::text), 4326) AS g
         ), checked AS (
             SELECT g, ST_IsValid(g) AS valid, ST_IsEmpty(g) AS empty FROM input
         ), fixed AS (
             SELECT CASE WHEN valid THEN g ELSE ST_MakeValid(g) END AS g, valid, empty FROM checked
         )
         SELECT GeometryType(g), valid, empty,
                ST_AsGeoJSON(ST_Centroid(g))::text,
                ST_AsGeoJSON(g)::text
           FROM fixed",
    )
    .bind(&raw)
    .fetch_one(pool)
    .await
    .map_err(|error| GeometryRefusal {
        code: "geometry.unparseable",
        message: format!("the geometry is not valid GeoJSON: {error}"),
    })?;

    let (geometry_type, valid, empty, centroid, repaired_geometry) = row;
    if empty {
        return Err(GeometryRefusal {
            code: "geometry.empty",
            message: "the geometry is empty".to_string(),
        });
    }
    let geometry_type = normalise_type(&geometry_type);
    if !allowed_types.is_empty()
        && !allowed_types
            .iter()
            .any(|allowed| allowed == &geometry_type)
    {
        return Err(GeometryRefusal {
            code: "geometry.type_not_allowed",
            message: format!(
                "a {geometry_type} is not accepted by this category; it accepts {}",
                allowed_types.join(", ")
            ),
        });
    }

    let parse = |text: String| serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(Verdict {
        geometry_type,
        geometry: parse(repaired_geometry),
        centroid: parse(centroid),
        repaired: !valid,
    })
}

/// `POINT` → `Point`, `ST_MULTIPOLYGON` → `MultiPolygon`.
///
/// An explicit table rather than a capitalisation rule: `MultiPolygon` is not `Multipolygon`,
/// and a geometry type is compared against the catalogue's policy by name.
fn normalise_type(raw: &str) -> String {
    let upper = raw.strip_prefix("ST_").unwrap_or(raw);
    match upper {
        "POINT" => "Point",
        "LINESTRING" => "LineString",
        "POLYGON" => "Polygon",
        "MULTIPOINT" => "MultiPoint",
        "MULTILINESTRING" => "MultiLineString",
        "MULTIPOLYGON" => "MultiPolygon",
        "GEOMETRYCOLLECTION" => "GeometryCollection",
        other => other,
    }
    .to_string()
}

/// What validation concluded about one feature.
pub enum Outcome {
    /// The feature is a candidate. `warnings` are recorded but do not invalidate it.
    Valid {
        /// The geometry, as repaired.
        verdict: Verdict,
        /// Warnings to record (`geometry.self_intersection`, …).
        warnings: Vec<(&'static str, String)>,
    },
    /// The feature cannot become an entity. `reason` is shown to the reviewer.
    Invalid {
        /// The code for the `import_error` row.
        code: &'static str,
        /// What is wrong, naming the field.
        reason: String,
    },
}

/// Everything validation needs about a feature.
pub struct FeatureFacts<'a> {
    /// Its name.
    pub name: Option<&'a str>,
    /// Its category code.
    pub category: Option<&'a str>,
    /// Its geometry.
    pub geometry: Option<&'a Value>,
}

/// Applies the validation rules in the order a person would explain them.
pub async fn validate(
    pool: &PgPool,
    facts: &FeatureFacts<'_>,
    catalogue: &HashMap<String, Category>,
) -> Outcome {
    let Some(category) = facts.category else {
        return Outcome::Invalid {
            code: "category.missing",
            reason: "`properties.category` is missing; an entity needs one category code."
                .to_string(),
        };
    };
    let Some(known) = catalogue.get(category) else {
        return Outcome::Invalid {
            code: "category.unknown",
            reason: format!(
                "`{category}` is not in the category catalogue; add it there before importing."
            ),
        };
    };
    if facts.name.is_none() {
        return Outcome::Invalid {
            code: "name.missing",
            reason: "`properties.name` is missing; an entity needs a name a person can read."
                .to_string(),
        };
    }
    let Some(geometry) = facts.geometry else {
        return Outcome::Invalid {
            code: "geometry.missing",
            reason: "the feature has no geometry.".to_string(),
        };
    };

    let allowed = known
        .default_geometry_policy
        .as_ref()
        .map(|policy| policy.allowed.clone())
        .unwrap_or_default();

    match inspect_geometry(pool, geometry, &allowed).await {
        Ok(verdict) => {
            let warnings = if verdict.repaired {
                vec![(
                    "geometry.self_intersection",
                    "the ring did not close cleanly; the geometry was repaired before storing it."
                        .to_string(),
                )]
            } else {
                Vec::new()
            };
            Outcome::Valid { verdict, warnings }
        }
        Err(refusal) => Outcome::Invalid {
            code: refusal.code,
            reason: refusal.message,
        },
    }
}

/// Records a candidate (upserting on a retried batch) and returns its id.
pub async fn upsert_candidate(
    pool: &PgPool,
    run_id: Uuid,
    source_feature_id: &str,
    payload: &Value,
    verdict: &Verdict,
    state: &str,
    reject_reason: Option<&str>,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v4();
    let geometry = verdict.geometry.to_string();
    let row: (Uuid,) = sqlx::query_as(
        "INSERT INTO import_candidate (id, run_id, source_feature_id, payload, geom, state, reject_reason)
         VALUES ($1, $2, $3, $4, ST_SetSRID(ST_GeomFromGeoJSON($5::text), 4326), $6, $7)
         ON CONFLICT (run_id, source_feature_id) DO UPDATE
             SET payload = EXCLUDED.payload,
                 geom = EXCLUDED.geom,
                 state = EXCLUDED.state,
                 reject_reason = EXCLUDED.reject_reason,
                 updated_at = now()
         RETURNING id",
    )
    .bind(id)
    .bind(run_id)
    .bind(source_feature_id)
    .bind(payload)
    .bind(&geometry)
    .bind(state)
    .bind(reject_reason)
    .fetch_one(pool)
    .await?;
    Ok(row.0)
}

/// Records a candidate that never got a usable geometry (no shape, unparseable).
pub async fn insert_ungraphed_candidate(
    pool: &PgPool,
    run_id: Uuid,
    source_feature_id: &str,
    payload: &Value,
    state: &str,
    reject_reason: Option<&str>,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v4();
    let row: (Uuid,) = sqlx::query_as(
        "INSERT INTO import_candidate (id, run_id, source_feature_id, payload, state, reject_reason)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (run_id, source_feature_id) DO UPDATE
             SET payload = EXCLUDED.payload,
                 state = EXCLUDED.state,
                 reject_reason = EXCLUDED.reject_reason,
                 updated_at = now()
         RETURNING id",
    )
    .bind(id)
    .bind(run_id)
    .bind(source_feature_id)
    .bind(payload)
    .bind(state)
    .bind(reject_reason)
    .fetch_one(pool)
    .await?;
    Ok(row.0)
}

/// Writes one `import_error` row. Idempotent per `(run, candidate, code)`, so a retried
/// batch does not double the report.
pub async fn record_error(
    pool: &PgPool,
    run_id: Uuid,
    candidate_id: Option<Uuid>,
    severity: &str,
    code: &str,
    message: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO import_error (id, run_id, candidate_id, severity, code, message)
         SELECT $1, $2, $3, $4, $5, $6
          WHERE NOT EXISTS (
                SELECT 1 FROM import_error
                 WHERE run_id = $2 AND code = $5
                   AND (candidate_id IS NOT DISTINCT FROM $3))",
    )
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(candidate_id)
    .bind(severity)
    .bind(code)
    .bind(message)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Proposes a match for one candidate, in PostGIS, and records it when it is plausible.
///
/// The name similarity is `pg_trgm`'s: it is already the index behind catalogue search, and
/// a second implementation of "similar names" in Rust would disagree with it.
pub async fn conflate(
    pool: &PgPool,
    run_id: Uuid,
    programme_id: Uuid,
    candidate_id: Uuid,
    name: &str,
    category: &str,
) -> Result<Option<f64>, sqlx::Error> {
    let row = sqlx::query_as::<_, (Uuid, String, f64, f64)>(
        "SELECT e.id, e.entity_type_code,
                similarity(e.name, $2)::float8 AS name_similarity,
                ST_Distance(e.centroid::geography,
                            ST_Centroid(c.geom)::geography)::float8 AS metres
           FROM entity e
           JOIN import_candidate c ON c.id = $1
          WHERE e.programme_id = $3
            AND e.status = 'published'
            AND e.centroid && ST_Expand(ST_Centroid(c.geom), 0.02)
            AND ST_Distance(e.centroid::geography, ST_Centroid(c.geom)::geography) <= $4
          ORDER BY metres ASC
          LIMIT 1",
    )
    .bind(candidate_id)
    .bind(name)
    .bind(programme_id)
    .bind(CONFLATION_RADIUS_METRES)
    .fetch_optional(pool)
    .await?;

    let Some((entity_id, entity_type, name_similarity, metres)) = row else {
        // Nothing within a kilometre: the candidate is new, and there is nothing for a
        // reviewer to decide.
        return Ok(None);
    };

    let distance_component = (1.0 - metres / CONFLATION_RADIUS_METRES).max(0.0);
    let type_component = if entity_type == category { 1.0 } else { 0.0 };
    let (weights, weights_from) = weights_for(pool, programme_id, category).await?;
    let score = (weights.name * name_similarity
        + weights.distance * distance_component
        + weights.kind * type_component)
        .clamp(0.0, 1.0);

    if score < CONFLATION_THRESHOLD {
        // A match too weak to be worth a decision. Recording it as a row would make every
        // import look like it needs hundreds of decisions.
        return Ok(None);
    }

    sqlx::query(
        "INSERT INTO conflation_candidate (id, run_id, candidate_id, entity_id, score, reason, resolution)
         VALUES ($1, $2, $3, $4, $5::text::numeric, $6, 'unresolved')
         ON CONFLICT (candidate_id) DO UPDATE
             SET entity_id = EXCLUDED.entity_id,
                 score = EXCLUDED.score,
                 reason = EXCLUDED.reason,
                 updated_at = now()
           WHERE conflation_candidate.resolution = 'unresolved'",
    )
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(candidate_id)
    .bind(entity_id)
    .bind(score.to_string())
    .bind(serde_json::json!({
        "nameSimilarity": name_similarity,
        "centroidDistanceMetres": metres.round() as i64,
        "weights": {
            "name": weights.name,
            "distance": weights.distance,
            "type": weights.kind,
        },
        // Which row answered, so a score stays explainable after the weights are retuned.
        "weightsFrom": weights_from.as_str(),
        "typeAgrees": type_component > 0.0,
    }))
    .execute(pool)
    .await?;

    Ok(Some(score))
}

/// Promotes up to `max_candidates` decided candidates, in one transaction.
///
/// Returns how many were promoted. Zero means there is nothing left to promote, which is
/// what the caller uses to decide the run is finished.
pub async fn promote_batch(
    pool: &PgPool,
    run_id: Uuid,
    max_candidates: i64,
) -> Result<usize, sqlx::Error> {
    let mut transaction = pool.begin().await?;

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            Uuid,
            Uuid,
            String,
            Option<String>,
            Option<Uuid>,
            String,
            Option<String>,
        ),
    >(
        "SELECT c.id, r.id, r.programme_id, c.source_feature_id, c.payload->>'name',
                con.entity_id, COALESCE(con.resolution, 'new'), c.payload->>'category'
           FROM import_candidate c
           JOIN import_run r ON r.id = c.run_id
           LEFT JOIN conflation_candidate con ON con.candidate_id = c.id
          WHERE c.run_id = $1
            AND c.state = 'valid'
            AND (con.id IS NULL OR con.resolution IN ('new', 'merge'))
          ORDER BY c.created_at, c.id
          LIMIT $2
          FOR UPDATE OF c SKIP LOCKED",
    )
    .bind(run_id)
    .bind(max_candidates)
    .fetch_all(&mut *transaction)
    .await?;

    let mut promoted = 0_usize;
    for (
        candidate_id,
        run,
        programme_id,
        source_feature_id,
        name,
        merge_entity,
        resolution,
        category,
    ) in rows
    {
        let Some(category) = category else {
            // Validation refuses this; reaching here means a row was edited outside the API.
            sqlx::query(
                "UPDATE import_candidate SET state = 'invalid', reject_reason = 'No category at promotion time.', updated_at = now()
                  WHERE id = $1",
            )
            .bind(candidate_id)
            .execute(&mut *transaction)
            .await?;
            continue;
        };

        let entity_id = match (resolution.as_str(), merge_entity) {
            ("merge", Some(entity_id)) => {
                sqlx::query(
                    "UPDATE entity
                        SET geom = c.geom,
                            centroid = ST_Centroid(c.geom),
                            bbox = ST_MakeEnvelope(ST_XMin(c.geom), ST_YMin(c.geom),
                                                   ST_XMax(c.geom), ST_YMax(c.geom), 4326),
                            revision = revision + 1,
                            updated_at = now()
                       FROM import_candidate c
                      WHERE entity.id = $1 AND c.id = $2",
                )
                .bind(entity_id)
                .bind(candidate_id)
                .execute(&mut *transaction)
                .await?;
                entity_id
            }
            _ => {
                insert_entity(
                    &mut transaction,
                    programme_id,
                    &category,
                    &name.unwrap_or_else(|| source_feature_id.clone()),
                    candidate_id,
                )
                .await?
            }
        };

        // Provenance in the same transaction as the entity: attribution that can be written
        // later is attribution that can be forgotten.
        // `kind = 'import'` and the surrogate id are both stated: a provenance row names its
        // origin as its first fact (ADR-0032), and the primary key is the row id because a
        // proposal-sourced row has no snapshot. `ON CONFLICT DO NOTHING` now targets the
        // partial unique index on (entity, snapshot, feature), which is what a re-run of the
        // same promotion would collide with.
        sqlx::query(
            "INSERT INTO entity_provenance (id, entity_id, kind, snapshot_id, source_feature_id, confidence)
             SELECT $4, $1, 'import', r.snapshot_id, $3, 1.0
               FROM import_run r WHERE r.id = $2
             ON CONFLICT DO NOTHING",
        )
        .bind(entity_id)
        .bind(run)
        .bind(&source_feature_id)
        .bind(Uuid::new_v4())
        .execute(&mut *transaction)
        .await?;

        // The event that lets `activity` accept activations at this place.
        let facts = sqlx::query_as::<_, (String, String, f64, f64, Option<f64>)>(
            "SELECT entity_type_code, name, ST_X(centroid)::float8, ST_Y(centroid)::float8,
                    elevation_metres::float8
               FROM entity WHERE id = $1",
        )
        .bind(entity_id)
        .fetch_one(&mut *transaction)
        .await?;

        let event = myota_ops::Event::new(
            "geodata.entity.published.v1",
            format!("entity:{entity_id}"),
            serde_json::json!({
                "entityId": entity_id,
                "programmeId": programme_id,
                "entityTypeCode": facts.0,
                "name": facts.1,
                "centroid": { "lon": facts.2, "lat": facts.3 },
                "elevationMetres": facts.4,
            }),
        );
        myota_ops::outbox::enqueue(&mut transaction, &event)
            .await
            .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;

        sqlx::query(
            "UPDATE import_candidate SET state = 'promoted', updated_at = now() WHERE id = $1",
        )
        .bind(candidate_id)
        .execute(&mut *transaction)
        .await?;
        promoted += 1;
    }

    if promoted == 0 {
        // Nothing promoted and nothing to promote: the run is as published as it will get.
        transaction.rollback().await?;
        return Ok(0);
    }
    transaction.commit().await?;
    Ok(promoted)
}

/// Inserts a new published entity for a candidate, and its primary category.
async fn insert_entity(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    programme_id: Uuid,
    category: &str,
    name: &str,
    candidate_id: Uuid,
) -> Result<Uuid, sqlx::Error> {
    let entity_id = Uuid::new_v4();
    let slug = slug_for(name, candidate_id);

    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status,
                             geom, centroid, bbox, published_at)
         SELECT $1, $2, $3, $4, $5, 'published',
                c.geom, ST_Centroid(c.geom),
                ST_MakeEnvelope(ST_XMin(c.geom), ST_YMin(c.geom),
                                ST_XMax(c.geom), ST_YMax(c.geom), 4326),
                now()
           FROM import_candidate c WHERE c.id = $6",
    )
    .bind(entity_id)
    .bind(programme_id)
    .bind(category)
    .bind(name)
    .bind(&slug)
    .bind(candidate_id)
    .execute(&mut **transaction)
    .await?;

    sqlx::query(
        "INSERT INTO entity_category (entity_id, category_code, is_primary)
         VALUES ($1, $2, true) ON CONFLICT DO NOTHING",
    )
    .bind(entity_id)
    .bind(category)
    .execute(&mut **transaction)
    .await?;

    Ok(entity_id)
}

/// A slug that cannot collide: the name, plus six hex characters of the candidate id.
///
/// Deriving the suffix from the candidate rather than from a counter means re-running a
/// promotion produces the same slug for the same feature, and two features with one name do
/// not fight over `parque-nacional`.
fn slug_for(name: &str, candidate_id: Uuid) -> String {
    let mut base: String = name
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let base = base.trim_matches('-');
    let base = if base.is_empty() { "entity" } else { base };
    let base: String = base.chars().take(72).collect();
    let digest = Sha256::digest(candidate_id.as_bytes());
    let suffix = hex::encode(&digest[..3]);
    format!("{base}-{suffix}")
}

/// Whether anything promotable remains.
pub async fn has_promotable(pool: &PgPool, run_id: Uuid) -> Result<bool, sqlx::Error> {
    let remaining: i64 = sqlx::query_scalar(
        "SELECT count(*)
           FROM import_candidate c
           LEFT JOIN conflation_candidate con ON con.candidate_id = c.id
          WHERE c.run_id = $1 AND c.state = 'valid'
            AND (con.id IS NULL OR con.resolution IN ('new', 'merge'))",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await?;
    Ok(remaining > 0)
}

/// Recomputes and stores the counters, returning them.
pub async fn counts(pool: &PgPool, run_id: Uuid) -> Result<Counts, sqlx::Error> {
    crate::imports::refresh_counts(pool, run_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_types_are_spelled_the_way_the_contract_spells_them() {
        assert_eq!(normalise_type("POINT"), "Point");
        assert_eq!(normalise_type("ST_MULTIPOLYGON"), "MultiPolygon");
        assert_eq!(normalise_type("MULTILINESTRING"), "MultiLineString");
        assert_eq!(normalise_type("ST_LineString"), "LineString");
    }

    #[test]
    fn a_slug_is_readable_and_carries_a_stable_suffix() {
        let candidate = Uuid::parse_str("2c9f5a73-6d1e-4b08-9f4a-3e7c2b5d1a68").unwrap();
        let slug = slug_for("Parque Nacional da Peneda-Gerês", candidate);
        assert!(
            slug.starts_with("parque-nacional-da-peneda-ger-s-"),
            "{slug}"
        );
        assert!(!slug.contains("--"), "{slug}");
        assert_eq!(slug, slug_for("Parque Nacional da Peneda-Gerês", candidate));
    }

    #[test]
    fn a_name_with_no_letters_still_produces_a_slug() {
        let slug = slug_for("···", Uuid::nil());
        assert!(slug.starts_with("entity-"), "{slug}");
    }

    #[test]
    fn a_long_name_is_truncated_to_leave_room_for_the_suffix() {
        let long = "a".repeat(200);
        let slug = slug_for(&long, Uuid::nil());
        // 72 characters of name, a hyphen, six of suffix.
        assert!(slug.len() <= 72 + 1 + 6, "{}", slug.len());
    }
}
