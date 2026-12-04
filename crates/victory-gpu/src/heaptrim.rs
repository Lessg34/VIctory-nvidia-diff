//! `VICTORY_HEAP_OPTIMIZE=<s>`: every so many seconds, the process's Windows
//! heaps give back the memory they keep and do not use.
//!
//! The graphics driver and Direct3D allocate from these heaps (2.3 GB in use
//! in play, `crate::heapcensus`), and what they free stays with the heap: some
//! 400 MB committed over what is in use, a good part of it pages of zeros in
//! RAM. `HeapSetInformation` with `HeapOptimizeResources` (Windows 8.1) has
//! every heap free its caches and decommit what nothing uses. With
//! `VICTORY_HEAP_COMPACT=1` the process's default heap is compacted as well
//! (its free blocks are merged and what they span is given back).
//!
//! Each round says in the log what it gave back and how long it took: a heap
//! may be locked for that time.

use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact, HeapSetInformation};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `HEAP_INFORMATION_CLASS`: `HeapOptimizeResources`.
const OPTIMIZE_RESOURCES: i32 = 3;

/// `HEAP_OPTIMIZE_RESOURCES_INFORMATION`.
#[repr(C)]
struct OptimizeResources {
    version: u32,
    flags: u32,
}

/// Seconds between rounds, from `VICTORY_HEAP_OPTIMIZE`.
fn every(value: Option<String>) -> Option<Duration> {
    value.and_then(|v| v.trim().parse::<u64>().ok()).filter(|&s| s > 0).map(Duration::from_secs)
}

/// Starts the thread of the rounds, at the first call, if they are asked for.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(every) = every(std::env::var("VICTORY_HEAP_OPTIMIZE").ok()) else {
            return;
        };
        let compact = std::env::var_os("VICTORY_HEAP_COMPACT").is_some_and(|v| v == "1");
        let _ = std::thread::Builder::new().name("victory-heap-trim".into()).spawn(move || {
            loop {
                std::thread::sleep(every);
                round(compact);
            }
        });
    });
}

/// The process's private bytes and working set, in MB.
fn memory() -> (u64, u64) {
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    ((c.PagefileUsage >> 20) as u64, (c.WorkingSetSize >> 20) as u64)
}

fn round(compact: bool) {
    let before = memory();
    let began = Instant::now();
    let info = OptimizeResources { version: 1, flags: 0 };
    // SAFETY: no heap handle (every heap of the process) and the structure the class takes, with its size.
    let ok = unsafe {
        HeapSetInformation(std::ptr::null_mut(), OPTIMIZE_RESOURCES, (&raw const info).cast(), size_of::<OptimizeResources>())
    } != 0;
    let optimized = began.elapsed();
    let middle = memory();
    let mut compacted = Duration::ZERO;
    if compact {
        let began = Instant::now();
        // SAFETY: the process's own heap.
        unsafe { HeapCompact(GetProcessHeap(), 0) };
        compacted = began.elapsed();
    }
    let after = memory();
    tracing::info!(
        ok,
        "heaps trimmed: {} MB private and {} MB in RAM less by the optimisation in {:.1} ms, {} MB and {} MB less by the compaction in {:.1} ms",
        before.0.saturating_sub(middle.0),
        before.1.saturating_sub(middle.1),
        optimized.as_secs_f64() * 1e3,
        middle.0.saturating_sub(after.0),
        middle.1.saturating_sub(after.1),
        compacted.as_secs_f64() * 1e3
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_come_only_when_asked_for() {
        assert_eq!(every(None), None);
        assert_eq!(every(Some("0".into())), None);
        assert_eq!(every(Some("x".into())), None);
        assert_eq!(every(Some(" 30 ".into())), Some(Duration::from_secs(30)));
    }

    /// The system takes both calls.
    #[test]
    fn a_round_runs() {
        round(true);
    }
}
