-- Baseline schema for `myota_core`. Owned by `core`; no other service reads it.
--
-- Derived from docs/architecture/data-model.md, section "`myota_core` — owned by
-- `core`". `tools/check_db_schema.py` asserts that every table the document names for
-- this database appears here, so the two cannot drift silently.
--
-- Applied by the migration Job, not by a replica at startup (AGENTS.md rule 12). The
-- runner applies each migration once and records it, and every statement here is
-- `IF NOT EXISTS`, so re-applying changes nothing even if the ledger were lost.
--
-- Identity, authorisation, programme configuration, and the notification ledger.

-- citext, because an email address is one address regardless of case and a unique
-- index over `text` would let `Ana@example.org` and `ana@example.org` both register.
CREATE EXTENSION IF NOT EXISTS citext;

-- ───────────────────────────────────────────────────────────────────────────────
-- Accounts and credentials
-- ───────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS account (
    -- Supplied by the application, not by a default. A default would make it easy to
    -- insert a row whose id the caller never learned, which for an account means a row
    -- nobody can log in to. Seed and test data may use gen_random_uuid().
    id                uuid        PRIMARY KEY,
    display_name      text        NOT NULL,
    email             citext      NOT NULL,
    participation_type text       NOT NULL,
    status            text        NOT NULL DEFAULT 'pending',
    email_verified    boolean     NOT NULL DEFAULT false,
    -- Monotonic registration order, for a stable "newest first" listing that does not
    -- depend on a timestamp two requests could share.
    insertion_order   bigint      GENERATED ALWAYS AS IDENTITY,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    -- A closed account is kept: its activations are somebody's history.
    closed_at         timestamptz,
    CONSTRAINT account_participation_type_known CHECK (participation_type IN ('OPERATOR', 'SWL')),
    CONSTRAINT account_status_known CHECK (status IN ('pending', 'active', 'closed')),
    CONSTRAINT account_email_is_lowercase CHECK (email = lower(email::text)::citext)
);

-- One account per address. `citext` makes the comparison case-insensitive, which is
-- what a person expects when they type their address with a different capitalisation.
CREATE UNIQUE INDEX IF NOT EXISTS account_email_key ON account (email);
CREATE INDEX IF NOT EXISTS account_insertion_order ON account (insertion_order DESC);
-- The sweeper looks for pending accounts older than seven days.
CREATE INDEX IF NOT EXISTS account_pending ON account (created_at) WHERE status = 'pending';

CREATE TABLE IF NOT EXISTS account_credential (
    account_id         uuid        PRIMARY KEY REFERENCES account (id) ON DELETE CASCADE,
    password_hash      text,
    password_changed_at timestamptz,
    failed_attempts    integer     NOT NULL DEFAULT 0,
    locked_until       timestamptz,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    -- Credential-less accounts exist (an admin provisioned by another admin, an account
    -- that only signs in with a passkey). A hash without a timestamp or vice versa is a
    -- bug: it means one half of the change was lost.
    CONSTRAINT account_credential_pair CHECK (
        (password_hash IS NULL) = (password_changed_at IS NULL))
);

CREATE TABLE IF NOT EXISTS account_mfa (
    account_id   uuid        NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    method       text        NOT NULL,
    -- A reference into the secret store, never the secret itself: this table is read by
    -- an admin console and backed up, and a TOTP seed in either is a second factor that
    -- is no longer a factor.
    secret_ref   text,
    confirmed_at timestamptz,
    last_used_at timestamptz,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, method),
    -- `webauthn` is storable and not creatable: the table can represent a passkey row and
    -- no code path writes one, because the factor is not implemented (ADR-0023). Narrowing
    -- this constraint would only narrow *new* databases — an existing one keeps the
    -- constraint it was created with — so the API is the gate and this comment is the
    -- record.
    CONSTRAINT account_mfa_method_known CHECK (method IN ('totp', 'webauthn')),
    CONSTRAINT account_mfa_confirmed_has_secret CHECK (confirmed_at IS NULL OR secret_ref IS NOT NULL)
);

