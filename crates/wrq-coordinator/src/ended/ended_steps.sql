-- Older readers keep their ready keys while step rows are pending.
ALTER TABLE ended_jobs ADD COLUMN projection_v14_sha256 BLOB;
CREATE TABLE ended_job_steps (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, timestamp_ms INTEGER NOT NULL,
    depth INTEGER NOT NULL, name TEXT NOT NULL, status TEXT NOT NULL,
    PRIMARY KEY(job_id,position)
) WITHOUT ROWID;

CREATE TRIGGER ended_steps_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v14_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET projection_v14_sha256=NULL WHERE id=NEW.id;
END;

-- Payload or attempt invalidation, deletion and replacement remove the old ready key.
CREATE TRIGGER ended_steps_clean AFTER DELETE ON ended_job_keys
WHEN OLD.cursor_ms IS NOT NULL BEGIN
    DELETE FROM ended_job_steps WHERE job_id=OLD.job_id;
END;

UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
