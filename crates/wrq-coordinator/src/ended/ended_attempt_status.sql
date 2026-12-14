-- Keep older projections ready while the attempt status is pending.
ALTER TABLE ended_jobs ADD COLUMN attempt_frozen INTEGER;
ALTER TABLE ended_jobs ADD COLUMN attempt_runner_instance TEXT;
ALTER TABLE ended_jobs ADD COLUMN attempt_pause_requested INTEGER;
ALTER TABLE ended_jobs ADD COLUMN attempt_oom_reason TEXT;
ALTER TABLE ended_jobs ADD COLUMN projection_v17_sha256 BLOB;

CREATE TRIGGER ended_attempt_status_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v17_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET attempt_frozen=NULL,attempt_runner_instance=NULL,
           attempt_pause_requested=NULL,attempt_oom_reason=NULL,projection_v17_sha256=NULL WHERE id=NEW.id;
END;

UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
