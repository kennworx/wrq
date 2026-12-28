//! Thread-local allocation measurements for snapshot tests.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static BYTES: Cell<Option<isize>> = const { Cell::new(None) };
    static TOTAL: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[expect(
    clippy::let_underscore_must_use,
    reason = "TLS can be gone during thread teardown"
)]
fn allocated(size: usize) {
    let _ = TOTAL.try_with(|total| {
        if let Some((count, bytes)) = total.get() {
            total.set(Some((count + 1, bytes + size)));
        }
    });
}

pub(crate) fn measure<T>(f: impl FnOnce() -> T) -> (T, usize, usize, std::time::Duration) {
    TOTAL.with(|total| assert!(total.replace(Some((0, 0))).is_none()));
    let start = std::time::Instant::now();
    let value = f();
    let elapsed = start.elapsed();
    let (count, bytes) = TOTAL.with(|total| total.replace(None).unwrap());
    (value, count, bytes, elapsed)
}

fn count(delta: isize) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "TLS can be gone during thread teardown"
    )]
    let _ = BYTES.try_with(|bytes| {
        if let Some(current) = bytes.get() {
            let live = current + delta;
            bytes.set(Some(live));
            let _peak = PEAK.try_with(|peak| peak.set(peak.get().max(live)));
        }
    });
}

// SAFETY: all operations delegate their unchanged arguments to System.
#[expect(unsafe_code, reason = "the global allocator delegates to System")]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller provides a valid layout under GlobalAlloc's contract.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            count(layout.size().cast_signed());
            allocated(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-layout.size().cast_signed());
        // SAFETY: the caller supplies the allocation and its original layout.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller supplies a valid allocation, layout and new size.
        let result = unsafe { System.realloc(ptr, layout, size) };
        if !result.is_null() {
            count(size.cast_signed() - layout.size().cast_signed());
            allocated(size);
        }
        result
    }
}

pub(crate) struct Measurement;

pub(crate) fn start() -> Measurement {
    BYTES.with(|bytes| {
        assert!(bytes.get().is_none());
        bytes.set(Some(0));
    });
    PEAK.with(|peak| peak.set(0));
    Measurement
}

impl Measurement {
    pub(crate) fn finish_peak(self) -> isize {
        self.finish_with_peak().0
    }

    /// Return the peak and the net live bytes relative to the start of the measurement.
    pub(crate) fn finish_with_peak(self) -> (isize, isize) {
        (PEAK.with(Cell::get), self.finish())
    }

    #[expect(
        clippy::unused_self,
        reason = "consuming the measurement prevents reuse"
    )]
    pub(crate) fn finish(self) -> isize {
        BYTES.with(|bytes| bytes.replace(None).unwrap())
    }
}
