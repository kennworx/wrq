CREATE TABLE samples (
    sample_id INTEGER PRIMARY KEY,
    container_id TEXT NOT NULL, job_id TEXT NOT NULL, ts_ms INTEGER NOT NULL,
    cpu_usage REAL NOT NULL, memory_usage INTEGER NOT NULL, final_cpu_usec INTEGER,
    job_name TEXT, source_project TEXT, kind TEXT, host TEXT, pool TEXT, service TEXT,
    cpu_throttled_usec INTEGER, cpu_pressure_usec INTEGER, memory_peak INTEGER,
    interval_ms INTEGER, reading_count INTEGER, cpu_max REAL, memory_max INTEGER,
    final_sample INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX samples_container_time ON samples(job_id, container_id, ts_ms);
CREATE INDEX samples_time ON samples(ts_ms);
CREATE INDEX samples_job_time ON samples(job_id, ts_ms, container_id);
CREATE INDEX samples_attributed_time ON samples(ts_ms, job_id, container_id)
    WHERE host IS NOT NULL AND pool IS NOT NULL;
CREATE TABLE sample_host_pressure (
    sample_id INTEGER NOT NULL REFERENCES samples ON DELETE CASCADE,
    ordinal INTEGER NOT NULL, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL,
    share_ppm INTEGER NOT NULL,
    PRIMARY KEY (sample_id, ordinal)
) WITHOUT ROWID, STRICT;
CREATE TABLE run_figures (
    job_id TEXT NOT NULL, attempt INTEGER NOT NULL,
    key_kind TEXT, key_project TEXT, key_forge TEXT, key_repo INTEGER, key_workflow TEXT, key_job TEXT,
    outcome TEXT NOT NULL, ended_ms INTEGER NOT NULL,
    cpu_mean REAL NOT NULL, cpu_median REAL NOT NULL, cpu_p90 REAL NOT NULL, cpu_peak REAL NOT NULL,
    memory_peak INTEGER NOT NULL, throttled_usec INTEGER NOT NULL, frozen_usec INTEGER NOT NULL,
    contended_share REAL, memory_summed INTEGER NOT NULL,
    PRIMARY KEY (job_id, attempt)
) STRICT;
CREATE INDEX run_figures_key_end ON run_figures(
    key_kind, key_project, key_forge, key_repo, key_workflow, key_job,
    ended_ms DESC, job_id DESC, attempt DESC
) WHERE outcome IN ('passed', 'failed', 'oom');
CREATE TABLE attempt_profiles (
    job_id TEXT NOT NULL, attempt INTEGER NOT NULL,
    PRIMARY KEY (job_id, attempt)
) WITHOUT ROWID, STRICT;
CREATE TABLE attempt_profile_buckets (
    job_id TEXT NOT NULL, attempt INTEGER NOT NULL, ordinal INTEGER NOT NULL, cpus REAL,
    PRIMARY KEY (job_id, attempt, ordinal),
    FOREIGN KEY (job_id, attempt) REFERENCES attempt_profiles ON DELETE CASCADE
) WITHOUT ROWID, STRICT;
CREATE TABLE sample_rollups (
    job_id TEXT NOT NULL, container_id TEXT NOT NULL, minute_ms INTEGER NOT NULL,
    host TEXT NOT NULL, host_known INTEGER NOT NULL,
    cpu_mean REAL NOT NULL, cpu_max REAL NOT NULL, cpu_count INTEGER NOT NULL,
    memory_mean REAL NOT NULL, memory_max INTEGER NOT NULL, memory_count INTEGER NOT NULL,
    duration_ms INTEGER,
    PRIMARY KEY (job_id, container_id, minute_ms, host, host_known)
) STRICT;
CREATE INDEX sample_rollups_time ON sample_rollups(minute_ms);
CREATE TABLE pool_rollups (
    minute_ms INTEGER NOT NULL, host TEXT NOT NULL, pool TEXT NOT NULL,
    cpu REAL NOT NULL, memory REAL NOT NULL,
    PRIMARY KEY (minute_ms, host, pool)
) STRICT;
CREATE TABLE sample_retention (watermark_ms INTEGER NOT NULL) STRICT;
CREATE TABLE allocation_samples (
    ts_ms INTEGER NOT NULL, host_name TEXT NOT NULL, scope TEXT NOT NULL,
    declared_cpus INTEGER NOT NULL, declared_memory_mib INTEGER NOT NULL,
    used_cpu_millis INTEGER NOT NULL, used_memory INTEGER NOT NULL, ratio REAL,
    frozen_usec INTEGER NOT NULL, reclaims INTEGER NOT NULL, freezes INTEGER NOT NULL,
    cpu_waiting INTEGER, memory_waiting INTEGER,
    failed_reclaims INTEGER NOT NULL, brake_held_ms INTEGER NOT NULL,
    brake_held_admissions INTEGER NOT NULL, overbooked_ms INTEGER NOT NULL,
    overbooked_admissions INTEGER NOT NULL,
    has_pool_loads INTEGER NOT NULL,
    tests_avg10 REAL, tests_avg60 REAL, tests_max_cpu_avg10 REAL,
    lent_avg10 REAL, lent_avg60 REAL, lent_max_cpu_avg10 REAL,
    PRIMARY KEY (host_name, scope, ts_ms)
) STRICT;
CREATE INDEX allocation_samples_time ON allocation_samples(ts_ms);
CREATE TABLE allocation_pool_members (
    host_name TEXT NOT NULL, scope TEXT NOT NULL, ts_ms INTEGER NOT NULL,
    attempt_id TEXT NOT NULL, lent INTEGER NOT NULL, since_ms INTEGER NOT NULL,
    PRIMARY KEY (host_name, scope, ts_ms, attempt_id),
    FOREIGN KEY (host_name, scope, ts_ms) REFERENCES allocation_samples ON DELETE CASCADE
) WITHOUT ROWID, STRICT;
