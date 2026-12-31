//! Generated HTTP client transport for synchronous CLI calls.
use bytes::Bytes;
use std::{
    cell::RefCell,
    io::Read,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use wrq_api::client::{ByteStream, Transport, TransportError};
use wrq_core::UnixMillis;

static PROCESS_START: OnceLock<Instant> = OnceLock::new();

pub(crate) fn start_process_timing() {
    PROCESS_START.get_or_init(Instant::now);
}

#[derive(Clone)]
pub(crate) struct UreqTransport {
    agent: ureq::Agent,
    build_feed: bool,
    verdict_only: bool,
    timing: bool,
    startup: Duration,
    agent_time: Duration,
    stats: Option<Arc<Mutex<CallStats>>>,
}

impl UreqTransport {
    pub(crate) fn new(timeout: Duration) -> Self {
        #[cfg(test)]
        let timeout = deadline_fixture::scale(timeout);
        let timing = std::env::var("WRQ_TIMING").is_ok_and(|value| value == "1");
        let start = Instant::now();
        let builder = wrq_manager::http_tls::agent_builder()
            .timeout(timeout)
            .redirects(0);
        let agent = builder.build();
        let startup = PROCESS_START.get().map_or(Duration::ZERO, Instant::elapsed);
        Self {
            agent,
            build_feed: false,
            verdict_only: false,
            timing,
            startup,
            agent_time: start.elapsed(),
            stats: ACTIVE_STATS.with(|active| active.borrow().clone()),
        }
    }

    pub(crate) fn with_build_feed(mut self, enabled: bool) -> Self {
        self.build_feed = enabled;
        self
    }

    pub(crate) fn set_verdict_only(&mut self, enabled: bool) {
        self.verdict_only = enabled;
    }

    fn phase_line(&self, trust_before: Duration) -> String {
        format!(
            "wrq: timing startup_ms={:.3} trust_store_ms={:.3} agent_ms={:.3}",
            self.startup.as_secs_f64() * 1000.0,
            wrq_manager::http_tls::trust_store_time()
                .saturating_sub(trust_before)
                .as_secs_f64()
                * 1000.0,
            self.agent_time.as_secs_f64() * 1000.0
        )
    }
}

#[derive(Default)]
struct CallStats {
    count: u64,
    longest: Duration,
    job_elapsed: Option<Duration>,
    jobs: u64,
    pending: bool,
}

impl CallStats {
    fn record(&mut self, elapsed: Duration) {
        self.count = self.count.saturating_add(1);
        self.longest = self.longest.max(elapsed);
    }

    fn begin_job(&mut self) {
        if self.jobs == 0 {
            self.job_elapsed = Some(Duration::ZERO);
        }
        if self.pending {
            self.job_elapsed = None;
        }
        self.jobs = self.jobs.saturating_add(1);
        self.pending = true;
    }

    fn record_job(&mut self, submitted: UnixMillis, ended: Option<UnixMillis>) {
        let elapsed = ended
            .filter(|&end| submitted.as_millis() != 0 && end >= submitted)
            .map(|end| end.saturating_duration_since(submitted));
        self.job_elapsed = self
            .job_elapsed
            .and_then(|total| elapsed.and_then(|elapsed| total.checked_add(elapsed)));
        self.pending = false;
    }

    fn summary(&self) -> String {
        let jobs = if self.jobs > 1 {
            format!(" jobs={}", self.jobs)
        } else {
            String::new()
        };
        // Keep the millisecond report unavailable when the total exceeds its original range.
        let job_ms = self
            .job_elapsed
            .filter(|_| !self.pending)
            .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok());
        format!(
            "wrq: timing calls={} longest_ms={}{jobs} job_ms={}",
            self.count,
            self.longest.as_millis(),
            job_ms.map_or_else(|| "unavailable".to_owned(), |ms| ms.to_string())
        )
    }
}

// A command creates transports on its thread; their clones carry the recorder to lease renewal.
thread_local! {
    static ACTIVE_STATS: RefCell<Option<Arc<Mutex<CallStats>>>> = const { RefCell::new(None) };
}

pub(crate) struct CommandTiming {
    stats: Arc<Mutex<CallStats>>,
}

impl CommandTiming {
    pub(crate) fn start() -> Option<Self> {
        if !std::env::var("WRQ_TIMING").is_ok_and(|value| value == "1") {
            return None;
        }
        let stats = Arc::new(Mutex::new(CallStats::default()));
        ACTIVE_STATS.with(|active| *active.borrow_mut() = Some(stats.clone()));
        Some(Self { stats })
    }
}

