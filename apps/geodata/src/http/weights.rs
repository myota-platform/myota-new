//! Conflation weights: how much each component of a proposed match counts.
//!
//! Three operations, because a table with no writer is not configuration — it is a column
//! that reads as a control and does nothing (the defect X13 closed three of).
//!
//! The weights are a per-category setting with an optional per-programme override, and the
//! built-in constants in [`crate::processing`] are the default when neither applies. They
//! live here rather than in `core`'s programme policy because they are a property of
//! *this* algorithm: `core`'s policy catalogue is a closed vocabulary of award rules, and
//! a weight core cannot validate would be a rule nobody could check (ADR-0026).
//!
//! Every write is audited, and every score records which row answered — retuning a category
//! changes future candidates, never the score already attached to one.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{body_problem, require, AppState, SCOPE_IMPORT};
use crate::problem::{Problem, ProblemType};
use crate::processing::{Weights, DEFAULT_WEIGHTS};

/// How far a stored weight may be from a sum of one before it is refused.
///
/// The column is `numeric(4,3)`, so three weights hold exact decimal values and the sum is
/// exact; the tolerance exists so `0.333 + 0.333 + 0.334` is accepted rather than demanding
/// a reader work out why three decimals of a third do not add up.
const SUM_TOLERANCE: f64 = 0.002;

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/admin/conflation-weights", get(list_weights))
        .route(
            "/v1/admin/conflation-weights/{category_code}",
            put(put_weights).delete(delete_weights),
        )
}

/// One configured row.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightView {
    /// `null` when the row applies to every programme.
    pub programme_id: Option<Uuid>,
    /// The category it applies to.
    pub category_code: String,
    /// The weights.
    pub weights: WeightBody,
    /// When it was last written.
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// The three numbers, as the contract spells them.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightBody {
    /// Name similarity's share.
    pub name: f64,
    /// Proximity's share.
    pub distance: f64,
    /// Category agreement's share.
    #[serde(rename = "type")]
    pub kind: f64,
}

impl From<Weights> for WeightBody {
    fn from(weights: Weights) -> Self {
        Self {
            name: weights.name,
            distance: weights.distance,
            kind: weights.kind,
        }
    }
}

/// The list, plus what applies where nothing is configured.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightPage {
    /// The configured rows, most specific first.
    pub items: Vec<WeightView>,
    /// The built-in constants, so a console can show the effective default without
    /// hard-coding numbers that would then drift from `processing.rs`.
    pub defaults: WeightBody,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutBody {
    /// Absent or `null` writes the category-wide row.
    #[serde(default)]
    programme_id: Option<Uuid>,
    /// The weights.
    weights: WeightBody,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteQuery {
    /// Absent or `null` deletes the category-wide row.
    #[serde(default)]
    programme_id: Option<Uuid>,
}

/// `GET /v1/admin/conflation-weights`
async fn list_weights(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;

    let rows = sqlx::query_as::<
        _,
        (
            Option<Uuid>,
            String,
            f64,
            f64,
            f64,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT programme_id,
                category_code,
                weight_name::float8,
                weight_distance::float8,
                weight_type::float8,
                updated_at
           FROM conflation_weight
          ORDER BY category_code, (programme_id IS NULL) DESC",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let items = rows
        .into_iter()
        .map(
            |(programme_id, category_code, name, distance, kind, updated_at)| WeightView {
                programme_id,
                category_code,
                weights: WeightBody {
                    name,
                    distance,
                    kind,
                },
                updated_at,
            },
        )
        .collect();

    Ok(Json(WeightPage {
        items,
        defaults: DEFAULT_WEIGHTS.into(),
    })
    .into_response())
}

/// `PUT /v1/admin/conflation-weights/{categoryCode}`
async fn put_weights(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(category_code): Path<String>,
    body: Result<Json<PutBody>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    // Tuning how an import decides what is a duplicate is an import operation, so it needs
    // the import scope rather than a new one.
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;

    let category_code = category_code.trim().to_ascii_lowercase();
    if category_code.is_empty() {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "A category code is required.",
        ));
    }

    // The category has to exist. A weight for a code the catalogue does not carry is a
    // setting that never applies, which looks like tuning and is not.
    let known = state
        .catalogue
        .active()
        .await
        .map(|catalogue| catalogue.contains_key(&category_code))
        .unwrap_or(false);
    if !known {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            format!("{category_code:?} is not a category in the catalogue."),
        ));
    }

    check_weights(&body.weights)?;

    sqlx::query(
        "INSERT INTO conflation_weight
             (programme_id, category_code, weight_name, weight_distance, weight_type)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (programme_id, category_code)
             DO UPDATE
            SET weight_name = EXCLUDED.weight_name,
                weight_distance = EXCLUDED.weight_distance,
                weight_type = EXCLUDED.weight_type,
                updated_at = now()",
    )
    .bind(body.programme_id)
    .bind(&category_code)
    .bind(body.weights.name)
    .bind(body.weights.distance)
    .bind(body.weights.kind)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    let row = sqlx::query_as::<
        _,
        (
            Option<Uuid>,
            String,
            f64,
            f64,
            f64,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT programme_id,
                category_code,
                weight_name::float8,
                weight_distance::float8,
                weight_type::float8,
                updated_at
           FROM conflation_weight
          WHERE category_code = $2 AND programme_id IS NOT DISTINCT FROM $1",
    )
    .bind(body.programme_id)
    .bind(&category_code)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    Ok(Json(WeightView {
        programme_id: row.0,
        category_code: row.1,
        weights: WeightBody {
            name: row.2,
            distance: row.3,
            kind: row.4,
        },
        updated_at: row.5,
    })
    .into_response())
}

