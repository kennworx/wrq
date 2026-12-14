//! Tokio-backed clock for monotonic instants, epoch milliseconds, and virtual-time tests.
//!
//! Anchors `tokio::time::Instant::now()` to `SystemTime` at first use so tests running
//! under `#[tokio::test(start_paused = true)]` can drive both instants and epoch
//! milliseconds deterministically via `tokio::time::advance` without wall-clock sleeps.

#[cfg(any(test, feature = "test-http", feature = "test-fixture"))]
use std::sync::OnceLock;
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant as StdInstant, SystemTime, UNIX_EPOCH},
};
use tokio::runtime::Handle;

#[cfg(any(test, feature = "test-http", feature = "test-fixture"))]
struct Anchor {
    epoch_ms: u64,
    tokio: tokio::time::Instant,
    std: StdInstant,
}

#[cfg(any(test, feature = "test-http", feature = "test-fixture"))]
static ANCHOR: OnceLock<Anchor> = OnceLock::new();
static OFF_RUNTIME_OFFSET_MS: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-http", feature = "test-fixture"))]
fn anchor() -> &'static Anchor {
    ANCHOR.get_or_init(|| {
        let epoch_ms = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        Anchor {
            epoch_ms,
            tokio: tokio::time::Instant::now(),
            std: StdInstant::now(),
        }
    })
}

/// Returns the current monotonic `tokio::time::Instant`.
///
/// Inside a paused Tokio runtime this reflects virtual time; outside a Tokio
/// runtime it falls back to the OS monotonic clock.
#[must_use]
pub fn instant() -> tokio::time::Instant {
    tokio::time::Instant::now()
}

/// Returns the current monotonic instant as a `std::time::Instant`.
///
/// Inside a paused Tokio runtime the returned value advances with
/// `tokio::time::advance`.
#[must_use]
pub fn std_instant() -> StdInstant {
    if Handle::try_current().is_ok() {
        tokio::time::Instant::now().into_std()
    } else {
        StdInstant::now() + Duration::from_millis(OFF_RUNTIME_OFFSET_MS.load(Ordering::Relaxed))
    }
}

/// Returns the current wall-clock epoch time in milliseconds.
///
/// Inside a Tokio runtime this is derived from `tokio::time::Instant::now()`
/// relative to the process anchor, so `tokio::time::advance` advances it
/// deterministically. Background threads outside a Tokio runtime also see
/// any offset recorded via [`record_off_runtime_advance`].
#[must_use]
pub fn now_ms() -> u64 {
    #[cfg(not(any(test, feature = "test-http", feature = "test-fixture")))]
    {
        u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    }
    #[cfg(any(test, feature = "test-http", feature = "test-fixture"))]
    {
        let base = anchor();
        let elapsed_ms = if Handle::try_current().is_ok() {
            u64::try_from(
                tokio::time::Instant::now()
                    .saturating_duration_since(base.tokio)
                    .as_millis(),
            )
            .unwrap_or(u64::MAX)
        } else {
            let real = u64::try_from(
                StdInstant::now()
                    .saturating_duration_since(base.std)
                    .as_millis(),
            )
            .unwrap_or(u64::MAX);
            real.saturating_add(OFF_RUNTIME_OFFSET_MS.load(Ordering::Relaxed))
        };
        base.epoch_ms.saturating_add(elapsed_ms)
    }
}

/// Records a virtual-time advance for background OS threads outside a Tokio runtime.
///
/// Call right alongside `tokio::time::advance(duration).await` in tests that
/// also drive non-Tokio background threads reading [`now_ms`].
pub fn record_off_runtime_advance(duration: Duration) {
    let ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    OFF_RUNTIME_OFFSET_MS.fetch_add(ms, Ordering::Relaxed);
}

/// Sleeps asynchronously using Tokio's timer.
pub async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await;
}

/// Sleeps synchronously using [`crate::io_runtime()`]'s Tokio timer.
pub fn sleep_blocking(duration: Duration) {
    crate::io_runtime::block_on_io(async move {
        tokio::time::sleep(duration).await;
    });
}
