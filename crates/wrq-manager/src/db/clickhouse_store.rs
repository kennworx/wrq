//! ClickHouse HTTP backend for high-volume container resource samples and runner usage rollups.
//!
//! Uses ClickHouse's native HTTP interface (`POST /?database=<db>&query=...` with `JSONEachRow`)
//! over the coordinator's existing TLS-enabled `ureq` agent so no additional database driver
//! crate is required.

use crate::sample_store::Sample;
use crate::storage::RunnerUsageReader;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use wrq_api::types::{HttpRouteCost, RunnerThreadMinute, RunnerUsageMinute};
use wrq_core::UnixMillis;

/// Connection settings for a ClickHouse HTTP endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClickHouseConfig {
    /// Base HTTP(S) URL, e.g. `"http://127.0.0.1:8123"`.
    pub url: String,
    /// Target ClickHouse database name (default `"wrq"`).
    pub database: String,
    /// Optional HTTP username (`X-ClickHouse-User`).
    pub username: Option<String>,
    /// Optional HTTP password (`X-ClickHouse-Key`).
    pub password: Option<String>,
}

impl ClickHouseConfig {
    /// Build a [`ClickHouseConfig`] from environment variables:
    /// `WRQ_CLICKHOUSE_URL` (required), `WRQ_CLICKHOUSE_DATABASE` (default `"wrq"`),
    /// `WRQ_CLICKHOUSE_USER`, and `WRQ_CLICKHOUSE_PASSWORD`.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        Self::from_env_with(|key| std::env::var(key).ok())
    }

    /// Build a [`ClickHouseConfig`] using a custom environment-variable lookup function.
    #[must_use]
    pub fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let url = get("WRQ_CLICKHOUSE_URL")?;
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }
        let database = get("WRQ_CLICKHOUSE_DATABASE")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "wrq".to_owned());
        let username = get("WRQ_CLICKHOUSE_USER").filter(|v| !v.trim().is_empty());
        let password = get("WRQ_CLICKHOUSE_PASSWORD").filter(|v| !v.trim().is_empty());
        Some(Self {
            url: trimmed.trim_end_matches('/').to_owned(),
            database,
            username,
            password,
        })
    }
}

macro_rules! metric_schema {
    ($($table:ident ($first:ident: $first_ty:literal $(, $name:ident: $ty:literal)+)
        order_by $order:literal;) +) => {
        /// ClickHouse DDL executed by [`ClickHouseClient::ensure_schema`].
        pub const CLICKHOUSE_SCHEMA_SQL: &[&str] = &[
            $(concat!("CREATE TABLE IF NOT EXISTS ", stringify!($table), " (",
                stringify!($first), " ", $first_ty,
                $(", ", stringify!($name), " ", $ty,)+
                ") ENGINE = MergeTree() ORDER BY ", $order)),+
        ];

        const METRIC_TABLES: &[(&str, &str, &[&str])] = &[
            $((stringify!($table), $order, &[
                concat!(stringify!($table), "\t", stringify!($first), "\t", $first_ty),
                $(concat!(stringify!($table), "\t", stringify!($name), "\t", $ty)),+
            ])),+
        ];
    };
}

// Keep tables in name order to match the system.columns preflight result.
metric_schema! {
    wrq_container_samples (
        ts_ms: "Int64",
        job_id: "String",
        container_id: "String",
        host: "Nullable(String)",
        pool: "Nullable(String)",
        service: "Nullable(String)",
        kind: "Nullable(String)",
        job_name: "Nullable(String)",
        source_project: "Nullable(String)",
        cpu_usage: "Float64",
        memory_usage: "UInt64",
        interval_ms: "Nullable(UInt64)",
        reading_count: "Nullable(UInt64)",
        cpu_max: "Nullable(Float64)",
        memory_max: "Nullable(UInt64)",
        cpu_throttled_usec: "Nullable(UInt64)",
        cpu_pressure_usec: "Nullable(UInt64)",
        host_cpu_pressure: "Array(Tuple(start_ms UInt64, end_ms UInt64, share_ppm UInt32))",
        memory_peak: "Nullable(UInt64)",
        final_cpu_usec: "Nullable(UInt64)",
        final_sample: "UInt8"
    ) order_by "(job_id, container_id, ts_ms)";
    wrq_runner_usage_minutes (
        ts_ms: "UInt64",
        build: "String",
        process_cpu_ms: "UInt64",
        rss_mib: "Nullable(UInt64)",
        threads: "UInt64",
        open_connections: "Nullable(UInt64)",
        queue_waiting: "Nullable(UInt64)",
        queue_running: "Nullable(UInt64)",
        thread_groups: "Array(Tuple(thread String, cpu_ms UInt64, threads UInt64))",
        paths: "Array(Tuple(route String, status_class String, requests UInt64, cpu_us UInt64, \
                            response_bytes UInt64, p50_us UInt64, p99_us UInt64))"
    ) order_by "ts_ms";
}

