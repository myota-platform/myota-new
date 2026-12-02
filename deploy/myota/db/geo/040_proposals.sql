-- Participant proposals, and a provenance row that can say where a place came from (A17).
--
-- ## Why a table the baseline did not have
--
-- A17's brief says proposals are "a table, a state machine in the schema, and no API at
-- all". The state machine was there — `entity.status` includes `in_review`, and
-- `entity_review` records decisions — but the **table was not**: there was no `proposal`
-- anywhere in `010_baseline.sql`. So this file creates it rather than serving it.
--
-- That is worth stating plainly because it changes what the chunk was: not "add routes to an
-- existing table" but "add the table the design described and the routes with it". The
-- baseline carries the same `CREATE TABLE` at the end, so a fresh database and a migrated one
-- hold the same schema; this file exists for the databases that were created before today.
--
-- ## Why provenance changes at the same time
--
-- `entity_provenance` could only describe an import: `snapshot_id` was `NOT NULL` and the
-- primary key was `(entity_id, snapshot_id, source_feature_id)`. A place that arrives from a
-- proposal, or one an administrator writes by hand (A18), read the bytes of no file, so
-- naming a snapshot for it would be a lie about which source was read — the exact attribution
-- the table exists to make true. Hence:
--
--   kind        `import` (default, every existing row), `proposal`, or `manual`
--   snapshot_id nullable, required only when `kind = 'import'`
--   proposal_id nullable, required only when `kind = 'proposal'`
--   id          a surrogate key, because a primary key cannot contain NULLs
--
-- and two partial unique indexes restore what the old key guaranteed: one import row per
-- (entity, snapshot, feature), and one provenance row per (entity, proposal).

-- ───────────────────────────────────────────────────────────────────────────────
-- proposal
-- ───────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS proposal (
    id            uuid        PRIMARY KEY,
    -- → ext:core. The participant who submitted it. No foreign key crosses the database.
    submitted_by  uuid        NOT NULL,
    kind          text        NOT NULL,
    status        text        NOT NULL DEFAULT 'open',
    -- A correction names the entity it corrects; a new place names the programme it belongs to
    -- and the name it should carry. Each is required exactly when its kind says so, which is
    -- what the two CHECKs below pin down: a correction with no entity and a new place with no
    -- programme are both rows nobody can decide.
    entity_id     uuid        REFERENCES entity (id) ON DELETE SET NULL,
    programme_id  uuid,
    name          text,
    -- WGS 84, like every other geometry here. A proposal that arrives in another SRID is
    -- refused at the API, not stored and reprojected later.
    geom          geometry(Geometry, 4326),
    -- Why. Required, with a floor of ten characters at the API: "fix" is not a note a reviewer
    -- can decide on.
    note          text        NOT NULL,
    -- → ext:core. Set with the decision, in the same transaction as its effect.
    decided_by    uuid,
    decided_at    timestamptz,
    decision_note text,
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT proposal_kind_known CHECK (kind IN ('new_entity', 'correction')),
    -- `withdrawn` is a decision the participant made, not an absence of one: the review queue's
    -- history is what makes a reviewer's decision auditable, so a withdrawal keeps its row.
    CONSTRAINT proposal_status_known CHECK (status IN ('open', 'approved', 'rejected', 'withdrawn')),
    CONSTRAINT proposal_correction_names_entity
        CHECK ((kind = 'correction') = (entity_id IS NOT NULL)),
    CONSTRAINT proposal_new_entity_names_programme
        CHECK ((kind = 'new_entity') = (programme_id IS NOT NULL)),
    CONSTRAINT proposal_new_entity_carries_a_place
        CHECK (kind <> 'new_entity' OR (name IS NOT NULL AND geom IS NOT NULL)),
    -- A decided proposal has a decision and a decider; an open one has neither. This is the
    -- state machine, expressed where it cannot be bypassed.
    CONSTRAINT proposal_decision_complete CHECK (
        CASE status
            WHEN 'open' THEN decided_at IS NULL AND decided_by IS NULL
            WHEN 'withdrawn' THEN decided_at IS NOT NULL AND decided_by IS NULL
            ELSE decided_at IS NOT NULL AND decided_by IS NOT NULL
        END
    )
);

