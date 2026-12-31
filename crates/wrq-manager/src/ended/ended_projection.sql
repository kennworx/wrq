CREATE TABLE ended_job_keys (
    job_id TEXT PRIMARY KEY, cursor_ms INTEGER NOT NULL, worktree TEXT NOT NULL,
    stats_end_ms INTEGER NOT NULL, counted_outcome TEXT
) WITHOUT ROWID;
CREATE INDEX ended_jobs_list_cursor ON ended_job_keys(cursor_ms DESC,job_id);
CREATE INDEX ended_jobs_list_worktree ON ended_job_keys(worktree,cursor_ms DESC,job_id);
CREATE INDEX ended_jobs_stats_window ON ended_job_keys(stats_end_ms DESC,job_id);
CREATE INDEX ended_jobs_stats_outcome ON ended_job_keys(counted_outcome,stats_end_ms DESC,job_id);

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
    timestamp_ms INTEGER NOT NULL, cpu_millis INTEGER NOT NULL, memory INTEGER, PRIMARY KEY(job_id,kind,position)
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

CREATE TABLE ended_job_steps (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, timestamp_ms INTEGER NOT NULL,
    depth INTEGER NOT NULL, name TEXT NOT NULL, status TEXT NOT NULL,
    PRIMARY KEY(job_id,position)
) WITHOUT ROWID;
CREATE TABLE ended_job_series_containers (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, container_key TEXT NOT NULL,
    anon_mib INTEGER NOT NULL, file_mib INTEGER NOT NULL, active_file_mib INTEGER NOT NULL,
    current_mib INTEGER NOT NULL, container_name TEXT, PRIMARY KEY(job_id,position,container_key)
) WITHOUT ROWID;
CREATE TABLE ended_job_args (
    job_id TEXT NOT NULL, position INTEGER NOT NULL, value TEXT NOT NULL,
    PRIMARY KEY(job_id,position)
) WITHOUT ROWID;

CREATE TRIGGER ended_jobs_delete AFTER DELETE ON ended_jobs BEGIN
    DELETE FROM ended_job_keys WHERE job_id=OLD.id;
    DELETE FROM ended_job_attempts WHERE job_id=OLD.id;
    DELETE FROM ended_job_references WHERE job_id=OLD.id;
    DELETE FROM ended_job_cpu_ids WHERE job_id=OLD.id;
    DELETE FROM ended_job_cpu_series WHERE job_id=OLD.id;
    DELETE FROM ended_job_text_items WHERE job_id=OLD.id;
    DELETE FROM ended_job_waits WHERE job_id=OLD.id;
    DELETE FROM ended_job_steps WHERE job_id=OLD.id;
    DELETE FROM ended_job_series_containers WHERE job_id=OLD.id;
    DELETE FROM ended_job_args WHERE job_id=OLD.id;
END;