#[derive(Serialize)]
struct SampleRow<'a> {
    ts_ms: i64,
    job_id: &'a str,
    container_id: &'a str,
    host: Option<&'a str>,
    pool: Option<&'a str>,
    service: Option<&'a str>,
    kind: Option<&'a str>,
    job_name: Option<&'a str>,
    source_project: Option<&'a str>,
    cpu_usage: f64,
    memory_usage: u64,
    interval_ms: Option<u64>,
    reading_count: Option<u64>,
    cpu_max: Option<f64>,
    memory_max: Option<u64>,
    cpu_throttled_usec: Option<u64>,
    cpu_pressure_usec: Option<u64>,
    host_cpu_pressure: &'a [wrq_runner::HostPressureSegment],
    memory_peak: Option<u64>,
    final_cpu_usec: Option<u64>,
    final_sample: u8,
}

#[derive(Serialize, Deserialize)]
struct UsageRow<Build, Threads, Paths> {
    ts_ms: UnixMillis,
    build: Build,
    process_cpu_ms: u64,
    rss_mib: Option<u64>,
    threads: u64,
    open_connections: Option<u64>,
    queue_waiting: Option<u64>,
    queue_running: Option<u64>,
    thread_groups: Threads,
    paths: Paths,
}

type StoredUsageRow = UsageRow<String, Vec<RunnerThreadMinute>, Vec<HttpRouteCost>>;

/// Synchronous ClickHouse HTTP client for telemetry ingestion and runner-usage queries.
#[derive(Clone)]
pub struct ClickHouseClient {
    config: ClickHouseConfig,
    agent: ureq::Agent,
}

