-- Keep earlier projections ready while retained source archive receipt digests are pending.
ALTER TABLE ended_jobs ADD COLUMN archive_sha256 TEXT;
ALTER TABLE ended_jobs ADD COLUMN source_tree_sha256 TEXT;
ALTER TABLE ended_jobs ADD COLUMN projection_v21_sha256 BLOB;

CREATE TRIGGER ended_source_receipt_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v21_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET archive_sha256=NULL,source_tree_sha256=NULL,projection_v21_sha256=NULL WHERE id=NEW.id;
END;

UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
