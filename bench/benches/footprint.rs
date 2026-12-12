//! What each run costs besides time: how many allocations it makes, how
//! many bytes they ask for, the most it holds at once, and, for a stream,
//! how many bytes it reads. Every run of every operation, once, after a
//! first run that warms it up; printed as a Markdown table per operation.
//!
//! `cargo bench -p bench --bench footprint`, or with an operation's name
//! to report that one only.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use bench::{Operation, runs, samples, skip, take_bytes_read};

/// The system allocator, counting.
struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` with the caller's arguments; the
// counters only observe.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: as the caller's contract for `alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: as the caller's contract for `alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        grew(new_size);
        // SAFETY: as the caller's contract for `realloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: as the caller's contract for `dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// Counts an allocation of `size` bytes, and the peak it may set.
fn grew(size: usize) {
    ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    ALLOCATED.fetch_add(size, Ordering::Relaxed);
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// What one run cost.
struct Footprint {
    allocations: usize,
    allocated: usize,
    /// The most held at once, above what was held when the run started.
    peak: usize,
    read: u64,
}

/// Runs `run` once and returns what it cost, or its error.
fn measure(run: &dyn Fn() -> Result<(), String>) -> Result<Footprint, String> {
    take_bytes_read();
    let base = LIVE.load(Ordering::Relaxed);
    ALLOCATIONS.store(0, Ordering::Relaxed);
    ALLOCATED.store(0, Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    run()?;
    Ok(Footprint {
        allocations: ALLOCATIONS.load(Ordering::Relaxed),
        allocated: ALLOCATED.load(Ordering::Relaxed),
        peak: PEAK.load(Ordering::Relaxed).saturating_sub(base),
        read: take_bytes_read(),
    })
}

/// Bytes as KiB, to one decimal.
fn kib(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss, reason = "a figure for people to read")]
    let kib = bytes as f64 / 1024.0;
    format!("{kib:.1}")
}

fn main() {
    // `cargo bench` passes `--bench`; any other argument names operations.
    let wanted: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with("--"))
        .collect();
    let samples = samples();
    for operation in Operation::ALL {
        if !wanted.is_empty() && !wanted.iter().any(|w| w == operation.name()) {
            continue;
        }
        println!("\n### {}\n", operation.name());
        println!("| Sample | Library | Allocations | Allocated KiB | Peak KiB | Read KiB |");
        println!("|---|---|--:|--:|--:|--:|");
        for sample in &samples {
            for run in runs(operation, sample) {
                // The first run warms up what is set up once (lazy tables).
                if let Err(err) = (run.run)() {
                    skip(run.library, sample, &err);
                    continue;
                }
                let cost = match measure(&*run.run) {
                    Ok(cost) => cost,
                    Err(err) => {
                        skip(run.library, sample, &err);
                        continue;
                    }
                };
                let read = if cost.read == 0 {
                    "–".to_owned()
                } else {
                    kib(cost.read)
                };
                println!(
                    "| {} | {} | {} | {} | {} | {read} |",
                    sample.name,
                    run.library,
                    cost.allocations,
                    kib(cost.allocated as u64),
                    kib(cost.peak as u64),
                );
            }
        }
    }
}
