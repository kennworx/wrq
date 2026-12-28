//! Admission semaphore and rate diagnostics for `/api/v1/client/replay`.
//!
//! Bounds concurrent replay waits to 256 slots via a Tokio semaphore, rejects requests
//! carrying a body with 400 and saturated bursts with 503, and tracks per-peer minute
//! request/wait rollups plus slow-read diagnostics.
use crate::http;
use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::Response,
};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub(crate) const PATH: &str = "/api/v1/client/replay";
const CAPACITY: usize = 256;
pub(crate) const FULL: &str = r#"{"error":"too many waiting replay requests"}"#;
pub(crate) const UNEXPECTED_BODY: &str = r#"{"error":"replay takes no request body"}"#;

pub(crate) fn is_replay(method: &Method, path: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD) && path == PATH
}

pub(crate) fn bodyless(headers: &HeaderMap) -> bool {
    let has_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .is_some_and(|length| length > 0);
    let has_transfer_encoding = headers.contains_key(header::TRANSFER_ENCODING);
    let has_upgrade = headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("upgrade"));
    !has_length && !has_transfer_encoding && !has_upgrade
}

pub(crate) fn reject_body(started: Instant) -> Response {
    json_error_response(StatusCode::BAD_REQUEST, UNEXPECTED_BODY, started)
}

pub(crate) fn refuse_response(started: Instant) -> Response {
    json_error_response(StatusCode::SERVICE_UNAVAILABLE, FULL, started)
}

fn json_error_response(status: StatusCode, body: &'static str, started: Instant) -> Response {
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CONTENT_LENGTH, body.len())
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    if let Ok(value) = HeaderValue::from_str(&http::timing_value(started.elapsed())) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("server-timing"), value);
    }
    response
}

#[derive(Clone, Default)]
pub(crate) struct Parked(Arc<Mutex<(Duration, bool)>>);

impl Parked {
    fn get(&self) -> (Duration, bool) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn set(&self, duration: Duration, empty: bool) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (duration, empty);
    }
}

pub(crate) struct Dispatch {
    slots: Arc<Semaphore>,
    diagnostics: Arc<Diagnostics>,
}

#[derive(Default)]
struct Diagnostics {
    rates: Mutex<ReplayRates>,
    #[cfg(test)]
    last_parked: Mutex<Option<Duration>>,
}

impl Default for Dispatch {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(CAPACITY)),
            diagnostics: Arc::new(Diagnostics::default()),
        }
    }
}

impl Dispatch {
    pub(crate) fn try_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.slots).try_acquire_owned().ok()
    }

    pub(crate) fn record_direct(
        &self,
        peer: IpAddr,
        started: Instant,
        parked: &Parked,
        flush: bool,
    ) -> [Option<String>; 2] {
        self.diagnostics
            .record(Some(peer), started, parked.get(), flush)
    }

    pub(crate) fn report_refusal(&self, peer: Option<IpAddr>) {
        #[cfg(test)]
        {
            *self.diagnostics.last_parked.lock().unwrap() = Some(Duration::ZERO);
        }
        self.diagnostics.report_rate(peer, Instant::now(), false);
    }

    pub(crate) fn report_direct(&self, peer: Option<IpAddr>, started: Instant, parked: &Parked) {
        self.diagnostics.report(peer, started, parked.get());
    }

    #[cfg(test)]
    pub(crate) fn peer_counts(&self, peer: IpAddr) -> Option<(u64, u64)> {
        self.diagnostics
            .rates
            .lock()
            .unwrap()
            .peers
            .get(&Some(peer))
            .map(|&(_, requests, waits)| (requests, waits))
    }

    #[cfg(test)]
    pub(crate) fn all_slots_available(&self) -> bool {
        self.slots.available_permits() == CAPACITY
    }

    #[cfg(test)]
    pub(crate) fn reserve_remaining(&self) -> tokio::sync::OwnedSemaphorePermit {
        Arc::clone(&self.slots)
            .try_acquire_many_owned(u32::try_from(self.slots.available_permits()).unwrap())
            .unwrap()
    }

    #[cfg(test)]
    pub(crate) fn reserve_all(&self) -> tokio::sync::OwnedSemaphorePermit {
        Arc::clone(&self.slots)
            .try_acquire_many_owned(u32::try_from(CAPACITY).unwrap())
            .unwrap()
    }

    #[cfg(test)]
    pub(crate) fn last_parked(&self) -> Option<Duration> {
        *self.diagnostics.last_parked.lock().unwrap()
    }
}

