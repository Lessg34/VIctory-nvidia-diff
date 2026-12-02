//! The process's cold pages handed back to Windows while the PC is short of
//! memory (`VICTORY_TRIM_BELOW_MB`, off unless set).
//!
//! Most of what the process holds is touched once and not again: the
//! title's pages that streaming wrote, host copies made while the world
//! loaded, our records and the driver's. Windows trims a process like that
//! only when it is nearly out of memory, and then it does it in the middle of
//! a frame. On a 16 GB PC with the process at 18-19 GB private, free RAM
//! sits near 350 MB in play and the game freezes while the system pages. In
//! Leila the first mission on an RTX 2060 SUPER with 16 GB started with
//! 2.9 GB free and ran into frames of several seconds; standing in the world
//! with 18.1 GB in the working set, one trim gave the PC 6 GB more free, 3.2 GB
//! came back in the next 45 s and the frame rate did not move (27.4-27.6 fps
//! before and after, run mem-trim).
//!
//! A thread of its own ([`start`], from `crate::residency::refresh`) looks
//! every 2 s. While less than `VICTORY_TRIM_BELOW_MB` of the PC's memory is
//! available, at most once in 30 s and only after the working set grew 2 GiB
//! since the last trim, the pages are taken out of the working set; Leila's
//! launcher sets 1536. Run mem-trimauto trimmed every 30 s without the growth
//! gate, about a second of other threads' page faults each time, since much
//! of the memory in use is in no working set (the driver's memory shared
//! with the card, pages on their way to the page file).
//!
//! Gently by default ([`trim_gently`], `VICTORY_TRIM_GENTLE=0` for one
//! `EmptyWorkingSet` call, the one the F7 hard flush makes): one call took
//! 1-2 s in runs mem-trimauto and mem-fix with every page fault waiting, the
//! 5 s frame rates falling 28 to 20 fps and 32 to 25. `VirtualUnlock` of
//! pages that are not locked takes them out of the working set, 16 MiB a call
//! with a 2 ms pause after every 64 MiB or 256 calls, leaving out programs,
//! libraries, guard pages and write-combined memory (shared with the card;
//! the driver holds those pages anyway).
//!
//! Unlike Leila, unset is off rather than 8 GiB (patch 0055 then scaled that
//! default down to 2 GiB on 24 GB PCs and up, after a 32 GB PC was emptied
//! every 35 s, 5-9 GB a time, and read it back from the page file). Not to be
//! confused with `VICTORY_ALLOCATOR_TRIM`, which retires command allocators
//! and never touches the working set.
//!
//! (From tshadofr/Leila patches 0012 and 0055, by ALi (tshadofr) and mizzied.)

use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_WRITECOMBINE, VirtualQuery, VirtualUnlock,
};

const LOOK_EVERY: Duration = Duration::from_secs(2);
const TRIM_EVERY_S: u64 = 30;
const GROWTH_MB: u64 = 2048;
const SETTLE: Duration = Duration::from_secs(5);
const PIECE: usize = 16 << 20;
const PAUSE_BYTES: usize = 64 << 20;
const PAUSE_CALLS: u64 = 256;

/// `VICTORY_TRIM_BELOW_MB` in bytes; unset, unreadable or 0: never.
fn below() -> u64 {
    static BELOW: OnceLock<u64> = OnceLock::new();
    *BELOW.get_or_init(|| below_from(std::env::var("VICTORY_TRIM_BELOW_MB").ok().as_deref()))
}

fn below_from(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).map_or(0, |mb| mb.saturating_mul(1 << 20))
}

/// Starts the trimming thread once, if `VICTORY_TRIM_BELOW_MB` asks for it.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if below() == 0 {
        return;
    }
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("victory-trim".into()).stack_size(64 << 10).spawn(run) {
            tracing::warn!("working-set trim thread not started: {e}");
        }
    });
}

/// Whether a trim is due: the PC short of memory, the last trim
/// [`TRIM_EVERY_S`] ago at least, and the working set grown [`GROWTH_MB`]
/// past what it was once the last one settled.
fn due(available: u64, below: u64, since_last_s: Option<u64>, set_mb: u64, kept_mb: u64) -> bool {
    available < below && since_last_s.is_none_or(|s| s >= TRIM_EVERY_S) && set_mb >= kept_mb + GROWTH_MB
}

/// Whether a region's pages may leave the working set: committed, not a
/// program or library, not write-combined, not a guard page, accessible.
fn trimmable(state: u32, kind: u32, protect: u32) -> bool {
    state == MEM_COMMIT
        && kind != MEM_IMAGE
        && protect & (PAGE_WRITECOMBINE | PAGE_GUARD) == 0
        && protect & 0xff > PAGE_NOACCESS
}

