ALTER TABLE ended_jobs ADD COLUMN projection_v16_sha256 BLOB;

CREATE TABLE ended_job_series_containers (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, container_key TEXT NOT NULL,
    anon_mib INTEGER NOT NULL, file_mib INTEGER NOT NULL, active_file_mib INTEGER NOT NULL,
    current_mib INTEGER NOT NULL, container_name TEXT, PRIMARY KEY(job_id,position,container_key)
) WITHOUT ROWID;

CREATE TRIGGER ended_series_containers_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v16_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET projection_v16_sha256=NULL WHERE id=NEW.id;
END;

-- Like the base children, discard these rows when their ready key is removed.
CREATE TRIGGER ended_series_containers_clean AFTER DELETE ON ended_job_keys
WHEN OLD.cursor_ms IS NOT NULL BEGIN
    DELETE FROM ended_job_series_containers WHERE job_id=OLD.job_id;
END;

-- Keep older readers' ready keys and revisit history in bounded batches.
UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
