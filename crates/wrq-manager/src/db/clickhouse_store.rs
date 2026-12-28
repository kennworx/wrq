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
use wrq_api::types::RunnerUsageMinute;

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

/// ClickHouse DDL executed by [`ClickHouseClient::ensure_schema`].
pub const CLICKHOUSE_SCHEMA_SQL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS wrq_container_samples ( \
        ts_ms Int64, \
        job_id String, \
        container_id String, \
        host String, \
        pool String, \
        service String, \
        kind String, \
        job_name String, \
        source_project String, \
        cpu_usage Float64, \
        memory_usage UInt64, \
        interval_ms UInt64, \
        reading_count UInt32, \
        final_sample UInt8 \
    ) ENGINE = MergeTree() ORDER BY (job_id, container_id, ts_ms)",
    "CREATE TABLE IF NOT EXISTS wrq_runner_usage_minutes ( \
        ts_ms UInt64, \
        build String, \
        process_cpu_ms UInt64, \
        rss_mib Nullable(UInt64), \
        threads UInt64, \
        open_connections Nullable(UInt64), \
        queue_waiting Nullable(UInt64), \
        queue_running Nullable(UInt64), \
        payload_json String \
    ) ENGINE = MergeTree() ORDER BY ts_ms",
];

#[derive(Serialize)]
struct SampleRow<'a> {
    ts_ms: i64,
    job_id: &'a str,
    container_id: &'a str,
    host: &'a str,
    pool: &'a str,
    service: &'a str,
    kind: &'a str,
    job_name: &'a str,
    source_project: &'a str,
    cpu_usage: f64,
    memory_usage: u64,
    interval_ms: u64,
    reading_count: u32,
    final_sample: u8,
}

#[derive(Serialize, Deserialize)]
struct UsageMinuteRow {
    ts_ms: u64,
    build: String,
    process_cpu_ms: u64,
    rss_mib: Option<u64>,
    threads: u64,
    open_connections: Option<u64>,
    queue_waiting: Option<u64>,
    queue_running: Option<u64>,
    payload_json: String,
}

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

    /// Ensure the `wrq_container_samples` and `wrq_runner_usage_minutes` tables exist.
    pub fn ensure_schema(&self) -> Result<()> {
        for ddl in CLICKHOUSE_SCHEMA_SQL {
            self.post_query(ddl, "")?;
        }
        Ok(())
    }

    /// Insert a batch of container resource samples in `JSONEachRow` format.
    pub fn insert_samples(&self, samples: &[Sample]) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut body = String::new();
        for sample in samples {
            let row = SampleRow {
                ts_ms: sample.ts_ms,
                job_id: &sample.container.job_id,
                container_id: &sample.container.container_id,
                host: sample.host.as_deref().unwrap_or(""),
                pool: sample.pool.as_deref().unwrap_or(""),
                service: sample.service.as_deref().unwrap_or(""),
                kind: sample.kind.as_deref().unwrap_or(""),
                job_name: sample.job_name.as_deref().unwrap_or(""),
                source_project: sample.source_project.as_deref().unwrap_or(""),
                cpu_usage: sample.cpu_usage,
                memory_usage: sample.memory_usage,
                interval_ms: sample.interval_ms.unwrap_or(0),
                reading_count: u32::try_from(sample.reading_count.unwrap_or(0)).unwrap_or(u32::MAX),
                final_sample: u8::from(sample.final_sample),
            };
            body.push_str(&serde_json::to_string(&row)?);
            body.push('\n');
        }
        self.post_query(
            "INSERT INTO wrq_container_samples FORMAT JSONEachRow",
            &body,
        )?;
        Ok(())
    }

    /// Insert one 1-minute runner usage rollup into `wrq_runner_usage_minutes`.
    pub fn insert_runner_usage(&self, full: &RunnerUsageMinute) -> Result<()> {
        let row = UsageMinuteRow {
            ts_ms: full.ts_ms,
            build: full.build.clone(),
            process_cpu_ms: full.process_cpu_ms,
            rss_mib: full.rss_mib,
            threads: full.threads,
            open_connections: full.open_connections,
            queue_waiting: full.queue_waiting,
            queue_running: full.queue_running,
            payload_json: serde_json::to_string(full)?,
        };
        let mut body = serde_json::to_string(&row)?;
        body.push('\n');
        self.post_query(
            "INSERT INTO wrq_runner_usage_minutes FORMAT JSONEachRow",
            &body,
        )?;
        Ok(())
    }

    /// Query the latest 1-minute runner usage rollup stored in ClickHouse.
    pub fn latest_runner_usage(&self) -> Result<Option<RunnerUsageMinute>> {
        let raw = self.post_query(
            "SELECT ts_ms, build, process_cpu_ms, rss_mib, threads, open_connections, \
             queue_waiting, queue_running, payload_json \
             FROM wrq_runner_usage_minutes ORDER BY ts_ms DESC LIMIT 1 FORMAT JSONEachRow",
            "",
        )?;
        let Some(line) = raw.lines().find(|line| !line.trim().is_empty()) else {
            return Ok(None);
        };
        let row: UsageMinuteRow =
            serde_json::from_str(line).context("decode ClickHouse runner usage row")?;
        let parsed: RunnerUsageMinute = serde_json::from_str(&row.payload_json)
            .context("decode ClickHouse runner usage payload_json")?;
        Ok(Some(parsed))
    }

    fn post_query(&self, query: &str, body: &str) -> Result<String> {
        let encoded_query: String = form_urlencoded::byte_serialize(query.as_bytes()).collect();
        let encoded_db: String =
            form_urlencoded::byte_serialize(self.config.database.as_bytes()).collect();
        let url = format!(
            "{}/?database={encoded_db}&query={encoded_query}",
            self.config.url
        );
        let mut req = self.agent.post(&url);
        if let Some(user) = &self.config.username {
            req = req.set("X-ClickHouse-User", user);
        }
        if let Some(pass) = &self.config.password {
            req = req.set("X-ClickHouse-Key", pass);
        }
        match req.send_string(body) {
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
