//! The title's cold pages handed back to Windows while the PC is short of
//! memory (`VICTORY_TRIM_BELOW_MB`, off unless set).
//!
//! Most of what the process holds is the title's memory, touched once and not
//! again: pages streaming wrote, data read while the world loaded. Windows
//! trims a process like that only when it is nearly out of memory, and then it
//! does it in the middle of a frame. On a 16 GB PC with the process at
//! 18-19 GB private, free RAM sits near 350 MB in play and the game freezes
//! while the system pages. In Leila the first mission on an RTX 2060 SUPER
//! with 16 GB started with 2.9 GB free and ran into frames of several
//! seconds; standing in the world with 18.1 GB in the working set, one trim
//! gave the PC 6 GB more free, 3.2 GB came back in the next 45 s and the frame
//! rate did not move (27.4-27.6 fps before and after, run mem-trim).
//!
//! A thread of its own ([`start`], from `crate::residency::refresh`) looks
//! every 2 s. While less than `VICTORY_TRIM_BELOW_MB` of the PC's memory is
//! available, at most once in 30 s and only after the working set grew 2 GiB
//! since the last trim, pages are taken out of the working set; Leila's
//! launcher sets 1536. Run mem-trimauto trimmed every 30 s without the growth
//! gate, about a second of other threads' page faults each time.
//!
//! Only the title's own private memory is trimmed ([`scan`]): allocations the
//! title made (`crate::watch::title_memory_allocated`), less every part opened
//! as a host heap (`crate::inplace::open`, the port's windows among them) and
//! less what the title asked for write-combined. Leila trimmed every private
//! region but programs and write-combined memory; on an RTX 2060 with
//! `VICTORY_INPLACE=3` (run T68, 2026-12-02) that trim gave back 5.1 GB and
//! 2 GB of free RAM with no freeze, and the device was lost moments later
//! (0x887A0005), the pages of heaps opened on process memory, upload and
//! readback buffers and the driver's own having left the working set with
//! the rest. Our heap, stacks, sections and everything the driver made stay;
//! each trim's line says how much of each was left alone.
//!
//! Gently by default ([`trim_gently`]): `VirtualUnlock` of pages that are not
//! locked takes them out of the working set, 16 MiB a call with a 2 ms pause
//! after every 64 MiB or 256 calls. `VICTORY_TRIM_GENTLE=0` makes one
//! `EmptyWorkingSet` call instead, the one the F7 hard flush makes: the whole
//! working set, GPU-visible pages included, and 1-2 s with every page fault
//! waiting in Leila's runs mem-trimauto and mem-fix (28 to 20 fps).
//!
//! Unlike Leila, unset is off rather than 8 GiB (patch 0055 then scaled that
//! default down to 2 GiB on 24 GB PCs and up, after a 32 GB PC was emptied
//! every 35 s, 5-9 GB a time, and read it back from the page file). Not to be
//! confused with `VICTORY_ALLOCATOR_TRIM`, which retires command allocators
//! and never touches the working set.
//!
//! (From tshadofr/Leila patches 0012 and 0055, by ALi (tshadofr) and mizzied.)

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_WRITECOMBINE,
    VirtualQuery, VirtualUnlock,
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

fn on() -> bool {
    below() != 0
}

/// Allocation bases of the title's private memory.
static TITLE: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

/// Process memory opened as a host heap: whole allocations by base, and
/// parts as `[start, end)`. Never forgotten: a heap outlives the title's free
/// until the last list that holds it is done.
static OPENED: Mutex<(BTreeSet<usize>, Vec<(usize, usize)>)> = Mutex::new((BTreeSet::new(), Vec::new()));

fn allocation_base(at: usize) -> Option<usize> {
    // SAFETY: plain data filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the size given.
    (unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } != 0).then_some(m.AllocationBase as usize)
}

pub(crate) fn title_allocated(at: usize) {
    if on()
        && let Some(base) = allocation_base(at)
    {
        TITLE.lock().unwrap_or_else(|e| e.into_inner()).insert(base);
    }
}