/// `DELETE /v1/admin/conflation-weights/{categoryCode}`
async fn delete_weights(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(category_code): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;

    // A no-op rather than a 404 when there was nothing to remove: deleting an override that
    // is already gone leaves the state the caller asked for.
    sqlx::query(
        "DELETE FROM conflation_weight
          WHERE category_code = $2 AND programme_id IS NOT DISTINCT FROM $1",
    )
    .bind(query.programme_id)
    .bind(category_code.trim().to_ascii_lowercase())
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

/// Refuses weights that would change what a score means.
///
/// Both rules exist because `CONFLATION_THRESHOLD` was chosen against a score in `[0, 1]`
/// built from a convex combination. Weights outside `[0, 1]`, or summing to more than one,
/// would let every candidate clear the threshold and turn a review queue into a rubber
/// stamp — silently, because the scores would still look like scores.
fn check_weights(weights: &WeightBody) -> Result<(), Problem> {
    for (label, value) in [
        ("name", weights.name),
        ("distance", weights.distance),
        ("type", weights.kind),
    ] {
        if !(0.0..=1.0).contains(&value) || value.is_nan() {
            return Err(Problem::new(
                ProblemType::ValidationFailed,
                format!("Every weight must be between 0 and 1; {label} is {value}."),
            ));
        }
    }

    let sum = weights.name + weights.distance + weights.kind;
    if (sum - 1.0).abs() > SUM_TOLERANCE {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            format!(
                "The weights must sum to 1, because the score is a weighted average and the \
                 match threshold means nothing otherwise; these sum to {sum:.3}."
            ),
        ));
    }
    Ok(())
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "a conflation weight query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weights(name: f64, distance: f64, kind: f64) -> WeightBody {
        WeightBody {
            name,
            distance,
            kind,
        }
    }

    #[test]
    fn the_built_in_defaults_are_a_convex_combination() {
        check_weights(&DEFAULT_WEIGHTS.into()).expect("the defaults are valid");
    }

    #[test]
    fn weights_summing_to_more_than_one_are_refused() {
        let error = check_weights(&weights(0.9, 0.9, 0.9)).expect_err("refused");
        assert!(
            format!("{error:?}").contains("sum to 1"),
            "the refusal says the rule: {error:?}"
        );
    }

    #[test]
    fn a_weight_outside_the_unit_interval_is_refused() {
        let error = check_weights(&weights(1.4, -0.4, 0.0)).expect_err("refused");
        assert!(
            format!("{error:?}").contains("between 0 and 1"),
            "{error:?}"
        );
    }

    /// Three thirds are the case a reader will actually write, and exact equality on
    /// floating point would refuse it.
    #[test]
    fn thirds_are_accepted() {
        check_weights(&weights(0.333, 0.333, 0.334)).expect("thirds sum to one");
    }

    /// A weight of zero is a legitimate answer: a category where a shared name means nothing
    /// scores on proximity alone.
    #[test]
    fn a_zero_weight_is_legitimate() {
        check_weights(&weights(0.0, 1.0, 0.0)).expect("proximity alone");
    }
}
