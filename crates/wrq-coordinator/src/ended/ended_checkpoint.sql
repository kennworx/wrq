-- Keep earlier projections ready while retained checkpoint facts are pending.
ALTER TABLE ended_jobs ADD COLUMN checkpoint_attempt TEXT;
ALTER TABLE ended_jobs ADD COLUMN checkpoint_recovery_cpus INTEGER;
ALTER TABLE ended_jobs ADD COLUMN checkpoint_fingerprint INTEGER;
ALTER TABLE ended_jobs ADD COLUMN checkpoint_bytes INTEGER;
ALTER TABLE ended_jobs ADD COLUMN projection_v19_sha256 BLOB;

CREATE TRIGGER ended_checkpoint_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v19_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET checkpoint_attempt=NULL,checkpoint_recovery_cpus=NULL,
           checkpoint_fingerprint=NULL,checkpoint_bytes=NULL,projection_v19_sha256=NULL WHERE id=NEW.id;
END;

UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