/// Takes the process's trimmable pages ([`trimmable`]) out of its working set
/// a piece at a time. Returns the calls made.
fn trim_gently() -> u64 {
    let mut regions: Vec<(usize, usize)> = Vec::new();
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the size given.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let (base, len) = (m.BaseAddress as usize, m.RegionSize);
        if trimmable(m.State, m.Type, m.Protect) {
            regions.push((base, len));
        }
        match base.checked_add(len) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    let (mut calls, mut since_bytes, mut since_calls) = (0u64, 0usize, 0u64);
    for (base, len) in regions {
        let mut from = base;
        while from < base + len {
            let n = PIECE.min(base + len - from);
            // SAFETY: committed pages of this process that are not locked: the
            // call "fails" as documented and the pages leave the working set.
            unsafe { VirtualUnlock(from as *const _, n) };
            calls += 1;
            since_calls += 1;
            since_bytes += n;
            from += n;
            if since_bytes >= PAUSE_BYTES || since_calls >= PAUSE_CALLS {
                std::thread::sleep(Duration::from_millis(2));
                (since_bytes, since_calls) = (0, 0);
            }
        }
    }
    calls
}

fn run() {
    let below = below();
    let gently = crate::toggled!("VICTORY_TRIM_GENTLE");
    let mut last: Option<Instant> = None;
    let (mut kept_mb, mut trims) = (0u64, 0u64);
    loop {
        std::thread::sleep(LOOK_EVERY);
        let Some(status) = crate::residency::memory_status() else { continue };
        let set_mb = crate::inplace::working_set_mb();
        if !due(status.ullAvailPhys, below, last.map(|t| t.elapsed().as_secs()), set_mb, kept_mb) {
            continue;
        }
        let since_last_s = last.map(|t| t.elapsed().as_secs());
        let started = Instant::now();
        let (ok, calls) = if gently { (true, trim_gently()) } else { (crate::resource::empty_working_set(), 1) };
        let ms = started.elapsed().as_millis() as u64;
        let trimmed_mb = set_mb.saturating_sub(crate::inplace::working_set_mb());
        last = Some(Instant::now());
        trims += 1;
        std::thread::sleep(SETTLE);
        kept_mb = crate::inplace::working_set_mb();
        let after = crate::residency::physical_free();
        tracing::info!(
            trims,
            since_last_s = since_last_s.unwrap_or(0),
            gently,
            ok,
            ms,
            calls,
            trimmed_mb,
            working_set_before_mb = set_mb,
            working_set_5s_after_mb = kept_mb,
            free_before_mb = status.ullAvailPhys >> 20,
            free_5s_after_mb = after >> 20,
            below_mb = below >> 20,
            "working set trimmed: the PC was short of memory (VICTORY_TRIM_BELOW_MB)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_is_off_unless_set() {
        assert_eq!(below_from(None), 0);
        assert_eq!(below_from(Some("0")), 0);
        assert_eq!(below_from(Some("lots")), 0);
        assert_eq!(below_from(Some(" 1536 ")), 1536 << 20);
    }

    #[test]
    fn a_trim_waits_for_shortage_time_and_growth() {
        let below = 1536 << 20;
        assert!(due(350 << 20, below, None, 18_000, 0));
        assert!(!due(2048 << 20, below, None, 18_000, 0));
        assert!(!due(350 << 20, 0, None, 18_000, 0));
        assert!(!due(350 << 20, below, Some(29), 18_000, 0));
        assert!(due(350 << 20, below, Some(30), 18_000, 0));
        assert!(!due(350 << 20, below, Some(60), 18_000, 16_000));
        assert!(due(350 << 20, below, Some(60), 18_048, 16_000));
    }

    #[test]
    fn programs_guard_pages_and_shared_memory_stay() {
        use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEM_PRIVATE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE};
        assert!(trimmable(MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE));
        assert!(trimmable(MEM_COMMIT, MEM_MAPPED, PAGE_READWRITE));
        assert!(!trimmable(MEM_RESERVE, MEM_PRIVATE, PAGE_READWRITE));
        assert!(!trimmable(MEM_COMMIT, MEM_IMAGE, PAGE_EXECUTE_READ));
        assert!(!trimmable(MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE | PAGE_WRITECOMBINE));
        assert!(!trimmable(MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE | PAGE_GUARD));
        assert!(!trimmable(MEM_COMMIT, MEM_PRIVATE, PAGE_NOACCESS));
        assert!(!trimmable(MEM_COMMIT, MEM_PRIVATE, 0));
    }
}
