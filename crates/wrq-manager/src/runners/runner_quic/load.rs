//! Streams the latest CPU window on the authenticated handshake stream.
//! Each acknowledgement bounds the next sample's age without comparing host clocks.

use super::{read_frame, write_frame, Hello, Welcome, PROTOCOL_VERSION};
use anyhow::{ensure, Result};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use wrq_core::CpuLoads;

pub(crate) const CAP_LOAD: u64 = 1 << 2;
type Sample = Arc<(CpuLoads, Option<Instant>)>;
pub(crate) type Publisher = watch::Sender<Sample>;
pub(crate) type Samples = watch::Receiver<Sample>;
pub(crate) type LoadStream = (noq::SendStream, noq::RecvStream);

pub(crate) struct Reading {
    pub(crate) loads: CpuLoads,
    pub(crate) age: Duration,
    pub(crate) requested: Instant,
}

/// One slot per connection. Replacing a peer discards both the reading and idle permission.
pub(crate) type Inbox = Arc<Mutex<Slot>>;

#[derive(Default)]
pub(crate) struct Slot {
    pub(crate) reading: Option<Reading>,
    pub(crate) quiet: bool,
    review_at: Option<Instant>,
}

// Only managers that check before expiry can grant successive 2s gaps.
// An unrecognized credit on either version means report every sample.
const QUIET: u8 = 3;
const QUIET_PCT: u32 = 5;

impl Slot {
    fn receive(&mut self, reading: Reading, now: Instant) -> u8 {
        // The previous ACK bounds the window end. Allow another 2s gap only
        // with room for jitter, and check half a second before the 5s limit.
        let lag = now
            .duration_since(reading.requested)
            .saturating_add(reading.age);
        let quiet = self.quiet && !reading.loads.is_empty() && lag <= Duration::from_millis(2250);
        self.review_at = quiet.then(|| now + Duration::from_millis(4500).saturating_sub(lag));
        self.reading = Some(reading);
        if quiet {
            QUIET
        } else {
            1
        }
    }

    pub(crate) fn review_in(&self, now: Instant) -> Option<Duration> {
        // Do not re-arm an expired deadline or round a partial millisecond to zero.
        self.review_at?
            .checked_duration_since(now)
            .filter(|&wait| wait >= Duration::from_millis(1))
    }

    pub(crate) fn take(&mut self, idle: bool, config: &wrq_core::HostConfig) -> Option<Reading> {
        let limits = &config.admit_by_load;
        self.quiet = idle
            && (!limits.enabled
                || limits.admit_below_load_pct.min(limits.resume_pressure_pct) >= QUIET_PCT);
        self.reading.take()
    }
}

pub(crate) async fn handshake(
    (mut send, mut recv): LoadStream,
    hello: &Hello,
) -> Result<(Welcome, Option<LoadStream>)> {
    write_frame(&mut send, hello).await?;
    let welcome: Welcome = read_frame(&mut recv).await?;
    ensure!(
        welcome.protocol_version == PROTOCOL_VERSION,
        "unsupported manager protocol version {}",
        welcome.protocol_version
    );
    let stream = if welcome.capabilities & CAP_LOAD != 0 {
        Some((send, recv))
    } else {
        send.finish()?;
        None
    };
    Ok((welcome, stream))
}

pub(crate) async fn welcome(
    mut send: noq::SendStream,
    recv: noq::RecvStream,
    welcome: &Welcome,
) -> Result<Option<Inbox>> {
    let start = Instant::now();
    write_frame(&mut send, welcome).await?;
    if welcome.capabilities & CAP_LOAD == 0 {
        send.finish()?;
        return Ok(None);
    }
    let inbox = Inbox::default();
    tokio::spawn(receive((send, recv), Arc::clone(&inbox), start));
    Ok(Some(inbox))
}

async fn receive((mut send, mut recv): LoadStream, inbox: Inbox, mut requested: Instant) {
    while let Ok((loads, age)) = read_frame::<(CpuLoads, Duration)>(&mut recv).await {
        let credit = {
            let mut slot = inbox
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.receive(
                Reading {
                    loads,
                    age,
                    requested,
                },
                Instant::now(),
            )
        };
        requested = Instant::now();
        if send.write_all(&[credit]).await.is_err() {
            break;
        }
    }
}

fn redundant(previous: &Sample, loads: &CpuLoads, end: Instant) -> bool {
    let (before, Some(last)) = &**previous else {
        return false;
    };
    let gap = end.saturating_duration_since(*last);
    let quiet = 0.0..f64::from(QUIET_PCT);
    let idle = |[short, long]: [f64; 2]| short == 0.0 && long == 0.0;
    !gap.is_zero()
        && gap < Duration::from_millis(1250)
        && !loads.is_empty()
        && loads.len() == before.len()
        && loads.iter().zip(before).all(|((cpu, now), (id, old))| {
            cpu == id
                // Even a small change out of exact idle can remove the full-pool exception.
                && idle(*old) == idle(*now)
                && now.iter().zip(old).all(|(&a, &b)| {
                    quiet.contains(&a) && quiet.contains(&b) && (a-b).abs() <= 0.5
                })
        })
}

// Taking the last report consumes its permission to skip exactly one sample.
#[derive(Default)]
struct Cadence {
    previous: Option<Sample>,
}

impl Cadence {
    fn report(&mut self, sample: &Sample, credit: u8) -> Option<Instant> {
        let previous = self.previous.take();
        let (loads, end) = &**sample;
        let end = (*end)?;
        if credit == QUIET && previous.is_some_and(|last| redundant(&last, loads, end)) {
            return None;
        }
        self.previous = Some(Arc::clone(sample));
        Some(end)
    }
}

pub(crate) async fn publish((mut send, mut recv): LoadStream, samples: &mut Samples) -> Result<()> {
    let mut cadence = Cadence::default();
    let mut credit = [0];
    loop {
        samples.changed().await?;
        let sample = Arc::clone(&samples.borrow_and_update());
        if let Some(end) = cadence.report(&sample, credit[0]) {
            write_frame(&mut send, &(&sample.0, end.elapsed())).await?;
            // Only a transmitted reading advances the manager's age bound.
            recv.read_exact(&mut credit).await?;
        }
    }
}

#[cfg(test)]
#[path = "../tests/load_stream_tests.rs"]
mod tests;
