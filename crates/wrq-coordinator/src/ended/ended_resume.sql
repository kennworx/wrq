-- Keep earlier projections ready while retained resume options are pending.
ALTER TABLE ended_jobs ADD COLUMN has_resume INTEGER;
ALTER TABLE ended_jobs ADD COLUMN resume_size TEXT;
ALTER TABLE ended_jobs ADD COLUMN projection_v20_sha256 BLOB;

CREATE TRIGGER ended_resume_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v20_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET has_resume=NULL,resume_size=NULL,projection_v20_sha256=NULL WHERE id=NEW.id;
END;

UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