impl Diagnostics {
    fn report(&self, client: Option<IpAddr>, started: Instant, parked: (Duration, bool)) {
        for line in self
            .record(client, started, parked, true)
            .into_iter()
            .flatten()
        {
            eprintln!("{line}");
        }
    }

    fn record(
        &self,
        client: Option<IpAddr>,
        started: Instant,
        (waited, empty): (Duration, bool),
        flush: bool,
    ) -> [Option<String>; 2] {
        #[cfg(test)]
        {
            *self.last_parked.lock().unwrap() = Some(waited);
        }
        let now = Instant::now();
        let elapsed = now.duration_since(started);
        let read_time = elapsed.saturating_sub(waited);
        let slow = read_time > http::SLOW_READ_THRESHOLD;
        let rate = self.rate_line(
            client,
            now,
            empty && !waited.is_zero() && !slow,
            flush,
            slow && !flush,
        );
        let individual = flush
            .then(|| http::slow_read_line(PATH, read_time))
            .flatten()
            .map(|line| format!("{line} total_ms={} client={client:?}", elapsed.as_millis()));
        [individual, rate]
    }

    fn report_rate(&self, client: Option<IpAddr>, now: Instant, suppressed: bool) {
        if let Some(line) = self.rate_line(client, now, suppressed, true, false) {
            eprintln!("{line}");
        }
    }

    fn rate_line(
        &self,
        client: Option<IpAddr>,
        now: Instant,
        suppressed: bool,
        flush: bool,
        omitted_slow_read: bool,
    ) -> Option<String> {
        self.rates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .line(client, now, suppressed, flush, omitted_slow_read)
    }
}

#[derive(Default)]
struct ReplayRates {
    peers: HashMap<Option<IpAddr>, (Instant, u64, u64)>,
    // Listener-wide so evicting a peer cannot erase omissions before a flush.
    omitted_slow_reads: u64,
}

impl ReplayRates {
    fn line(
        &mut self,
        client: Option<IpAddr>,
        now: Instant,
        suppressed: bool,
        flush: bool,
        omitted_slow_read: bool,
    ) -> Option<String> {
        if self.peers.len() >= 1024 && !self.peers.contains_key(&client) {
            if let Some(oldest) = self
                .peers
                .iter()
                .min_by_key(|(_, (at, ..))| *at)
                .map(|(key, _)| *key)
            {
                self.peers.remove(&oldest);
            }
        }
        self.omitted_slow_reads = self
            .omitted_slow_reads
            .saturating_add(u64::from(omitted_slow_read));
        let (at, requests, waits) = self.peers.entry(client).or_insert((now, 0, 0));
        // A busy writer delays the rollup, not the counter updates.
        let line = (flush && now.duration_since(*at) >= Duration::from_secs(60)).then(|| {
            *at = now;
            let mut line = format!(
                "wrq: HTTP replay rate client={client:?} requests_per_minute={} suppressed_empty_waits={}",
                std::mem::take(requests),
                std::mem::take(waits)
            );
            let omitted = std::mem::take(&mut self.omitted_slow_reads);
            if omitted != 0 {
                use std::fmt::Write as _;
                let _appended = write!(
                    line,
                    "; private replay listener omitted {omitted} slow-read lines"
                );
            }
            line
        });
        *requests = requests.saturating_add(1);
        *waits = waits.saturating_add(u64::from(suppressed));
        line
    }
}

#[cfg(test)]
#[path = "tests/replay_http_tests.rs"]
mod tests;
