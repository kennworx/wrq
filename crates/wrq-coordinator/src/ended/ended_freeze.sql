-- Older projections stay ready while the freeze clock is pending.
ALTER TABLE ended_jobs ADD COLUMN freeze_since_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN freeze_total_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN freeze_last_unfreeze_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN freeze_control_revision INTEGER;
ALTER TABLE ended_jobs ADD COLUMN projection_v13_sha256 BLOB;

-- Payload edits and legacy attempt changes invalidate through the schema-10 checksum.
CREATE TRIGGER ended_freeze_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v13_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET freeze_since_ms=NULL,freeze_total_ms=NULL,freeze_last_unfreeze_ms=NULL,
           freeze_control_revision=NULL,projection_v13_sha256=NULL WHERE id=NEW.id;
END;

UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