/// The title frees or decommits `[at, at + len)` (`len` 0: the allocation at
/// `at`): the allocations starting there are no longer trimmed.
pub(crate) fn title_freed(at: usize, len: usize) {
    if !on() {
        return;
    }
    let mut title = TITLE.lock().unwrap_or_else(|e| e.into_inner());
    let gone: Vec<usize> = title.range(at..=at.saturating_add(len)).copied().collect();
    for base in gone {
        title.remove(&base);
    }
}

pub(crate) fn opened_whole(base: usize) {
    if on() {
        OPENED.lock().unwrap_or_else(|e| e.into_inner()).0.insert(base);
    }
}

pub(crate) fn opened_part(at: usize, len: usize) {
    if on() {
        let range = (at, at.saturating_add(len));
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        if !opened.1.contains(&range) {
            opened.1.push(range);
        }
    }
}

/// Starts the trimming thread once, if `VICTORY_TRIM_BELOW_MB` asks for it.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !on() {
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

/// What a committed region is to the trim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// The title's private memory: trimmed, less [`subtract`]ed parts.
    Title,
    /// A title allocation opened whole as a host heap, or a part of one.
    InPlace,
    /// Title memory write-combined, guarded or not readable.
    TitleKept,
    /// Private memory that is not the title's: ours, stacks, the driver's
    /// (upload, readback and custom heaps).
    Other,
    Mapped,
    Image,
}

const CLASSES: usize = 6;
const CLASS_NAMES: [&str; CLASSES] = ["title", "in_place", "title_kept", "other_private", "mapped", "image"];

fn classify(kind: u32, protect: u32, title: bool, opened_whole: bool) -> Class {
    match kind {
        MEM_IMAGE => Class::Image,
        MEM_MAPPED => Class::Mapped,
        MEM_PRIVATE if title && opened_whole => Class::InPlace,
        MEM_PRIVATE if title && (protect & (PAGE_WRITECOMBINE | PAGE_GUARD) != 0 || protect & 0xff <= PAGE_NOACCESS) => {
            Class::TitleKept
        }
        MEM_PRIVATE if title => Class::Title,
        _ => Class::Other,
    }
}

/// `[start, end)` less the ranges `out` (sorted or not): the pieces left, and
/// the bytes taken out.
fn subtract(start: usize, end: usize, out: &[(usize, usize)]) -> (Vec<(usize, usize)>, usize) {
    let mut cuts: Vec<(usize, usize)> =
        out.iter().map(|&(a, b)| (a.max(start), b.min(end))).filter(|&(a, b)| a < b).collect();
    cuts.sort_unstable();
    let (mut pieces, mut taken, mut at) = (Vec::new(), 0, start);
    for (a, b) in cuts {
        if a > at {
            pieces.push((at, a));
        }
        if b > at {
            taken += b - a.max(at);
            at = b;
        }
    }
    if at < end {
        pieces.push((at, end));
    }
    (pieces, taken)
}

/// The pieces of the title's memory to trim, and the committed bytes left
/// alone, by [`Class`].
fn scan() -> (Vec<(usize, usize)>, [u64; CLASSES]) {
    let title = TITLE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (whole, mut out) = {
        let opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        (opened.0.clone(), opened.1.clone())
    };
    let in_place = out.len();
    out.extend(crate::shadow::write_combined_ranges().into_iter().map(|(a, b)| (a as usize, b as usize)));
    let (mut pieces, mut skipped) = (Vec::new(), [0u64; CLASSES]);
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the size given.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let (base, len, allocation) = (m.BaseAddress as usize, m.RegionSize, m.AllocationBase as usize);
        if m.State == MEM_COMMIT {
            let class = classify(m.Type, m.Protect, title.contains(&allocation), whole.contains(&allocation));
            if class == Class::Title {
                let (left, _) = subtract(base, base + len, &out[..in_place]);
                for (a, b) in left {
                    let (kept, taken) = subtract(a, b, &out[in_place..]);
                    skipped[Class::TitleKept as usize] += taken as u64;
                    pieces.extend(kept);
                }
                skipped[Class::InPlace as usize] += subtract(base, base + len, &out[..in_place]).1 as u64;
            } else {
                skipped[class as usize] += len as u64;
            }
        }
        match base.checked_add(len) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    (pieces, skipped)
}

