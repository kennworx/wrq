-- Keep earlier projections ready while retained run facts are pending.
ALTER TABLE ended_jobs ADD COLUMN run_id TEXT;
ALTER TABLE ended_jobs ADD COLUMN run_started_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN run_paused_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN run_spec_hash TEXT;
ALTER TABLE ended_jobs ADD COLUMN run_config_hash TEXT;
ALTER TABLE ended_jobs ADD COLUMN projection_v18_sha256 BLOB;

CREATE TRIGGER ended_run_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v18_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET run_id=NULL,run_started_ms=NULL,run_paused_ms=NULL,
           run_spec_hash=NULL,run_config_hash=NULL,projection_v18_sha256=NULL WHERE id=NEW.id;
END;

UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
