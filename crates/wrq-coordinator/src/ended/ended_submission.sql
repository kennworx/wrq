-- Schema-10 readers keep their ready keys. A NULL schema-11 checksum means
-- the args and tree are not ready, even if the older projection is complete.
ALTER TABLE ended_jobs ADD COLUMN tree TEXT;
ALTER TABLE ended_jobs ADD COLUMN projection_v11_sha256 BLOB;
CREATE TABLE ended_job_args (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, value TEXT NOT NULL,
    PRIMARY KEY(job_id,position)
) WITHOUT ROWID;

-- The legacy payload and attempt triggers already clear the schema-10 checksum.
CREATE TRIGGER ended_submission_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v11_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET tree=NULL,projection_v11_sha256=NULL WHERE id=NEW.id;
END;

-- The key is removed on payload or attempt invalidation, deletion, and replacement.
CREATE TRIGGER ended_submission_clean AFTER DELETE ON ended_job_keys
WHEN OLD.cursor_ms IS NOT NULL BEGIN
    DELETE FROM ended_job_args WHERE job_id=OLD.job_id;
END;

-- Revisit schema-10 jobs in the usual bounded batches, not during migration.
UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
