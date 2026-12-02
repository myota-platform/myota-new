-- Deleting a programme that never left `draft` (X27, ADR-0028).
--
-- `010_baseline.sql` already carries the final trigger — a fresh database never sees the old
-- one — and this file replaces it in databases that were created before the exemption existed.
-- `CREATE OR REPLACE FUNCTION` is idempotent, so the runner's "apply twice changes nothing"
-- property holds.
--
-- What the old function did: raise on every `UPDATE` **and every `DELETE`**, which meant the
-- `ON DELETE CASCADE` from `programme` could not remove its policy versions and the parent
-- delete failed with it. A programme that had published one policy version was therefore
-- permanent, and the only way out was `session_replication_role = replica` — which also
-- disables foreign-key enforcement, and did in fact leave an orphaned `programme_policy_version`
-- row behind the one time it was used.
--
-- What this one does: an `UPDATE` always raises. A `DELETE` raises unless the transaction has
-- named **this** programme in `myota.purging_programme`, which is a transaction-local setting
-- the service sets only after it has established, under a row lock, that the programme has
-- never been published.
--
-- The reason the exemption is in the database rather than only in the service: without it there
-- is no way to delete the row at all, and the alternative people reach for is the one that turns
-- off foreign keys. A named, per-transaction, per-programme hole is smaller than the hole a
-- person with `psql` would make anyway.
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
