//! Participant proposals: the one write path a participant has into the catalogue.
//!
//! ## What a proposal is, and is not
//
// It is a **request for review** that carries the evidence: a new place (programme, name,
// geometry) or a correction to an existing one (entity, and optionally a new geometry or
// name), with a note saying why. It is not a write: nothing in `entity` changes until an
// administrator decides it. That is the difference between a participant and an
// administrator, expressed in the only place that cannot be bypassed — the absence of a
// write.
//
// ## Why approval is one transaction
//
// The decision and its effect commit together. An approved proposal whose entity was never
// created is a participant told "yes" about a place that does not exist; an entity created by
// a proposal that is still `open` is a write nobody decided. Both are impossible if the two
// are one transaction, so they are.
//
// ## What approval creates
//
//   new_entity     an `entity` in **`draft`**, with `entity_type_code` from the programme's
//                  default type and provenance `kind = 'proposal'` naming this proposal.
//                  Publishing it is A18's operation, and deliberately not folded in here.
//   correction     the geometry and/or name the proposal carries, applied to the entity with
//                  `revision + 1`, plus an `entity_review` row recording the decision.
//
// **Why `draft` and not `published`.** The issue that specified this said "sets the entity's
// `published_at` only if the programme's policy says an imported place is published on
// acceptance". There is no such rule in the catalogue: the policy vocabulary is
// `activation.*`, `qso.*` and `scoring.*`, and inventing a `geodata.*` rule here would be a
// second source of truth for when a place is visible. So nothing is hard-coded — a place
// accepted from a proposal arrives `draft`, exactly like a place an administrator writes by
// hand, and publishing is the one operation that publishes.
//!
//! ## Withdrawal is a decision, not a deletion
//
// A withdrawn proposal keeps its row and its time. The review queue's history is what makes a
// reviewer's decision auditable: "this was withdrawn before I saw it" and "this was never
// here" are different answers to a participant's question.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::problem::{Problem, ProblemType};
use crate::processing::inspect_geometry;

/// What a participant sends.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalCreate {
    /// `new_entity` or `correction`.
    pub kind: String,
    /// The entity a correction corrects.
    pub entity_id: Option<Uuid>,
    /// The programme a new place belongs to.
    pub programme_id: Option<Uuid>,
    /// The name a new place carries, or a corrected name.
    pub name: Option<String>,
    /// The geometry a new place carries, or a corrected shape.
    pub geometry: Option<Value>,
    /// Why. Required, and at least ten characters.
    pub note: String,
}

/// A proposal as a list shows it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    /// The proposal.
    pub id: Uuid,
    /// `new_entity` or `correction`.
    pub kind: String,
    /// The entity a correction corrects.
    pub entity_id: Option<Uuid>,
    /// Its name, for the reviewer's benefit.
    pub entity_name: Option<String>,
    /// The programme a new place belongs to.
    pub programme_id: Option<Uuid>,
    /// `open`, `approved`, `rejected` or `withdrawn`.
    pub status: String,
    /// The submitter. Present only in the administrator view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submitted_by: Option<Uuid>,
    /// When it was submitted.
    pub created_at: DateTime<Utc>,
    /// When it was decided.
    pub decided_at: Option<DateTime<Utc>>,
    /// The note that came with the decision.
    pub decision_note: Option<String>,
}

/// One proposal with the evidence it carries.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalDetail {
    /// The list row.
    #[serde(flatten)]
    pub proposal: Proposal,
    /// Why it was submitted.
    pub note: String,
    /// Its geometry, when it carries one.
    pub geometry: Option<Value>,
    /// The name it proposes, when it proposes one.
    pub name: Option<String>,
}

/// What an administrator decides.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    /// Why. Optional on approval, required on rejection by the contract.
    pub note: Option<String>,
}

/// The columns every read shares, so the three list queries cannot drift apart.
const ROW_COLUMNS: &str = "p.id, p.kind, p.entity_id, e.name AS entity_name, p.programme_id,
     p.status, p.submitted_by, p.created_at, p.decided_at, p.decision_note";

