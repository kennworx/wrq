-- History rows stay NULL; detail rows get memory when schema 15 is ready for the job.
ALTER TABLE ended_job_cpu_series ADD COLUMN memory INTEGER;
ALTER TABLE ended_jobs ADD COLUMN projection_v15_sha256 BLOB;

CREATE TRIGGER ended_series_memory_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v15_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET projection_v15_sha256=NULL WHERE id=NEW.id;
END;

-- Keep older readers' ready keys and revisit history in bounded batches.
UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
