ALTER TABLE ended_jobs ADD COLUMN projection_sha256 BLOB;
-- Index an empty key table, never the history table during migration. A NULL cursor queues work.
CREATE TABLE ended_job_keys (
    job_id TEXT PRIMARY KEY, cursor_ms INTEGER, worktree TEXT, stats_end_ms INTEGER, counted_outcome TEXT
) WITHOUT ROWID;
CREATE INDEX ended_jobs_projection_pending ON ended_job_keys(job_id) WHERE cursor_ms IS NULL;
CREATE INDEX ended_jobs_list_cursor ON ended_job_keys(cursor_ms DESC,job_id) WHERE cursor_ms IS NOT NULL;
CREATE INDEX ended_jobs_list_worktree ON ended_job_keys(worktree,cursor_ms DESC,job_id) WHERE cursor_ms IS NOT NULL;
CREATE INDEX ended_jobs_stats_window ON ended_job_keys(stats_end_ms DESC,job_id) WHERE cursor_ms IS NOT NULL;
CREATE INDEX ended_jobs_stats_outcome ON ended_job_keys(counted_outcome,stats_end_ms DESC,job_id) WHERE cursor_ms IS NOT NULL;
-- The primary-key index gives max(id) without a walk. New ids are queued by the insert trigger.
CREATE TABLE ended_job_scan (after_id TEXT, last_id TEXT);
INSERT INTO ended_job_scan SELECT NULL,max(id) FROM ended_jobs;

CREATE TABLE ended_job_attempts (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, attempt INTEGER NOT NULL,
    exit_code INTEGER, signal TEXT NOT NULL, signal_name TEXT, oom_killed INTEGER NOT NULL,
    error TEXT, reason TEXT NOT NULL, ran_s INTEGER NOT NULL,
    started_ms INTEGER, ended_ms INTEGER, waited_s INTEGER, PRIMARY KEY(job_id,position)
) WITHOUT ROWID;
CREATE TABLE ended_job_references (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, worktree TEXT NOT NULL, name TEXT NOT NULL,
    submitted_ms INTEGER, project TEXT NOT NULL, agent TEXT, branch TEXT, repository TEXT, owner TEXT,
    PRIMARY KEY(job_id,position)
) WITHOUT ROWID;
CREATE INDEX ended_job_references_scope ON ended_job_references(worktree,job_id,submitted_ms DESC,position DESC);
CREATE TABLE ended_job_cpu_ids (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, cpu_id INTEGER NOT NULL, PRIMARY KEY(job_id,position)
) WITHOUT ROWID;
CREATE TABLE ended_job_cpu_series (
    job_id TEXT NOT NULL, kind TEXT NOT NULL, position INTEGER NOT NULL,
    timestamp_ms INTEGER NOT NULL, cpu_millis INTEGER NOT NULL, PRIMARY KEY(job_id,kind,position)
) WITHOUT ROWID;
CREATE TABLE ended_job_text_items (
    job_id TEXT NOT NULL, kind TEXT NOT NULL, position INTEGER NOT NULL, value TEXT NOT NULL,
    PRIMARY KEY(job_id,kind,position)
) WITHOUT ROWID;
CREATE TABLE ended_job_waits (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, from_ms INTEGER NOT NULL,
    to_ms INTEGER NOT NULL, memory INTEGER NOT NULL, PRIMARY KEY(job_id,position)
) WITHOUT ROWID;
CREATE INDEX ended_job_waits_window ON ended_job_waits(to_ms,job_id);

-- Keep schema 9's trigger too. A schema-10 payload edit queues even an unprojected row.
CREATE TRIGGER ended_projection_insert AFTER INSERT ON ended_jobs BEGIN
    DELETE FROM ended_job_keys WHERE job_id=NEW.id;
    INSERT INTO ended_job_keys(job_id) VALUES(NEW.id);
END;
CREATE TRIGGER ended_projection_payload AFTER UPDATE OF json ON ended_jobs BEGIN
    UPDATE ended_jobs SET projection_sha256=NULL WHERE id=NEW.id;
END;
CREATE TRIGGER ended_projection_refresh AFTER UPDATE OF projection_sha256 ON ended_jobs BEGIN
    DELETE FROM ended_job_keys WHERE job_id=NEW.id;
    INSERT INTO ended_job_keys VALUES(NEW.id,
        CASE WHEN NEW.projection_sha256 IS NOT NULL THEN NEW.cursor_ms END,
        NEW.worktree,NEW.stats_end_ms,NEW.counted_outcome);
END;
CREATE TRIGGER ended_projection_delete AFTER DELETE ON ended_jobs BEGIN
    DELETE FROM ended_job_keys WHERE job_id=OLD.id;
END;
CREATE TRIGGER ended_projection_legacy_attempt_insert AFTER INSERT ON attempt_ends BEGIN
    UPDATE ended_jobs SET projection_sha256=NULL WHERE id=NEW.job AND projection_sha256 IS NOT NULL;
END;
CREATE TRIGGER ended_projection_legacy_attempt_edit AFTER UPDATE ON attempt_ends BEGIN
    UPDATE ended_jobs SET projection_sha256=NULL WHERE id IN (OLD.job,NEW.job) AND projection_sha256 IS NOT NULL;
END;
CREATE TRIGGER ended_projection_legacy_attempt_delete AFTER DELETE ON attempt_ends BEGIN
    UPDATE ended_jobs SET projection_sha256=NULL WHERE id=OLD.job AND projection_sha256 IS NOT NULL;
END;

-- Removing a ready key invalidates all children, even on a connection with foreign keys off.
CREATE TRIGGER ended_projection_clean AFTER DELETE ON ended_job_keys
WHEN OLD.cursor_ms IS NOT NULL BEGIN
    DELETE FROM ended_job_attempts WHERE job_id=OLD.job_id;
    DELETE FROM ended_job_references WHERE job_id=OLD.job_id;
    DELETE FROM ended_job_cpu_ids WHERE job_id=OLD.job_id;
    DELETE FROM ended_job_cpu_series WHERE job_id=OLD.job_id;
    DELETE FROM ended_job_text_items WHERE job_id=OLD.job_id;
    DELETE FROM ended_job_waits WHERE job_id=OLD.job_id;
END;
