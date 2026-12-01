-- The narrowing columns that did nothing, removed (X13, ADR-0024).
--
-- `010_baseline.sql` no longer creates any of this, so a fresh database never sees it.
-- This file is for databases that were created before the decision — `myota-test` and
-- every copy of it — and it is idempotent like the rest of the set, so the runner's
-- "apply twice changes nothing" property holds.
--
-- Three changes, and the reason each is safe:
--
--   account_role.scopes   jsonb → text[]. The column holds a list of scope names and was
--                         typed `jsonb` with a default of `'{}'` — an empty *object*, not
--                         an empty array — so every existing row says "no narrowing" in a
--                         shape a cast has to interpret. `role_definition.scopes` is
--                         already `text[]`; one type for one kind of value.
--
--   jurisdiction_code,    dropped. Neither was ever read: `authority.rs` computed scopes
--   entity_type_code      from the role and the programme only. A column that reads as a
--                         control and does nothing is worse than no column, because an
--                         operator provisions against it.
--
--   approver_scope        dropped for the same reason: no reader, no writer, no behaviour.
--
-- The reshape goes through a temporary column because `ALTER COLUMN ... USING` cannot
-- contain a subquery, and reading a `jsonb` array into `text[]` is a subquery
-- (`jsonb_array_elements_text`). An `UPDATE` has no such restriction, so the conversion
-- happens there and the columns are swapped. The whole thing is guarded by "the column is
-- still `jsonb`", which is false once this has run, so a second run is a no-op and the
-- rename cannot be attempted twice.

DO $$
BEGIN
    IF EXISTS (
        SELECT 1
          FROM information_schema.columns
         WHERE table_schema = 'public'
           AND table_name = 'account_role'
           AND column_name = 'scopes'
           AND data_type = 'jsonb'
    ) THEN
        ALTER TABLE account_role ADD COLUMN IF NOT EXISTS scopes_text text[] NOT NULL DEFAULT '{}';

        UPDATE account_role
           SET scopes_text = CASE
                                 WHEN jsonb_typeof(scopes) = 'array'
                                     THEN ARRAY(SELECT jsonb_array_elements_text(scopes))
                                 ELSE '{}'::text[]
                             END;

        ALTER TABLE account_role DROP COLUMN scopes;
        ALTER TABLE account_role RENAME COLUMN scopes_text TO scopes;
    END IF;
END
$$;

-- Outside the guard, because it is a no-op for a database that is already `text[]` and
-- the old default (`'{}'::jsonb`) cannot be written into `text[]`: a stale default is a
-- 500 on the next grant rather than a wrong answer.
ALTER TABLE account_role ALTER COLUMN scopes SET DEFAULT '{}';

ALTER TABLE account_role DROP COLUMN IF EXISTS jurisdiction_code;
ALTER TABLE account_role DROP COLUMN IF EXISTS entity_type_code;

DROP TABLE IF EXISTS approver_scope;
