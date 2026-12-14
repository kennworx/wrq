//! Forward a growing engine log with bounded memory and a bounded final drain. A backed-up
//! logging sink must never hold the engine's timer or keep the supervisor process alive.
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::AsFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

pub(crate) struct Forwarder {
    finished: Arc<AtomicBool>,
    result: mpsc::Receiver<std::io::Result<()>>,
}

impl Forwarder {
    pub(crate) fn start(file: File) -> std::io::Result<Self> {
        let mut out = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
        let finished = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&finished);
        let (sender, result) = mpsc::sync_channel(1);
        crate::spawn_named("engine-output", move || {
            let result = forward(file, &mut out, &stopped);
            let _delivered = sender.send(result);
        });
        Ok(Self { finished, result })
    }

    /// The full log stays on disk. Stream output still blocked after 100 ms is abandoned when
    /// the supervisor process exits; the detached thread holds only one 16 KiB buffer.
    pub(crate) fn finish(self) -> bool {
        self.finished.store(true, Ordering::Release);
        !matches!(
            self.result.recv_timeout(Duration::from_millis(100)),
            Ok(Ok(()))
        )
    }
}

fn forward(mut file: File, out: &mut impl Write, finished: &AtomicBool) -> std::io::Result<()> {
    let mut bytes = [0; 16 * 1024];
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            if finished.load(Ordering::Acquire) {
                return out.flush();
            }
            std::thread::sleep(Duration::from_millis(10));
        } else {
            out.write_all(bytes.get(..count).expect("read count fits its buffer"))?;
        }
    }
}
