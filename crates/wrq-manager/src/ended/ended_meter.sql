-- Older readers keep their ready keys while the meter timestamps are pending.
ALTER TABLE ended_jobs ADD COLUMN meter_used_at_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN meter_noted_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN projection_v12_sha256 BLOB;

-- Payload and legacy attempt edits already invalidate the schema-10 checksum.
CREATE TRIGGER ended_meter_invalidate AFTER UPDATE OF projection_sha256 ON ended_jobs
WHEN NEW.projection_sha256 IS NULL AND OLD.projection_v12_sha256 IS NOT NULL BEGIN
    UPDATE ended_jobs SET meter_used_at_ms=NULL,meter_noted_ms=NULL,projection_v12_sha256=NULL WHERE id=NEW.id;
END;

-- Revisit older ready rows in the existing bounded backfill.
UPDATE ended_job_scan SET after_id=NULL,last_id=(SELECT max(id) FROM ended_jobs);