impl ClickHouseClient {
    /// Create a new ClickHouse HTTP client for `config`.
    #[must_use]
    pub fn new(config: ClickHouseConfig) -> Self {
        let agent = crate::http_tls::agent_builder()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(15))
            .timeout_write(Duration::from_secs(15))
            .build();
        Self { config, agent }
    }

    /// Ensure the metric tables exist, rejecting legacy schemas before issuing DDL.
    pub fn ensure_schema(&self) -> Result<()> {
        // The left join distinguishes a missing table from an existing table with no columns.
        let schema = self.post_query(
            "WITH ['wrq_container_samples', 'wrq_runner_usage_minutes'] AS metric_tables \
             SELECT t.name, c.name, c.type, c.default_kind, t.engine, t.sorting_key \
             FROM (SELECT name, engine, sorting_key FROM system.tables \
                   WHERE database = currentDatabase() AND has(metric_tables, name)) AS t \
             LEFT JOIN (SELECT table, name, type, default_kind, position FROM system.columns \
                        WHERE database = currentDatabase() AND has(metric_tables, table)) AS c \
             ON t.name = c.table ORDER BY t.name, c.position FORMAT TabSeparated",
            b"",
        )?;
        let mut rows = schema.lines().peekable();
        for &(table, order_by, columns) in METRIC_TABLES {
            let belongs_to_table =
                |row: &&str| row.split_once('\t').is_some_and(|(name, _)| name == table);
            if !rows.peek().is_some_and(belongs_to_table) {
                continue;
            }

            // system.tables lists composite keys without the DDL's outer parentheses.
            let sorting_key = order_by.trim_matches(['(', ')']);
            anyhow::ensure!(
                columns.iter().all(|&column| {
                    let Some((fields, key)) = rows.next().and_then(|row| row.rsplit_once("\tMergeTree\t")) else {
                        return false;
                    };
                    key == sorting_key && matches!(fields.rsplit_once('\t'), Some((field, "" | "DEFAULT")) if field == column)
                }) && !rows.peek().is_some_and(belongs_to_table),
                "unsupported ClickHouse metric schema ({table}); use a fresh ClickHouse database",
            );
        }
        anyhow::ensure!(
            rows.next().is_none(),
            "unexpected ClickHouse metric schema metadata; use a fresh ClickHouse database",
        );
        for ddl in CLICKHOUSE_SCHEMA_SQL {
            self.post_query(ddl, b"")?;
        }
        Ok(())
    }

    /// Insert a batch of container resource samples in `JSONEachRow` format.
    pub fn insert_samples(&self, samples: &[Sample]) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut body = Vec::new();
        for sample in samples {
            let row = SampleRow {
                ts_ms: sample.ts_ms,
                job_id: &sample.container.job_id,
                container_id: &sample.container.container_id,
                host: sample.host.as_deref(),
                pool: sample.pool.as_deref(),
                service: sample.service.as_deref(),
                kind: sample.kind.as_deref(),
                job_name: sample.job_name.as_deref(),
                source_project: sample.source_project.as_deref(),
                cpu_usage: sample.cpu_usage,
                memory_usage: sample.memory_usage,
                interval_ms: sample.interval_ms,
                reading_count: sample.reading_count,
                cpu_max: sample.cpu_max,
                memory_max: sample.memory_max,
                cpu_throttled_usec: sample.cpu_throttled_usec,
                cpu_pressure_usec: sample.cpu_pressure_usec,
                host_cpu_pressure: &sample.host_cpu_pressure,
                memory_peak: sample.memory_peak,
                final_cpu_usec: sample.final_cpu_usec,
                final_sample: u8::from(sample.final_sample),
            };
            serde_json::to_writer(&mut body, &row)?;
            body.push(b'\n');
        }
        self.post_query(
            "INSERT INTO wrq_container_samples \
             SETTINGS input_format_json_named_tuples_as_objects=1, input_format_skip_unknown_fields=0 \
             FORMAT JSONEachRow",
            &body,
        )?;
        Ok(())
    }

    /// Insert one 1-minute runner usage rollup into `wrq_runner_usage_minutes`.
    pub fn insert_runner_usage(&self, full: &RunnerUsageMinute) -> Result<()> {
        let row = UsageRow {
            ts_ms: UnixMillis::from_utc_text(&full.sampled_at)
                .context("invalid UTC runner usage timestamp")?,
            build: &full.build,
            process_cpu_ms: full.process_cpu_ms,
            rss_mib: full.rss_mib,
            threads: full.threads,
            open_connections: full.open_connections,
            queue_waiting: full.queue_waiting,
            queue_running: full.queue_running,
            thread_groups: &full.thread_groups,
            paths: &full.paths,
        };
        let mut body = serde_json::to_vec(&row)?;
        body.push(b'\n');
        self.post_query(
            "INSERT INTO wrq_runner_usage_minutes \
             SETTINGS input_format_json_named_tuples_as_objects=1, input_format_skip_unknown_fields=0 \
             FORMAT JSONEachRow",
            &body,
        )?;
        Ok(())
    }

    /// Query the latest 1-minute runner usage rollup stored in ClickHouse.
    pub fn latest_runner_usage(&self) -> Result<Option<RunnerUsageMinute>> {
        let raw = self.post_query(
            "SELECT ts_ms, build, process_cpu_ms, rss_mib, threads, open_connections, \
                    queue_waiting, queue_running, thread_groups, paths \
             FROM wrq_runner_usage_minutes ORDER BY ts_ms DESC LIMIT 1 \
             SETTINGS output_format_json_quote_64bit_integers=0, output_format_json_named_tuples_as_objects=1 \
             FORMAT JSONEachRow",
            b"",
        )?;
        let Some(line) = raw.lines().find(|line| !line.trim().is_empty()) else {
            return Ok(None);
        };
        let row: StoredUsageRow =
            serde_json::from_str(line).context("decode ClickHouse runner usage row")?;
        Ok(Some(RunnerUsageMinute {
            sampled_at: row
                .ts_ms
                .to_utc_text()
                .context("ClickHouse runner usage timestamp is outside the UTC text range")?,
            build: row.build,
            process_cpu_ms: row.process_cpu_ms,
            rss_mib: row.rss_mib,
            threads: row.threads,
            open_connections: row.open_connections,
            queue_waiting: row.queue_waiting,
            queue_running: row.queue_running,
            thread_groups: row.thread_groups,
            paths: row.paths,
        }))
    }

    fn post_query(&self, query: &str, body: &[u8]) -> Result<String> {
        let encoded_query: String = form_urlencoded::byte_serialize(query.as_bytes()).collect();
        let encoded_db: String =
            form_urlencoded::byte_serialize(self.config.database.as_bytes()).collect();
        let url = format!(
            "{}/?database={encoded_db}&query={encoded_query}",
            self.config.url
        );
        let mut req = self
            .agent
            .post(&url)
            .set("Content-Type", "text/plain; charset=utf-8");
        if let Some(user) = &self.config.username {
            req = req.set("X-ClickHouse-User", user);
        }
        if let Some(pass) = &self.config.password {
            req = req.set("X-ClickHouse-Key", pass);
        }
        match req.send_bytes(body) {
            Ok(resp) => resp
                .into_string()
                .context("read ClickHouse HTTP response body"),
            Err(ureq::Error::Status(code, resp)) => {
                let text = resp.into_string().unwrap_or_default();
                bail!("ClickHouse HTTP {code}: {}", text.trim())
            }
            Err(ureq::Error::Transport(err)) => {
                bail!("ClickHouse HTTP transport error: {err}")
            }
        }
    }
}

impl RunnerUsageReader for ClickHouseClient {
    fn latest(&self) -> Result<Option<RunnerUsageMinute>> {
        self.latest_runner_usage()
    }
}