/// Takes `pieces` out of the working set a piece at a time. Returns the
/// calls made.
fn trim_gently(pieces: &[(usize, usize)]) -> u64 {
    let (mut calls, mut since_bytes, mut since_calls) = (0u64, 0usize, 0u64);
    for &(start, end) in pieces {
        let mut from = start;
        while from < end {
            let n = PIECE.min(end - from);
            // SAFETY: committed pages of the title's that are not locked: the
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
        let (ok, calls, asked, skipped) = if gently {
            let (pieces, skipped) = scan();
            let asked: usize = pieces.iter().map(|&(a, b)| b - a).sum();
            (true, trim_gently(&pieces), asked as u64, skipped)
        } else {
            (crate::resource::empty_working_set(), 1, 0, [0; CLASSES])
        };
        let ms = started.elapsed().as_millis() as u64;
        let trimmed_mb = set_mb.saturating_sub(crate::inplace::working_set_mb());
        last = Some(Instant::now());
        trims += 1;
        std::thread::sleep(SETTLE);
        kept_mb = crate::inplace::working_set_mb();
        let after = crate::residency::physical_free();
        let left_alone = CLASS_NAMES
            .iter()
            .zip(skipped)
            .skip(1)
            .map(|(name, bytes)| format!("{name} {} MB", bytes >> 20))
            .collect::<Vec<_>>()
            .join(", ");
        tracing::info!(
            trims,
            since_last_s = since_last_s.unwrap_or(0),
            gently,
            ok,
            ms,
            calls,
            title_committed_mb = asked >> 20,
            trimmed_mb,
            working_set_before_mb = set_mb,
            working_set_5s_after_mb = kept_mb,
            free_before_mb = status.ullAvailPhys >> 20,
            free_5s_after_mb = after >> 20,
            below_mb = below >> 20,
            "working set trimmed: the PC was short of memory (VICTORY_TRIM_BELOW_MB); left alone, committed: {left_alone}"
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
    fn only_the_titles_plain_private_memory_is_trimmed() {
        use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_READWRITE};
        assert_eq!(classify(MEM_PRIVATE, PAGE_READWRITE, true, false), Class::Title);
        assert_eq!(classify(MEM_PRIVATE, PAGE_READWRITE, true, true), Class::InPlace);
        assert_eq!(classify(MEM_PRIVATE, PAGE_READWRITE, false, false), Class::Other);
        assert_eq!(classify(MEM_MAPPED, PAGE_READWRITE, true, false), Class::Mapped);
        assert_eq!(classify(MEM_IMAGE, PAGE_EXECUTE_READ, true, false), Class::Image);
        assert_eq!(classify(MEM_PRIVATE, PAGE_READWRITE | PAGE_WRITECOMBINE, true, false), Class::TitleKept);
        assert_eq!(classify(MEM_PRIVATE, PAGE_READWRITE | PAGE_GUARD, true, false), Class::TitleKept);
        assert_eq!(classify(MEM_PRIVATE, PAGE_NOACCESS, true, false), Class::TitleKept);
    }

    #[test]
    fn opened_parts_are_cut_out_of_a_region() {
        assert_eq!(subtract(0, 100, &[]), (vec![(0, 100)], 0));
        assert_eq!(subtract(0, 100, &[(40, 60)]), (vec![(0, 40), (60, 100)], 20));
        assert_eq!(subtract(0, 100, &[(50, 70), (90, 90), (60, 80)]), (vec![(0, 50), (80, 100)], 30));
        assert_eq!(subtract(10, 20, &[(0, 10), (20, 30)]), (vec![(10, 20)], 0));
        assert_eq!(subtract(10, 20, &[(0, 30)]), (vec![], 10));
    }
}