/// Submits a proposal, validating it against the catalogue and the programme.
pub async fn submit(
    pool: &PgPool,
    catalogue: &crate::catalogue::Catalogue,
    programmes: &crate::programmes::Programmes,
    submitted_by: Uuid,
    body: ProposalCreate,
) -> Result<ProposalDetail, Problem> {
    let note = body.note.trim().to_string();
    if note.chars().count() < 10 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "A proposal needs a note of at least ten characters: it is the evidence a reviewer \
             decides on, and \"fix\" is not a note.",
        ));
    }
    if note.chars().count() > 2000 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "The note is longer than 2000 characters.",
        ));
    }

    match body.kind.as_str() {
        "correction" => submit_correction(pool, submitted_by, body, note).await,
        "new_entity" => submit_place(pool, catalogue, programmes, submitted_by, body, note).await,
        other => Err(Problem::new(
            ProblemType::ValidationFailed,
            format!("`{other}` is not a proposal kind; it is `new_entity` or `correction`."),
        )),
    }
}

async fn submit_correction(
    pool: &PgPool,
    submitted_by: Uuid,
    body: ProposalCreate,
    note: String,
) -> Result<ProposalDetail, Problem> {
    let entity_id = body.entity_id.ok_or_else(|| {
        Problem::new(
            ProblemType::ValidationFailed,
            "A correction names the entity it corrects in `entityId`.",
        )
    })?;
    if body.name.is_none() && body.geometry.is_none() {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "A correction has to correct something: send a `geometry`, a `name`, or both.",
        ));
    }

    // The entity has to exist and be visible to correct it. A `retired` entity is history and
    // is not corrected through a proposal; that is an administrator's restore, which A18 owns.
    let exists: Option<String> = sqlx::query_scalar("SELECT status FROM entity WHERE id = $1")
        .bind(entity_id)
        .fetch_optional(pool)
        .await
        .map_err(internal)?;
    let status = exists.ok_or_else(|| {
        // The same answer for "no such entity" and "not yours to see": a participant cannot
        // enumerate the catalogue through this endpoint's errors.
        Problem::new(ProblemType::NotFound, "No entity with that id.")
    })?;
    if status == "retired" {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "That entity is retired. Propose the place again as a new entity instead.",
        ));
    }

    let geometry = match body.geometry {
        Some(geometry) => Some(validate_geometry(pool, &geometry, &[]).await?),
        None => None,
    };
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| name.len() >= 2);

    insert_proposal(
        pool,
        submitted_by,
        "correction",
        Some(entity_id),
        None,
        name,
        geometry,
        &note,
    )
    .await
}

async fn submit_place(
    pool: &PgPool,
    catalogue: &crate::catalogue::Catalogue,
    programmes: &crate::programmes::Programmes,
    submitted_by: Uuid,
    body: ProposalCreate,
    note: String,
) -> Result<ProposalDetail, Problem> {
    let programme_id = body.programme_id.ok_or_else(|| {
        Problem::new(
            ProblemType::ValidationFailed,
            "A new place names the programme it belongs to in `programmeId`.",
        )
    })?;
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| name.chars().count() >= 2)
        .ok_or_else(|| {
            Problem::new(
                ProblemType::ValidationFailed,
                "A new place needs a `name` of at least two characters.",
            )
        })?
        .to_string();
    let geometry = body.geometry.ok_or_else(|| {
        Problem::new(
            ProblemType::ValidationFailed,
            "A new place needs a `geometry`: a place with no shape cannot be activated at.",
        )
    })?;

    // The programme has to be one the catalogue knows, and its default type decides what kind
    // of place this is — a participant is not asked to classify, and an unknown programme is a
    // proposal no reviewer could accept.
    let programme = programmes.detail(programme_id).await.map_err(|error| {
        tracing::warn!(%error, "reading a programme for a proposal");
        Problem::new(
            ProblemType::Unavailable,
            "The programme catalogue is not reachable, so the proposal cannot be validated now.",
        )
    })?;
    let Some(entity_type) = programme.default_entity_type.clone() else {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "That programme accepts no entity type yet, so a place cannot be proposed for it.",
        ));
    };
    let allowed = programme.geometry_policy(&entity_type);
    // The catalogue's default applies when the programme does not narrow it, exactly as it
    // does for an import: a category with no policy accepts anything.
    let allowed = if allowed.is_empty() {
        catalogue
            .allowed_geometry(&entity_type)
            .await
            .unwrap_or_default()
    } else {
        allowed
    };

    let geometry = validate_geometry(pool, &geometry, &allowed).await?;
    insert_proposal(
        pool,
        submitted_by,
        "new_entity",
        None,
        Some(programme_id),
        Some(&name),
        Some(geometry),
        &note,
    )
    .await
}

