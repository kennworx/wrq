CREATE TABLE IF NOT EXISTS runner_usage_retention (
    id INTEGER PRIMARY KEY CHECK (id = 1), watermark_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS runner_usage (
    ts_ms INTEGER PRIMARY KEY, build TEXT NOT NULL, process_cpu_ms INTEGER NOT NULL,
    rss_mib INTEGER, threads INTEGER NOT NULL, open_connections INTEGER,
    queue_waiting INTEGER, queue_running INTEGER
) STRICT;
CREATE TABLE IF NOT EXISTS runner_thread_usage (
    ts_ms INTEGER NOT NULL, thread TEXT NOT NULL, cpu_ms INTEGER NOT NULL, threads INTEGER NOT NULL,
    PRIMARY KEY (ts_ms, thread)
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS runner_path_usage (
    ts_ms INTEGER NOT NULL, path TEXT NOT NULL, status TEXT NOT NULL,
    requests INTEGER NOT NULL, cpu_us INTEGER NOT NULL, bytes INTEGER NOT NULL,
    p50_us INTEGER NOT NULL, p99_us INTEGER NOT NULL,
    PRIMARY KEY (ts_ms, path, status)
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS runner_path_usage_rollups (
    hour_ms INTEGER NOT NULL, path TEXT NOT NULL, status TEXT NOT NULL,
    requests INTEGER NOT NULL, cpu_us INTEGER NOT NULL, bytes INTEGER NOT NULL,
    p50_us_max INTEGER NOT NULL, p99_us_max INTEGER NOT NULL,
    PRIMARY KEY (hour_ms, path, status)
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS runner_usage_rollups (
    hour_ms INTEGER NOT NULL, build TEXT NOT NULL, process_cpu_ms INTEGER NOT NULL,
    rss_mib_max INTEGER, threads_max INTEGER NOT NULL, open_connections_max INTEGER,
    queue_waiting_max INTEGER, queue_running_max INTEGER, minutes INTEGER NOT NULL,
    PRIMARY KEY (hour_ms, build)
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS runner_thread_usage_rollups (
    hour_ms INTEGER NOT NULL, build TEXT NOT NULL, thread TEXT NOT NULL,
    cpu_ms INTEGER NOT NULL, threads_max INTEGER NOT NULL,
    PRIMARY KEY (hour_ms, build, thread)
) WITHOUT ROWID, STRICT;
