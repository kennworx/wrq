//! Linux shortcut for an empty placement lease directory. Only a quiet watch
//! covering a successful scan can suppress a read, never the watchdog's next tick.

use super::{scan, Checks, Result};
use crate::clock;
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use std::{
    io,
    mem::MaybeUninit,
    os::{fd::OwnedFd, unix::fs::MetadataExt},
    path::Path,
    time::Duration,
};
use tokio::time::Instant;

#[cfg(test)]
#[path = "tests/watch_tests.rs"]
mod tests;

const RECONCILE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Scanner {
    active: bool,
    idle: Option<Idle>,
}

impl Scanner {
    pub(super) fn pass(&mut self, dir: &Path, checks: &mut Checks) -> Result<()> {
        let now = clock::instant();
        let mut idle = self.idle.take().filter(|watch| watch.unchanged(dir));
        if let Some(watch) = &mut idle {
            if now < watch.recheck {
                self.idle = idle;
                return Ok(());
            }
            watch.recheck = now + RECONCILE;
        } else if !self.active {
            // Arm before reading. If leases were present, wait for an empty pass
            // before trying again, so active scans never churn inotify instances.
            idle = Idle::arm(dir, now).ok();
        }
        self.active = !scan(dir, checks)?;
        if !self.active {
            self.idle = idle;
        }
        Ok(())
    }
}

struct Idle {
    fd: OwnedFd,
    stamp: (u64, u64, i64, i64),
    recheck: Instant,
}

impl Idle {
    fn arm(dir: &Path, now: Instant) -> io::Result<Self> {
        let stamp = Self::stamp(dir)?;
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        inotify::add_watch(
            &fd,
            dir,
            WatchFlags::ONLYDIR
                | WatchFlags::CREATE
                | WatchFlags::MOVED_TO
                | WatchFlags::DELETE_SELF
                | WatchFlags::MOVE_SELF,
        )?;
        Ok(Self {
            fd,
            stamp,
            recheck: now + RECONCILE,
        })
    }

    // An ancestor rename can rebind the path without notifying the watched inode.
    // Also check directory change time in case a publication event was missed.
    fn stamp(dir: &Path) -> io::Result<(u64, u64, i64, i64)> {
        let m = dir.metadata()?;
        Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
    }

    fn unchanged(&self, dir: &Path) -> bool {
        self.quiet() && Self::stamp(dir).is_ok_and(|stamp| stamp == self.stamp)
    }

    fn quiet(&self) -> bool {
        // Any event (including overflow, unmount or watch removal), EOF or
        // unexpected error discards the entire watch. Never drain a busy queue.
        let mut buf = [MaybeUninit::uninit(); 512];
        matches!(
            rustix::io::read(&self.fd, &mut buf[..]),
            Err(rustix::io::Errno::AGAIN)
        )
    }
}