impl Drop for CommandTiming {
    fn drop(&mut self) {
        ACTIVE_STATS.with(|active| *active.borrow_mut() = None);
        if let Ok(stats) = self.stats.lock() {
            eprintln!("{}", stats.summary());
        }
    }
}

pub(crate) fn begin_job_timing() {
    ACTIVE_STATS.with(|active| {
        if let Some(stats) = active.borrow().as_ref() {
            if let Ok(mut stats) = stats.lock() {
                stats.begin_job();
            }
        }
    });
}

pub(crate) fn record_job_timing(job: &wrq_manager::Job) {
    ACTIVE_STATS.with(|active| {
        if let Some(stats) = active.borrow().as_ref() {
            if let Ok(mut stats) = stats.lock() {
                stats.record_job(
                    UnixMillis::from_millis(job.submitted_ms),
                    job.ended_ms.map(UnixMillis::from_millis),
                );
            }
        }
    });
}

struct Timing {
    method: String,
    path: String,
    started: Instant,
    server: Option<String>,
    stats: Option<Arc<Mutex<CallStats>>>,
    transport: Option<UreqTransport>,
    trust_before: Duration,
}

impl Timing {
    fn new(request: &http::Request<Bytes>) -> Self {
        Self {
            method: request.method().to_string(),
            path: request.uri().path().to_owned(),
            started: Instant::now(),
            server: None,
            stats: None,
            transport: None,
            trust_before: wrq_manager::http_tls::trust_store_time(),
        }
    }

    fn line(&self, elapsed: Duration) -> String {
        format!(
            "wrq: timing {} {} total_ms={:.3} server_timing={}",
            self.method,
            self.path,
            elapsed.as_secs_f64() * 1000.0,
            self.server.as_deref().unwrap_or("unavailable")
        )
    }
}

impl Drop for Timing {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        if let Some(stats) = &self.stats {
            if let Ok(mut stats) = stats.lock() {
                stats.record(elapsed);
            }
        }
        if let Some(transport) = &self.transport {
            eprintln!("{}", transport.phase_line(self.trust_before));
        }
        eprintln!("{}", self.line(elapsed));
    }
}

#[cfg(test)]
#[path = "tests/http_transport_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/http_deadline_tests.rs"]
pub(crate) mod deadline_fixture;

impl Transport for UreqTransport {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the generated transport trait returns a future"
    )]
    async fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> Result<http::Response<ByteStream>, TransportError> {
        let mut timing = self.timing.then(|| {
            let mut timing = Timing::new(&request);
            timing.stats.clone_from(&self.stats);
            timing.transport = Some(self.clone());
            timing
        });
        let mut call = self
            .agent
            .request(request.method().as_str(), &request.uri().to_string());
        for (name, value) in request.headers() {
            call = call.set(name.as_str(), value.to_str().map_err(TransportError::new)?);
        }
        if request.headers().get(http::header::AUTHORIZATION).is_none() {
            if let Some(token) = crate::config::load_auth_token() {
                call = call.set("Authorization", &format!("Bearer {token}"));
            }
        }
        if request.uri().path().ends_with("/api/v1/client/replay") {
            if self.build_feed {
                call = call.set("wrq-build-feed", "1");
            }
            if self.verdict_only {
                call = call.set("wrq-verdict-only", "1");
            }
        }
        let reply = match call.send_bytes(request.body()) {
            Ok(reply) | Err(ureq::Error::Status(_, reply)) => reply,
            Err(ureq::Error::Transport(error)) => return Err(TransportError::new(error)),
        };
        if let Some(timing) = &mut timing {
            timing.server = reply.header("server-timing").map(str::to_owned);
        }
        let mut builder = http::Response::builder().status(reply.status());
        for name in reply.headers_names() {
            for value in reply.all(&name) {
                builder = builder.header(name.as_str(), value);
            }
        }
        let mut body = Vec::new();
        reply
            .into_reader()
            .take(16_777_217)
            .read_to_end(&mut body)
            .map_err(TransportError::new)?;
        if body.len() > 16_777_216 {
            return Err(TransportError::new("HTTP response exceeds 16 MiB"));
        }
        let stream: ByteStream = Box::pin(tokio_stream::once(Ok(Bytes::from(body))));
        builder.body(stream).map_err(TransportError::new)
    }
}
