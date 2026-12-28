//! Keep upkeep timings off the admission lock and the coordinator's request loop.
use std::{
    io::{self, Write},
    sync::{mpsc, LazyLock},
    time::Instant,
};

static JOURNAL: LazyLock<mpsc::SyncSender<Record>> = LazyLock::new(|| {
    let (send, receive) = mpsc::sync_channel::<Record>(64);
    let _writer = wrq_runner::spawn_named("upkeep-journal", move || {
        for record in receive {
            let _written = record.write(&mut io::stderr());
        }
    });
    send
});

#[derive(Clone, Copy)]
struct Stamp {
    ms: u64,
    at: Instant,
}

impl Stamp {
    fn now() -> Self {
        Self {
            ms: crate::service::now(),
            at: Instant::now(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Timing {
    pass: &'static str,
    start: Stamp,
}

enum Record {
    Start(Timing),
    End(Timing, Stamp, u128),
    Step(Timing, Stamp, &'static str),
}

impl Record {
    fn write(self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Start(t) => writeln!(out, "wrq: upkeep pass={:?} event=start ms={}", t.pass, t.start.ms),
            Self::End(t, end, lock_ms) => writeln!(out,
                "wrq: upkeep pass={:?} event=end start_ms={} end_ms={} elapsed_ms={} admission_write_lock_ms={lock_ms}",
                t.pass, t.start.ms, end.ms, end.at.duration_since(t.start.at).as_millis()),
            Self::Step(t, end, name) => writeln!(out,
                "wrq: upkeep pass={:?} step={name:?} start_ms={} end_ms={} elapsed_ms={}",
                t.pass, t.start.ms, end.ms, end.at.duration_since(t.start.at).as_millis()),
        }
    }
}

fn publish(send: &mpsc::SyncSender<Record>, record: Record) {
    // Diagnostics are best effort. Never wait for space or do I/O on a producer.
    let _queued = send.try_send(record);
}

impl Timing {
    pub(crate) fn start(pass: &'static str) -> Self {
        let timing = Self::steps(pass);
        publish(&JOURNAL, Record::Start(timing));
        timing
    }

    pub(crate) fn steps(pass: &'static str) -> Self {
        Self {
            pass,
            start: Stamp::now(),
        }
    }

    pub(crate) fn step(&mut self, name: &'static str) {
        let end = Stamp::now();
        publish(&JOURNAL, Record::Step(*self, end, name));
        self.start = end;
    }

    pub(crate) fn finish(self, lock_ms: u128) {
        publish(&JOURNAL, Record::End(self, Stamp::now(), lock_ms));
    }
}

#[cfg(test)]
#[path = "tests/upkeep_journal_tests.rs"]
mod tests;
