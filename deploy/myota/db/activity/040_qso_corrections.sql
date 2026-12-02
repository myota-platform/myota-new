-- Corrections that survive the contact they corrected (A20).
--
-- `qso_correction.qso_id` was `NOT NULL ... ON DELETE CASCADE`, which is right for a
-- correction *request* — the contact still exists while somebody decides — and wrong for the
-- record of a **deletion**: the one act that removes the row is exactly the act whose record
-- has to outlive it.
--
-- So the column becomes nullable, and a deleted contact's record keeps its snapshot in
-- `changes` (`{"deleted": {...the row as it was...}}`) with `qso_id` set to NULL by the
-- foreign key. Reading a correction whose `qso_id` is NULL means "this contact is gone"; the
-- snapshot is what it said.
--
-- The other half: a direct edit while the activation is open is recorded here too, already
-- `approved`, with `changes` carrying before and after. `qso_correction` was the table built
-- for "what changed and who said so", and a second audit table for the same fact would be the
-- duplication this design keeps removing.
--
-- Idempotent: the `DO` block checks `pg_constraint` before touching the foreign key, and
-- `DROP NOT NULL` is a no-op on a column that already allows NULL.
ALTER TABLE qso_correction ALTER COLUMN qso_id DROP NOT NULL;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'qso_correction_qso_id_fkey'
           AND conrelid = 'qso_correction'::regclass
           AND confdeltype <> 'n'
    ) THEN
        ALTER TABLE qso_correction DROP CONSTRAINT qso_correction_qso_id_fkey;
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'qso_correction_qso_id_fkey'
           AND conrelid = 'qso_correction'::regclass
    ) THEN
        ALTER TABLE qso_correction
            ADD CONSTRAINT qso_correction_qso_id_fkey
            FOREIGN KEY (qso_id) REFERENCES qso (id) ON DELETE SET NULL;
    END IF;
END $$;

-- The queue read filters on status and orders by `created_at`; the partial index in the
-- baseline serves it. This one serves "every correction that touched this contact", including
-- the rows whose contact is gone (there are none indexed by the key, so it stays small).
CREATE INDEX IF NOT EXISTS qso_correction_qso ON qso_correction (qso_id)
    WHERE qso_id IS NOT NULL;