-- The review queue: open proposals, oldest first, and nothing else in the index.
CREATE INDEX IF NOT EXISTS proposal_queue ON proposal (created_at) WHERE status = 'open';
CREATE INDEX IF NOT EXISTS proposal_submitter ON proposal (submitted_by, created_at DESC);
CREATE INDEX IF NOT EXISTS proposal_programme ON proposal (programme_id, created_at DESC);
-- At most one open proposal per participant per entity. Without it a participant can fill the
-- queue with the same correction twelve times, and a reviewer cannot tell duplicates from a
-- second opinion.
CREATE UNIQUE INDEX IF NOT EXISTS proposal_one_open_correction
    ON proposal (submitted_by, entity_id) WHERE status = 'open' AND kind = 'correction';
CREATE UNIQUE INDEX IF NOT EXISTS proposal_one_open_place
    ON proposal (submitted_by, programme_id, lower(name)) WHERE status = 'open' AND kind = 'new_entity';

-- ───────────────────────────────────────────────────────────────────────────────
-- entity_provenance: where a place came from, not only which file it came from
-- ───────────────────────────────────────────────────────────────────────────────

ALTER TABLE entity_provenance
    ADD COLUMN IF NOT EXISTS id uuid;
ALTER TABLE entity_provenance
    ADD COLUMN IF NOT EXISTS kind text NOT NULL DEFAULT 'import';
ALTER TABLE entity_provenance
    ADD COLUMN IF NOT EXISTS proposal_id uuid REFERENCES proposal (id) ON DELETE SET NULL;

-- Every existing row is an import row. `setval`-free backfill: the column is `DEFAULT gen_random_uuid()`
-- in spirit, but the extension is not guaranteed here, so the ids come from the rows themselves.
UPDATE entity_provenance SET id = gen_random_uuid() WHERE id IS NULL;

ALTER TABLE entity_provenance ALTER COLUMN id SET NOT NULL;

-- The primary key moves from the three columns to the surrogate, because a key cannot hold a
-- NULL and a proposal row has no snapshot. **Before** the two columns stop being `NOT NULL`:
-- Postgres refuses to drop `NOT NULL` from a column that is part of a key, and doing these in
-- the other order fails on every database that has the old key — which is the interesting case.
-- Guarded on `pg_constraint` so the second application of this file is a no-op; the runner
-- applies every file twice.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'entity_provenance_pkey'
           AND conrelid = 'entity_provenance'::regclass
    ) THEN
        ALTER TABLE entity_provenance DROP CONSTRAINT entity_provenance_pkey;
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'entity_provenance_id_key'
           AND conrelid = 'entity_provenance'::regclass
    ) THEN
        ALTER TABLE entity_provenance ADD CONSTRAINT entity_provenance_id_key PRIMARY KEY (id);
    END IF;
END $$;

ALTER TABLE entity_provenance ALTER COLUMN snapshot_id DROP NOT NULL;
ALTER TABLE entity_provenance ALTER COLUMN source_feature_id DROP NOT NULL;

-- What the old key guaranteed, restored where it still applies.
CREATE UNIQUE INDEX IF NOT EXISTS entity_provenance_import_once
    ON entity_provenance (entity_id, snapshot_id, source_feature_id)
    WHERE snapshot_id IS NOT NULL AND source_feature_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS entity_provenance_proposal_once
    ON entity_provenance (entity_id, proposal_id) WHERE proposal_id IS NOT NULL;

ALTER TABLE entity_provenance
    DROP CONSTRAINT IF EXISTS entity_provenance_kind_known;
ALTER TABLE entity_provenance
    ADD CONSTRAINT entity_provenance_kind_known
    CHECK (kind IN ('import', 'proposal', 'manual'));

ALTER TABLE entity_provenance
    DROP CONSTRAINT IF EXISTS entity_provenance_kind_matches_its_columns;
ALTER TABLE entity_provenance
    ADD CONSTRAINT entity_provenance_kind_matches_its_columns CHECK (
        (kind = 'import' AND snapshot_id IS NOT NULL AND source_feature_id IS NOT NULL
            AND proposal_id IS NULL)
        OR (kind = 'proposal' AND proposal_id IS NOT NULL)
        OR (kind = 'manual' AND snapshot_id IS NULL AND proposal_id IS NULL)
    );

CREATE INDEX IF NOT EXISTS entity_provenance_proposal ON entity_provenance (proposal_id)
    WHERE proposal_id IS NOT NULL;