-- append-only: a recovery code is consumed, never edited. `used_at` records the
-- consumption; the row itself does not change.
CREATE TABLE IF NOT EXISTS account_recovery_code (
    id         uuid        PRIMARY KEY,
    account_id uuid        NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    code_hash  text        NOT NULL,
    used_at    timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS account_recovery_code_account ON account_recovery_code (account_id) WHERE used_at IS NULL;

-- One table for all four email flows: verification, password reset, address change.
-- Four tables would be four copies of the same token logic.
CREATE TABLE IF NOT EXISTS verification_token (
    -- The hash is the key: the raw token is never stored, so a database read cannot be
    -- turned into an account takeover.
    token_hash text        PRIMARY KEY,
    account_id uuid        NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    purpose    text        NOT NULL,
    -- The address the token was issued for. Re-checked on use, so a token cannot be
    -- applied to an address that changed after it was sent.
    email      citext      NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at    timestamptz,
    issued_ip  inet,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT verification_token_purpose_known CHECK (purpose IN ('verify_email', 'reset_password', 'change_email'))
);

CREATE INDEX IF NOT EXISTS verification_token_account_purpose ON verification_token (account_id, purpose);

CREATE TABLE IF NOT EXISTS auth_session (
    id                 uuid        PRIMARY KEY,
    account_id         uuid        NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    -- The column that keeps the two logins separate: a participant session is not an
    -- administrator session, and the gateway refuses it on /v1/admin/**.
    audience           text        NOT NULL,
    refresh_token_hash text        NOT NULL,
    access_jti         uuid        NOT NULL,
    expires_at         timestamptz NOT NULL,
    -- Idle and absolute expiry are different limits; the absolute one bounds a leaked
    -- refresh token even if it is used regularly.
    absolute_expires_at timestamptz NOT NULL,
    revoked_at         timestamptz,
    user_agent         text,
    remote_addr        inet,
    last_seen_at       timestamptz NOT NULL DEFAULT now(),
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT auth_session_audience_known CHECK (audience IN ('participant', 'admin'))
);

CREATE UNIQUE INDEX IF NOT EXISTS auth_session_refresh_hash ON auth_session (refresh_token_hash);
CREATE INDEX IF NOT EXISTS auth_session_account_open
    ON auth_session (account_id) WHERE revoked_at IS NULL;

-- append-only: a revocation is a fact with a time. There is nothing to update.
CREATE TABLE IF NOT EXISTS auth_revocation (
    jti        uuid        PRIMARY KEY,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- Expiry drives the cleanup; a denylist that grows forever is a leak.
CREATE INDEX IF NOT EXISTS auth_revocation_expires ON auth_revocation (expires_at);

-- A second-factor challenge: one row per password verification that still has to be
-- answered. It is a table rather than a signed token because it has to be
-- **single-use under concurrency** — two nodes answering the same challenge must
-- produce one session — and because "how many wrong codes has this challenge seen"
-- is state that has to survive a restart.
CREATE TABLE IF NOT EXISTS mfa_challenge (
    id          uuid        PRIMARY KEY,
    account_id  uuid        NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    -- The flow this challenge belongs to. One value today; the column is what keeps
    -- a future password-reset or re-authentication challenge from being answerable
    -- by a sign-in one.
    purpose     text        NOT NULL DEFAULT 'admin_login',
    -- Wrong codes so far. The challenge is burned at the limit, so a six-digit code
    -- cannot be guessed by repetition inside its five-minute life.
    attempts    integer     NOT NULL DEFAULT 0,
    consumed_at timestamptz,
    expires_at  timestamptz NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT mfa_challenge_purpose_known CHECK (purpose IN ('admin_login'))
);

-- Open challenges only: the answer path looks one up by id and never scans history.
CREATE INDEX IF NOT EXISTS mfa_challenge_open
    ON mfa_challenge (account_id) WHERE consumed_at IS NULL;

-- Per-account lockout. Not the same thing as edge rate limiting: this counter must be
-- global and authoritative, so it lives in the database where every replica sees it.
CREATE TABLE IF NOT EXISTS login_rate_limit (
    key_hash          text        PRIMARY KEY,
    window_started_at timestamptz NOT NULL DEFAULT now(),
    request_count     integer     NOT NULL DEFAULT 0,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);

-- append-only: an audit row. `occurred_at` says when it happened, which is the field a
-- reader asks for; nothing rewrites it.
CREATE TABLE IF NOT EXISTS security_event (
    id         uuid        PRIMARY KEY,
    account_id uuid        REFERENCES account (id) ON DELETE SET NULL,
    event_type text        NOT NULL,
    payload    jsonb       NOT NULL DEFAULT '{}'::jsonb,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS security_event_account ON security_event (account_id, occurred_at DESC);
CREATE INDEX IF NOT EXISTS security_event_type ON security_event (event_type, occurred_at DESC);

-- ───────────────────────────────────────────────────────────────────────────────
-- Callsigns and roles
-- ───────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS callsign (
    id               uuid        PRIMARY KEY,
    account_id       uuid        NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    value            text        NOT NULL,
    lifecycle_status text        NOT NULL DEFAULT 'UNVERIFIED',
    verified_at      timestamptz,
    valid_from       date,
    valid_to         date,
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT callsign_status_known CHECK (lifecycle_status IN ('UNVERIFIED', 'VERIFIED', 'RETIRED'))
);

-- The same callsign twice on one account is a duplicate claim; the same callsign on two
-- accounts is contested and handled by the verification workflow, not by the schema.
CREATE UNIQUE INDEX IF NOT EXISTS callsign_account_value ON callsign (account_id, value);
CREATE INDEX IF NOT EXISTS callsign_value ON callsign (value);
-- The reviewer's queue.
CREATE INDEX IF NOT EXISTS callsign_awaiting_verification
    ON callsign (created_at) WHERE lifecycle_status = 'UNVERIFIED';

CREATE TABLE IF NOT EXISTS callsign_evidence (
    id            uuid        PRIMARY KEY,
    callsign_id   uuid        NOT NULL REFERENCES callsign (id) ON DELETE CASCADE,
    evidence_type text        NOT NULL,
    source        text,
    checksum      text,
    metadata      jsonb       NOT NULL DEFAULT '{}'::jsonb,
    status        text        NOT NULL DEFAULT 'pending',
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT callsign_evidence_status_known CHECK (status IN ('pending', 'accepted', 'rejected'))
);

CREATE INDEX IF NOT EXISTS callsign_evidence_callsign ON callsign_evidence (callsign_id);

CREATE TABLE IF NOT EXISTS account_primary_callsign (
    account_id  uuid        PRIMARY KEY REFERENCES account (id) ON DELETE CASCADE,
    -- UNIQUE: a callsign can be primary for at most one account, which is what makes
    -- "the primary callsign" a well-defined label rather than a claim two rows share.
    callsign_id uuid        NOT NULL UNIQUE REFERENCES callsign (id) ON DELETE CASCADE,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS role_definition (
    role_code    text        PRIMARY KEY,
    display_name text        NOT NULL,
    scopes       text[]      NOT NULL DEFAULT '{}',
    is_system    boolean     NOT NULL DEFAULT false,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS account_role (
    id                uuid        PRIMARY KEY,
    account_id        uuid        NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    role_code         text        NOT NULL REFERENCES role_definition (role_code),
    -- Null means the grant is not scoped to a programme.
    programme_id      uuid,
    -- What this grant confers, when it confers less than the role carries. Empty means no
    -- narrowing and is the common case; a non-empty list can only name scopes the role
    -- already holds, so it shrinks a grant and never invents a permission
    -- (ADR-0024). Same type as `role_definition.scopes`, because they are the same kind
    -- of value and comparing them should not need a cast.
    scopes            text[]      NOT NULL DEFAULT '{}',
    valid_to          timestamptz,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);

-- When this session last proved, with a password and a second factor, that the person
-- holding it is the person who signed in. Freshness is bound to the session rather than to
-- the token: a stolen access token cannot manufacture it.
ALTER TABLE auth_session ADD COLUMN IF NOT EXISTS fresh_until timestamptz;

-- The role catalogue.
--
-- Reference data, not tenant data: the codes and the scopes they carry are the same in
-- every environment, so they live in the schema rather than in a seed step somebody has
-- to remember. `ON CONFLICT DO UPDATE` rather than `DO NOTHING` so a change to a role's
-- scope list in this file takes effect on the next migration run — the catalogue is code.
--
-- Why these five. A role is a bundle of scopes that somebody in the organisation can
-- explain without reading the source:
--
--   platform_admin     everything; the role the first administrator is provisioned with
--   programme_admin    one programme end to end: publish it, import into it, award from it
--   programme_reviewer reviews and resolves geodata; cannot publish
--   support            participant accounts and their callsigns; no authority to grant
--   auditor            reads the audit log; changes nothing
--
-- The vocabulary is `domain.object.action`. Adding a scope means adding it to the role
-- that should carry it *and* to the check that enforces it; a scope no endpoint consults
-- is a name, not a control.
INSERT INTO role_definition (role_code, display_name, scopes, is_system) VALUES
    ('platform_admin', 'Platform administrator', ARRAY[
        'identity.admins.manage',
        'identity.participants.manage',
        'geodata.review',
        'geodata.import',
        'programmes.manage',
        'awards.manage',
        -- A20: the correction queue's scope. Named by the activity contract, and it has to
        -- exist somewhere: a scope a contract asks for and no role carries is a route nobody
        -- can call. Held by the roles that already hold `awards.manage`, because a corrected
        -- contact changes who earned what.
        'activity.review',
        'audit.read'
    ], true),
    ('programme_admin', 'Programme administrator', ARRAY[
        'programmes.manage',
        'geodata.review',
        'geodata.import',
        'awards.manage',
        'activity.review'
    ], true),
    ('programme_reviewer', 'Programme reviewer', ARRAY[
        'geodata.review'
    ], true),
    ('support', 'Participant support', ARRAY[
        'identity.participants.manage'
    ], true),
    ('auditor', 'Auditor', ARRAY[
        'audit.read'
    ], true)
ON CONFLICT (role_code) DO UPDATE
    SET display_name = EXCLUDED.display_name,
        scopes = EXCLUDED.scopes,
        is_system = EXCLUDED.is_system,
        updated_at = now();

-- Open grants only: the authorisation check never looks at expired rows, and a partial
-- index keeps the hot path small as history accumulates.
CREATE INDEX IF NOT EXISTS account_role_open
    ON account_role (account_id) WHERE valid_to IS NULL;
CREATE INDEX IF NOT EXISTS account_role_programme
    ON account_role (programme_id) WHERE valid_to IS NULL;

-- `approver_scope` used to live here: a per-(programme, entity type) list of who may
-- approve. Nothing read it, so it was a table that looked like a control and was not one;
-- migration 020 drops it from databases that already have it, and the narrowing it was
-- reaching for is `account_role.scopes` (ADR-0024).

-- ───────────────────────────────────────────────────────────────────────────────
-- Programmes
-- ───────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS programme (
    id                  uuid        PRIMARY KEY,
    slug                text        NOT NULL UNIQUE,
    name                text        NOT NULL,
    status              text        NOT NULL DEFAULT 'draft',
    default_entity_type text,
    -- Bumped by every change to what a consumer caches about this programme — its
    -- categories and its published policy — and carried on `core.programme.updated.v1`
    -- so a consumer can tell a newer snapshot from a repeat (ADR-0025).
    revision            integer     NOT NULL DEFAULT 1,
    created_at          timestamptz NOT NULL DEFAULT now(),
    updated_at          timestamptz NOT NULL DEFAULT now(),
    published_at        timestamptz,
    archived_at         timestamptz,
    CONSTRAINT programme_status_known CHECK (status IN ('draft', 'active', 'archived')),
    CONSTRAINT programme_revision_positive CHECK (revision > 0)
);

-- The category vocabulary: every code a programme may accept, and the one place a
-- label is defined.
--
-- It exists because a code is a join key across two services: `geodata` validates an
-- entity's `category_code` against the codes a programme accepts, so the set of legal
-- codes has to be knowable rather than implicit in whatever was typed into a programme.
-- Before this table, `summit` could be "Summit" in one programme and "SOTA summit" in
-- another, and nothing noticed; a typo (`sumit`) was simply a second vocabulary word.
--
-- `retired` rather than deleted: existing entities, programmes and awards cite the code,
-- and history has to keep rendering. Retirement stops new use; it does not erase the past.
CREATE TABLE IF NOT EXISTS category (
    code                    text        PRIMARY KEY,
    label                   text        NOT NULL,
    description             text        NOT NULL DEFAULT '',
    -- The geometry this category accepts by default. A programme may narrow or widen it
    -- in its own `programme_entity_type` row — a summit is a point in one programme and an
    -- area in another — so this is a default, not a rule.
    default_geometry_policy jsonb       NOT NULL DEFAULT '{}'::jsonb,
    status                  text        NOT NULL DEFAULT 'active',
    created_at              timestamptz NOT NULL DEFAULT now(),
    updated_at              timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT category_code_shape CHECK (code ~ '^[a-z0-9_]+$'),
    CONSTRAINT category_status_known CHECK (status IN ('active', 'retired'))
);

-- The vocabulary the console offers on a fresh installation, so the first programme can
-- be created without inventing a code. Reference data, like the role catalogue: the codes
-- and labels are the same in every environment, so they live in the schema.
--
-- `ON CONFLICT DO NOTHING`, unlike the role catalogue: an operator who renames `park` to
-- "National park" should keep that name across a migration run, and `DO UPDATE` would
-- silently undo it.
INSERT INTO category (code, label, default_geometry_policy) VALUES
    ('summit',     'Summit',     '{"allowed": ["Point"]}'::jsonb),
    ('region',     'Region',     '{"allowed": ["MultiPolygon"]}'::jsonb),
    ('park',       'Park',       '{"allowed": ["Polygon", "MultiPolygon"]}'::jsonb),
    ('island',     'Island',     '{"allowed": ["Polygon", "MultiPolygon"]}'::jsonb),
    ('lake',       'Lake',       '{"allowed": ["Polygon", "MultiPolygon"]}'::jsonb),
    ('trail',      'Trail',      '{"allowed": ["LineString", "MultiLineString"]}'::jsonb),
    ('lighthouse', 'Lighthouse', '{"allowed": ["Point"]}'::jsonb),
    ('castle',     'Castle',     '{"allowed": ["Point"]}'::jsonb)
ON CONFLICT (code) DO NOTHING;

CREATE TABLE IF NOT EXISTS programme_entity_type (
    programme_id    uuid        NOT NULL REFERENCES programme (id) ON DELETE CASCADE,
    -- The code is a key into the catalogue, and the foreign key is added at the end of
    -- this file because the catalogue rows have to exist first.
    category_code   text        NOT NULL,
    -- Which geometry types this category accepts *in this programme*, so an import cannot
    -- put a polygon where a summit point belongs. The label is not here: one code has one
    -- name, and it lives in `category`.
    geometry_policy jsonb       NOT NULL DEFAULT '{}'::jsonb,
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (programme_id, category_code)
);

CREATE TABLE IF NOT EXISTS programme_content (
    id            uuid        PRIMARY KEY,
    programme_id  uuid        NOT NULL REFERENCES programme (id) ON DELETE CASCADE,
    kind          text        NOT NULL,
    locale        text        NOT NULL DEFAULT 'en',
    body_markdown text        NOT NULL,
    status        text        NOT NULL DEFAULT 'draft',
    published_at  timestamptz,
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT programme_content_kind_known CHECK (kind IN ('rules', 'about', 'faq')),
    CONSTRAINT programme_content_status_known CHECK (status IN ('draft', 'published'))
);

CREATE UNIQUE INDEX IF NOT EXISTS programme_content_live
    ON programme_content (programme_id, kind, locale) WHERE status = 'published';

-- Immutable once published: an award already evaluated used these rules, and editing
-- them in place would change the basis of a certificate somebody holds.
CREATE TABLE IF NOT EXISTS programme_policy_version (
    id           uuid        PRIMARY KEY,
    programme_id uuid        NOT NULL REFERENCES programme (id) ON DELETE CASCADE,
    version      integer     NOT NULL,
    rules        jsonb       NOT NULL,
    published_at timestamptz NOT NULL DEFAULT now(),
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT programme_policy_version_positive CHECK (version > 0)
);

CREATE UNIQUE INDEX IF NOT EXISTS programme_policy_version_unique
    ON programme_policy_version (programme_id, version);

CREATE TABLE IF NOT EXISTS programme_policy_draft (
    id           uuid        PRIMARY KEY,
    programme_id uuid        NOT NULL REFERENCES programme (id) ON DELETE CASCADE,
    version      integer     NOT NULL,
    rules        jsonb       NOT NULL,
    status       text        NOT NULL DEFAULT 'draft',
    reviewer_id  uuid        REFERENCES account (id) ON DELETE SET NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    decided_at   timestamptz,
    CONSTRAINT programme_policy_draft_status_known
        CHECK (status IN ('draft', 'in_review', 'approved', 'rejected')),
    CONSTRAINT programme_policy_draft_version_positive CHECK (version > 0)
);

CREATE INDEX IF NOT EXISTS programme_policy_draft_review
    ON programme_policy_draft (programme_id) WHERE status = 'in_review';

-- Administrative geography for role scoping. NOT the spatial catalogue: geometry lives
-- in `myota_geo`, and a second spatial table here would be the duplication this design
-- removes.
CREATE TABLE IF NOT EXISTS jurisdiction (
    id        uuid        PRIMARY KEY,
    code      text        NOT NULL UNIQUE,
    name      text        NOT NULL,
    parent_id uuid        REFERENCES jurisdiction (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- ───────────────────────────────────────────────────────────────────────────────
-- Notifications — one ledger for every channel
-- ───────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS notification (
    id             uuid        PRIMARY KEY,
    account_id     uuid        REFERENCES account (id) ON DELETE SET NULL,
    -- An allowlisted template id, never caller-supplied body text: otherwise the
    -- notification system is an open relay for whoever can reach the API.
    template       text        NOT NULL,
    channel        text        NOT NULL,
    payload        jsonb       NOT NULL DEFAULT '{}'::jsonb,
    status         text        NOT NULL DEFAULT 'queued',
    attempts       integer     NOT NULL DEFAULT 0,
    -- The SMTP message id, used to correlate a bounce back to this row.
    provider_id    text,
    failure_reason text,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    sent_at        timestamptz,
    read_at        timestamptz,
    CONSTRAINT notification_channel_known CHECK (channel IN ('email', 'in_app')),
    CONSTRAINT notification_status_known
        CHECK (status IN ('queued', 'sending', 'delivered', 'failed', 'dead', 'suppressed')),
    CONSTRAINT notification_attempts_bounded CHECK (attempts BETWEEN 0 AND 8)
);

CREATE INDEX IF NOT EXISTS notification_pending
    ON notification (created_at) WHERE status IN ('queued', 'sending');
CREATE INDEX IF NOT EXISTS notification_account_inbox
    ON notification (account_id, created_at DESC) WHERE channel = 'in_app';
CREATE INDEX IF NOT EXISTS notification_provider ON notification (provider_id) WHERE provider_id IS NOT NULL;

-- append-only: one row per delivery attempt. An attempt that happened is history.
CREATE TABLE IF NOT EXISTS notification_delivery_attempt (
    id                uuid        PRIMARY KEY,
    notification_id   uuid        NOT NULL REFERENCES notification (id) ON DELETE CASCADE,
    attempt           integer     NOT NULL,
    outcome           text        NOT NULL,
    provider_response text,
    attempted_at      timestamptz NOT NULL DEFAULT now(),
    created_at        timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT notification_delivery_attempt_outcome_known
        CHECK (outcome IN ('accepted', 'transient_failure', 'permanent_failure')),
    CONSTRAINT notification_delivery_attempt_positive CHECK (attempt > 0)
);

CREATE UNIQUE INDEX IF NOT EXISTS notification_delivery_attempt_unique
    ON notification_delivery_attempt (notification_id, attempt);

-- append-only: received from the provider, never edited.
CREATE TABLE IF NOT EXISTS notification_bounce (
    id              uuid        PRIMARY KEY,
    notification_id uuid        REFERENCES notification (id) ON DELETE SET NULL,
    type            text        NOT NULL,
    code            text,
    diagnostic      text,
    received_at     timestamptz NOT NULL DEFAULT now(),
    created_at      timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT notification_bounce_type_known CHECK (type IN ('hard', 'soft', 'complaint'))
);

CREATE INDEX IF NOT EXISTS notification_bounce_notification ON notification_bounce (notification_id);

-- Keyed by address, not by notification: the worker checks it before sending, so there
-- is no foreign key and the row survives the account being deleted. A suppressed
-- address that comes back when the account is removed is a suppression that never
-- worked.
CREATE TABLE IF NOT EXISTS email_suppression (
    email       citext      PRIMARY KEY,
    reason      text        NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- Mutable: a suppression is released, not deleted, so the history survives.
    updated_at  timestamptz NOT NULL DEFAULT now(),
    released_at timestamptz,
    CONSTRAINT email_suppression_reason_known CHECK (reason IN ('hard_bounce', 'complaint', 'manual'))
);

CREATE INDEX IF NOT EXISTS email_suppression_active ON email_suppression (email) WHERE released_at IS NULL;


-- ───────────────────────────────────────────────────────────────────────────────
-- Additive changes
--
-- At the **end** of the file, on purpose. `CREATE TABLE IF NOT EXISTS` is idempotent on a
-- fresh database and a no-op on an existing one, so a column added to a CREATE statement
-- never reaches a database that already has the table — these statements are the way to add
-- one. They must come after every table they alter: an `ALTER TABLE programme_policy_draft`
-- placed next to the call-sign changes failed on a fresh database, because that table is
-- created further down. Found in CI, which builds a database from nothing on every run.
-- ───────────────────────────────────────────────────────────────────────────────

-- Suspension is not `status = 'closed'`. Closed is the end of an account's life and keeps
-- its activations as history; suspended is a reversible stop that an administrator applies
-- when a credential is suspected. Different acts, different repairs.
ALTER TABLE account ADD COLUMN IF NOT EXISTS suspended_at timestamptz;
ALTER TABLE account ADD COLUMN IF NOT EXISTS suspension_reason text;

-- A callsign decision is attributed: who decided, when, and why. "Verified" on its own is
-- an assertion with no author, and the first support dispute needs the author.
ALTER TABLE callsign ADD COLUMN IF NOT EXISTS decided_by uuid REFERENCES account (id) ON DELETE SET NULL;
ALTER TABLE callsign ADD COLUMN IF NOT EXISTS decided_at timestamptz;
ALTER TABLE callsign ADD COLUMN IF NOT EXISTS decision_note text;

-- Evidence carries the same attribution, because a callsign normally has more than one
-- piece and the reviewer accepted or rejected them individually.
ALTER TABLE callsign_evidence ADD COLUMN IF NOT EXISTS decided_by uuid REFERENCES account (id) ON DELETE SET NULL;
ALTER TABLE callsign_evidence ADD COLUMN IF NOT EXISTS decided_at timestamptz;

-- A published draft is finished: it has become an immutable `programme_policy_version`,
-- and publishing it twice would produce two versions of one decision.
ALTER TABLE programme_policy_draft ADD COLUMN IF NOT EXISTS published_at timestamptz;

-- A published policy version is immutable, and the guarantee is here rather than in the
-- absence of an update route: an award cites the rules it was evaluated under, and a
-- `psql` session or a future endpoint that edited them in place would silently rewrite the
-- basis of a certificate somebody holds. Superseding is a new version; there is no other
-- way.
--
-- **One exemption, and it is narrow.** A programme that has never left `draft` can be deleted
-- — a typo, a probe, an upload that landed in the wrong programme — and the cascade has to be
-- allowed to take its policy rows with it, or the programme is permanent (X27). The exemption
-- is a transaction-local setting that names **one** programme id, and only a `DELETE` whose row
-- belongs to that programme uses it. The eligibility rule (never published, still a draft) is
-- the service's, checked under a row lock in the same transaction; a `psql` session can set the
-- setting too, which is no weaker than the `session_replication_role = replica` it would
-- otherwise need — and it cannot widen the exemption to a second programme or to an `UPDATE`.
CREATE OR REPLACE FUNCTION programme_policy_version_immutable() RETURNS trigger AS $$
DECLARE
    purging uuid;
BEGIN
    IF TG_OP = 'DELETE' THEN
        purging := NULLIF(current_setting('myota.purging_programme', true), '')::uuid;
        IF purging IS NOT NULL AND OLD.programme_id = purging THEN
            RETURN OLD;
        END IF;
    END IF;

    RAISE EXCEPTION
        'programme_policy_version is immutable: publish a new version instead of editing %',
        OLD.id
        USING ERRCODE = 'restrict_violation';
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS programme_policy_version_no_update ON programme_policy_version;
CREATE TRIGGER programme_policy_version_no_update
    BEFORE UPDATE OR DELETE ON programme_policy_version
    FOR EACH ROW EXECUTE FUNCTION programme_policy_version_immutable();

-- Why an account was closed, kept with the closed account. `status = 'closed'` says what
-- happened; this says why, which is what a later appeal asks.
ALTER TABLE account ADD COLUMN IF NOT EXISTS closure_reason text;

-- A9: codes a programme already use become catalogue entries, so an existing
-- installation migrates without losing a category.
--
-- The block checks whether the `label` column still exists: on an upgrade it does, and
-- the most-used label for each code is carried over; on a fresh database it does not, and
-- there is nothing to carry. `mode()` over an empty group is null, so the code is the
-- fallback. Written as dynamic SQL because a statement that names a column the fresh
-- schema lacks would fail at parse time, before any IF could help.
DO $backfill$
DECLARE
    has_label boolean;
BEGIN
    SELECT EXISTS (
        SELECT 1 FROM information_schema.columns
         WHERE table_schema = current_schema()
           AND table_name = 'programme_entity_type'
           AND column_name = 'label'
    ) INTO has_label;

    IF has_label THEN
        EXECUTE $insert$
            INSERT INTO category (code, label)
            SELECT category_code, COALESCE(mode() WITHIN GROUP (ORDER BY label), category_code)
              FROM programme_entity_type
             GROUP BY category_code
            ON CONFLICT (code) DO NOTHING
        $insert$;
    ELSE
        INSERT INTO category (code, label)
        SELECT DISTINCT category_code, category_code FROM programme_entity_type
        ON CONFLICT (code) DO NOTHING;
    END IF;
END
$backfill$;

-- A9: the label moved to `category`, and the code became a foreign key.
--
-- Both are ALTERs rather than edits to the CREATE above alone, because the CREATE is a
-- no-op on a database that already has the table. Idempotent like everything else here.
ALTER TABLE programme_entity_type DROP COLUMN IF EXISTS label;

DO $fk$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'programme_entity_type_category_code_fkey'
           AND conrelid = 'programme_entity_type'::regclass
    ) THEN
        ALTER TABLE programme_entity_type
            ADD CONSTRAINT programme_entity_type_category_code_fkey
            FOREIGN KEY (category_code) REFERENCES category (code) ON UPDATE RESTRICT;
    END IF;
END
$fk$;

-- `programme.revision` is the counter `core.programme.updated.v1` carries (ADR-0025).
-- A `CREATE TABLE IF NOT EXISTS` never reaches a database that already has the table, so
-- the column arrives here too — and the constraint needs the guard, because Postgres has
-- no `ADD CONSTRAINT IF NOT EXISTS`.
ALTER TABLE programme ADD COLUMN IF NOT EXISTS revision integer NOT NULL DEFAULT 1;

DO $programme_revision$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'programme_revision_positive'
    ) THEN
        ALTER TABLE programme
            ADD CONSTRAINT programme_revision_positive CHECK (revision > 0);
    END IF;
END
$programme_revision$;

-- ───────────────────────────────────────────────────────────────────────────────
-- Refresh-token rotation history (X10)
-- ───────────────────────────────────────────────────────────────────────────────
--
-- A refresh token rotates on every use: `auth_session.refresh_token_hash` is replaced, so a
-- presented token that matches no open session is refused. That refusal is not enough on its
-- own — the only signal that a token was *stolen* is the loser of a race presenting it, and
-- without a record of what a session has moved past, that signal produces a 401 and nothing
-- else while the thief's session keeps working.
--
-- One row per hash a session has rotated away from. Bounded by the session's own absolute
-- lifetime: `ON DELETE CASCADE` means deleting a session takes its history, and the retention
-- job (X22) prunes it with the sessions.
-- -- append-only: a rotation record is a fact about the past; rewriting one would erase the
-- evidence the reuse check exists to produce.
CREATE TABLE IF NOT EXISTS auth_session_rotation (
    session_id uuid        NOT NULL REFERENCES auth_session (id) ON DELETE CASCADE,
    token_hash text        NOT NULL,
    rotated_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, token_hash)
);

-- The lookup is by hash: a presented token is hashed and asked for, and the row tells the
-- service which session it belonged to and how long ago it was rotated.
CREATE INDEX IF NOT EXISTS auth_session_rotation_hash ON auth_session_rotation (token_hash);