/// Validates one geometry, returning the repaired GeoJSON.
async fn validate_geometry(
    pool: &PgPool,
    geometry: &Value,
    allowed: &[String],
) -> Result<Value, Problem> {
    match inspect_geometry(pool, geometry, allowed).await {
        Ok(verdict) => Ok(verdict.geometry),
        Err(refusal) => Err(Problem::new(
            ProblemType::ValidationFailed,
            format!("{}: {}", refusal.code, refusal.message),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_proposal(
    pool: &PgPool,
    submitted_by: Uuid,
    kind: &str,
    entity_id: Option<Uuid>,
    programme_id: Option<Uuid>,
    name: Option<&str>,
    geometry: Option<Value>,
    note: &str,
) -> Result<ProposalDetail, Problem> {
    let id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO proposal
             (id, submitted_by, kind, entity_id, programme_id, name, geom, note)
         VALUES ($1, $2, $3, $4, $5, $6,
                 ST_SetSRID(ST_GeomFromGeoJSON($7::text), 4326), $8)",
    )
    .bind(id)
    .bind(submitted_by)
    .bind(kind)
    .bind(entity_id)
    .bind(programme_id)
    .bind(name)
    .bind(geometry.as_ref().map(Value::to_string).as_deref())
    .bind(note)
    .execute(pool)
    .await;

    match inserted {
        Ok(_) => {}
        Err(error) if is_unique_violation(&error) => {
            return Err(Problem::new(
                ProblemType::Conflict,
                "You already have a proposal open for that place. Withdraw it, or wait for the \
                 reviewer's decision, before submitting another.",
            ))
        }
        Err(error) => return Err(internal(error)),
    }

    read_detail(pool, id)
        .await?
        .ok_or_else(|| Problem::new(ProblemType::Internal, "The proposal was not stored."))
}

/// One proposal, whoever it belongs to. Callers decide what to do with `submitted_by`.
pub async fn read_detail(pool: &PgPool, id: Uuid) -> Result<Option<ProposalDetail>, Problem> {
    let row = sqlx::query_as::<_, Row>(&format!(
        "SELECT {ROW_COLUMNS}, p.note,
                    ST_AsGeoJSON(p.geom)::text AS geometry, p.name
               FROM proposal p LEFT JOIN entity e ON e.id = p.entity_id
              WHERE p.id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?;

    Ok(row.map(Row::into_detail))
}

/// A participant's own proposals, newest first.
pub async fn list_for_participant(
    pool: &PgPool,
    submitted_by: Uuid,
    status: Option<&str>,
    after: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<Vec<Proposal>, Problem> {
    let rows = sqlx::query_as::<_, Row>(&format!(
        "SELECT {ROW_COLUMNS}, NULL::text AS note, NULL::text AS geometry, p.name
               FROM proposal p LEFT JOIN entity e ON e.id = p.entity_id
              WHERE p.submitted_by = $1
                AND ($2::text IS NULL OR p.status = $2)
                AND ($3::timestamptz IS NULL OR (p.created_at, p.id) < ($3, $4))
              ORDER BY p.created_at DESC, p.id DESC
              LIMIT $5"
    ))
    .bind(submitted_by)
    .bind(status)
    .bind(after.map(|(at, _)| at))
    .bind(after.map(|(_, id)| id))
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(internal)?;
    Ok(rows.into_iter().map(Row::into_proposal).collect())
}

/// The review queue: every proposal, oldest first so nothing is forgotten.
pub async fn list_queue(
    pool: &PgPool,
    status: Option<&str>,
    programme_id: Option<Uuid>,
    after: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<Vec<Proposal>, Problem> {
    let rows = sqlx::query_as::<_, Row>(&format!(
        "SELECT {ROW_COLUMNS}, NULL::text AS note, NULL::text AS geometry, p.name
               FROM proposal p LEFT JOIN entity e ON e.id = p.entity_id
              WHERE ($1::text IS NULL OR p.status = $1)
                AND ($2::uuid IS NULL OR p.programme_id = $2)
                AND ($3::timestamptz IS NULL OR (p.created_at, p.id) > ($3, $4))
              ORDER BY p.created_at, p.id
              LIMIT $5"
    ))
    .bind(status)
    .bind(programme_id)
    .bind(after.map(|(at, _)| at))
    .bind(after.map(|(_, id)| id))
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(internal)?;
    Ok(rows.into_iter().map(Row::into_proposal).collect())
}

/// Withdraws one of the caller's own proposals, while it is `open`.
pub async fn withdraw(pool: &PgPool, submitted_by: Uuid, id: Uuid) -> Result<Proposal, Problem> {
    let updated = sqlx::query(
        "UPDATE proposal SET status = 'withdrawn', decided_at = now(), updated_at = now()
          WHERE id = $1 AND submitted_by = $2 AND status = 'open'",
    )
    .bind(id)
    .bind(submitted_by)
    .execute(pool)
    .await
    .map_err(internal)?;

    if updated.rows_affected() == 0 {
        // Three facts, and the caller is told only the one it is entitled to. Whether a
        // proposal exists and belongs to somebody else is not this participant's business, so
        // "no such proposal" and "not yours" are the same answer; a decided proposal is a
        // conflict, because the participant may know about that one — it is their own.
        let state: Option<(Uuid, String)> =
            sqlx::query_as("SELECT submitted_by, status FROM proposal WHERE id = $1")
                .bind(id)
                .fetch_optional(pool)
                .await
                .map_err(internal)?;
        return match state {
            Some((owner, status)) if owner == submitted_by => Err(Problem::new(
                ProblemType::Conflict,
                format!(
                    "That proposal is {status}, and only an open proposal can be withdrawn. A \
                     decided proposal is history."
                ),
            )),
            _ => Err(Problem::new(ProblemType::NotFound, "No such proposal.")),
        };
    }

    read_detail(pool, id)
        .await?
        .map(|detail| detail.proposal)
        .ok_or_else(|| Problem::new(ProblemType::Internal, "The proposal disappeared."))
}

/// Approves a proposal and applies it, in one transaction.
pub async fn approve(
    pool: &PgPool,
    programmes: &crate::programmes::Programmes,
    id: Uuid,
    decider: Uuid,
    note: Option<&str>,
) -> Result<Proposal, Problem> {
    decide(
        pool,
        Some(programmes),
        id,
        decider,
        Verdict::Approved(note.map(str::to_string)),
    )
    .await
}

/// Rejects a proposal. Nothing in `entity` changes.
pub async fn reject(
    pool: &PgPool,
    id: Uuid,
    decider: Uuid,
    note: Option<&str>,
) -> Result<Proposal, Problem> {
    let note = note.map(str::trim).filter(|text| !text.is_empty());
    if note.is_none() {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "A rejection needs a note: the participant is told why, and \"no\" is not a reason.",
        ));
    }
    // No programmes handle: a rejection reads nothing and applies nothing.
    decide(
        pool,
        None,
        id,
        decider,
        Verdict::Rejected(note.map(str::to_string)),
    )
    .await
}

/// A decision, as the two entry points express it.
enum Verdict {
    Approved(Option<String>),
    Rejected(Option<String>),
}

async fn decide(
    pool: &PgPool,
    programmes: Option<&crate::programmes::Programmes>,
    id: Uuid,
    decider: Uuid,
    decision: Verdict,
) -> Result<Proposal, Problem> {
    let mut transaction = pool.begin().await.map_err(internal)?;

    // `FOR UPDATE` is the lock that makes the decision once-only: two reviewers clicking
    // "approve" at the same moment means one applies the change and one gets a `409`.
    let row = sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<Uuid>,
            Option<Uuid>,
            Option<String>,
            Option<String>,
        ),
    >(
        "SELECT kind, status, entity_id, programme_id, name, ST_AsGeoJSON(geom)::text
           FROM proposal WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No proposal with that id."))?;

    let (kind, status, entity_id, programme_id, name, geometry) = row;
    if status != "open" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!("That proposal is already {status}."),
        ));
    }

    let (new_status, note) = match &decision {
        Verdict::Approved(note) => ("approved", note.clone()),
        Verdict::Rejected(note) => ("rejected", note.clone()),
    };

    if matches!(decision, Verdict::Approved(_)) {
        match kind.as_str() {
            "correction" => {
                let entity_id = entity_id.ok_or_else(|| {
                    Problem::new(ProblemType::Internal, "A correction with no entity.")
                })?;
                apply_correction(
                    &mut transaction,
                    entity_id,
                    name.as_deref(),
                    geometry.as_deref(),
                    id,
                    decider,
                )
                .await?;
            }
            "new_entity" => {
                let programme_id = programme_id.ok_or_else(|| {
                    Problem::new(ProblemType::Internal, "A new place with no programme.")
                })?;
                let Some(programmes) = programmes else {
                    return Err(Problem::new(
                        ProblemType::Internal,
                        "Approving a new place needs the programme catalogue.",
                    ));
                };
                let programme = programmes.detail(programme_id).await.map_err(|error| {
                    tracing::warn!(%error, "reading a programme while approving a proposal");
                    Problem::new(
                        ProblemType::Unavailable,
                        "The programme catalogue is not reachable, so the proposal cannot be \
                         applied now. Nothing was decided; retry.",
                    )
                })?;
                let entity_type = programme.default_entity_type.ok_or_else(|| {
                    Problem::new(
                        ProblemType::Conflict,
                        "That programme accepts no entity type, so the place cannot be created.",
                    )
                })?;
                create_entity_from_proposal(
                    &mut transaction,
                    id,
                    programme_id,
                    &entity_type,
                    name.as_deref().unwrap_or_default(),
                    geometry.as_deref(),
                )
                .await?;
            }
            other => {
                return Err(Problem::new(
                    ProblemType::Internal,
                    format!("A proposal of kind `{other}` cannot be approved."),
                ))
            }
        }
    }

    sqlx::query(
        "UPDATE proposal
            SET status = $2, decided_by = $3, decided_at = now(), decision_note = $4,
                updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .bind(new_status)
    .bind(decider)
    .bind(note.as_deref())
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    transaction.commit().await.map_err(internal)?;
    read_detail(pool, id)
        .await?
        .map(|detail| detail.proposal)
        .ok_or_else(|| Problem::new(ProblemType::Internal, "The proposal disappeared."))
}

/// Applies a correction to the entity: name, geometry, or both.
async fn apply_correction(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    entity_id: Uuid,
    name: Option<&str>,
    geometry: Option<&str>,
    proposal_id: Uuid,
    decider: Uuid,
) -> Result<(), Problem> {
    // One statement, so the entity cannot be half-corrected. `revision + 1` is the optimistic
    // concurrency the console reads: a correction is a change like any other, and an editor
    // holding the old revision must be told to re-read.
    let updated = sqlx::query(
        "UPDATE entity
            SET name = COALESCE($2, name),
                geom = COALESCE(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326), geom),
                centroid = COALESCE(ST_Centroid(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)), centroid),
                bbox = COALESCE(ST_MakeEnvelope(
                           ST_XMin(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)),
                           ST_YMin(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)),
                           ST_XMax(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)),
                           ST_YMax(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)), 4326), bbox),
                revision = revision + 1,
                updated_at = now()
          WHERE id = $1",
    )
    .bind(entity_id)
    .bind(name)
    .bind(geometry)
    .execute(&mut **transaction)
    .await
    .map_err(internal)?;

    if updated.rows_affected() == 0 {
        return Err(Problem::new(
            ProblemType::Conflict,
            "The entity this corrects no longer exists.",
        ));
    }

    sqlx::query(
        "INSERT INTO entity_review (id, entity_id, reviewer_id, decision, notes)
         VALUES ($1, $2, $3, 'approve', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(entity_id)
    .bind(decider)
    .bind(format!("Applied proposal {proposal_id}"))
    .execute(&mut **transaction)
    .await
    .map_err(internal)?;

    Ok(())
}

/// Creates the entity a proposal describes, in `draft`, with provenance naming the proposal.
async fn create_entity_from_proposal(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    proposal_id: Uuid,
    programme_id: Uuid,
    entity_type: &str,
    name: &str,
    geometry: Option<&str>,
) -> Result<Uuid, Problem> {
    let geometry = geometry
        .ok_or_else(|| Problem::new(ProblemType::Conflict, "That proposal carries no geometry."))?;

    let entity_id = Uuid::new_v4();
    // A slug that cannot collide: the name, plus six hex characters of the proposal id. The
    // same rule the importer uses for its candidates, for the same reason — two places called
    // "Pico Naranco" are two places.
    let slug = format!(
        "{}-{}",
        slug_of(name),
        &proposal_id.simple().to_string()[..6]
    );

    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status,
                             geom, centroid, bbox)
         VALUES ($1, $2, $3, $4, $5, 'draft',
                 ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326),
                 ST_Centroid(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                 ST_MakeEnvelope(
                     ST_XMin(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                     ST_YMin(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                     ST_XMax(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                     ST_YMax(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)), 4326))",
    )
    .bind(entity_id)
    .bind(programme_id)
    .bind(entity_type)
    .bind(name)
    .bind(&slug)
    .bind(geometry)
    .execute(&mut **transaction)
    .await
    .map_err(internal)?;

    sqlx::query(
        "INSERT INTO entity_category (entity_id, category_code, is_primary)
         VALUES ($1, $2, true) ON CONFLICT DO NOTHING",
    )
    .bind(entity_id)
    .bind(entity_type)
    .execute(&mut **transaction)
    .await
    .map_err(internal)?;

    // The attribution: this place came from a participant's proposal, and the row names it.
    sqlx::query(
        "INSERT INTO entity_provenance (id, entity_id, kind, proposal_id, confidence)
         VALUES ($1, $2, 'proposal', $3, 1.0)",
    )
    .bind(Uuid::new_v4())
    .bind(entity_id)
    .bind(proposal_id)
    .execute(&mut **transaction)
    .await
    .map_err(internal)?;

    Ok(entity_id)
}

/// A name to a slug: lowercase, accents folded, runs of non-alphanumerics to one hyphen.
///
/// Shared with the authoring path: two rules for one thing would eventually produce two
/// spellings of one place.
#[must_use]
pub fn slug_of(name: &str) -> String {
    let folded: String = name
        .chars()
        .map(|character| match character {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            other => other,
        })
        .flat_map(char::to_lowercase)
        .collect();

    let mut slug = String::with_capacity(folded.len());
    let mut last_was_dash = true;
    for character in folded.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
            last_was_dash = false;
        } else if !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "place".to_string()
    } else {
        slug
    }
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(database) if database.code().as_deref() == Some("23505"))
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "a proposal operation failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

/// The nine columns every proposal query selects, plus the evidence two of them add.
type Row = (
    Uuid,
    String,
    Option<Uuid>,
    Option<String>,
    Option<Uuid>,
    String,
    Option<Uuid>,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
    Option<String>,
    Option<String>, // note
    Option<String>, // geometry, as GeoJSON text
    Option<String>, // name
);

trait RowExt {
    fn into_proposal(self) -> Proposal;
    fn into_detail(self) -> ProposalDetail;
}

impl RowExt for Row {
    fn into_proposal(self) -> Proposal {
        let (
            id,
            kind,
            entity_id,
            entity_name,
            programme_id,
            status,
            submitted_by,
            created_at,
            decided_at,
            decision_note,
            _,
            _,
            _,
        ) = self;
        Proposal {
            id,
            kind,
            entity_id,
            entity_name,
            programme_id,
            status,
            submitted_by,
            created_at,
            decided_at,
            decision_note,
        }
    }

    fn into_detail(self) -> ProposalDetail {
        let (_, _, _, _, _, _, _, _, _, _, note, geometry, name) = self.clone();
        ProposalDetail {
            proposal: self.into_proposal(),
            note: note.unwrap_or_default(),
            geometry: geometry.and_then(|text| serde_json::from_str(&text).ok()),
            name,
        }
    }
}

/// The JSON an administrator's decision returns, for the audit row.
#[must_use]
pub fn decision_payload(proposal: &Proposal, decider: Uuid) -> Value {
    json!({
        "actorId": decider,
        "proposalId": proposal.id,
        "kind": proposal.kind,
        "status": proposal.status,
        "entityId": proposal.entity_id,
        "programmeId": proposal.programme_id,
    })
}
