//! Title memory committed at the first touch of each piece
//! (`VICTORY_LAZY_COMMIT_MB=<n>`: blocks of `n` MiB and more; off unless set).
//!
//! The title commits its heaps whole when it starts: on a Series S 1,162,
//! 1,277, 258 and 194 MB (posts 1, 3, 6 and 5 of its memory table), 3.1 GB of
//! private memory with the small ones. A console has that memory for the
//! title alone. Here it is commit the PC must find beside the card's, which
//! is charged to the process as well, and the process's private bytes are
//! what the stats panel shows as RAM. A map of the process 170 s into a world
//! (run d-diag, 2026-12-03, RTX 5070, 16 GB) found 1,823 MB of those 3,089 MB
//! committed and never touched: no page behind them, in memory or in the
//! page file, only the promise of one. 975 MB of them were in the block the
//! title asks for write-combined (post 3), 347 in post 1, 194 in post 5, all
//! of it, and 117 in post 6.
//!
//! With the switch the runtime reserves such a block, with its write watch,
//! and tells of it here ([`title_memory_lazy`]). A piece of it ([`piece`],
//! 64 KiB) is committed
//! - when an access to it faults, the title's or anyone's in the process:
//!   `crate::watch`'s handler asks [`fault`] before anything else, and the
//!   access is made again;
//! - before what reaches it through the kernel, which fails on such a page
//!   instead of faulting ([`commit`]): the calls of the title's that the
//!   runtime passes on with a buffer there (`crate::watch::kernel_writing`
//!   for file reads, [`title_memory_lazy_commit`] for the others the runtime
//!   wraps while the switch is set: file writes and the processors' list),
//!   and our own writes through the kernel (`crate::host`).
//!
//! So a page is committed by what touched it before, and the pages nothing
//! touched are the ones left out. A piece once committed stays so. Our own
//! reads through `crate::host` commit nothing: a piece nothing has touched
//! holds zeros, and they take it as such ([`runs`]), where before they made
//! pages of all they read.
//! No lock is taken for it: two threads that commit one piece at once both
//! succeed, and what the first wrote there by then stays (a commit over
//! committed pages changes nothing they hold).
//!
//! The write watch needs nothing: asked about a range with pieces that are
//! not committed, the kernel answers for the others, and a reset over them
//! is no error (tried on a reservation committed in part, 2026-12-03). To
//! the questions that take "reserved" for "the title gave this up" such a
//! block is committed ([`holds`], [`covers`], [`overlaps`]): `crate::watch`'s
//! `is_view`, `crate::texture`'s `committed`, `mapped_bytes` and
//! `wholly_unmapped`, `crate::hwrt`'s `readable_len`; and to the title's own
//! question ([`title_memory_lazy_block`]). Guards are for views and are not
//! asked for there (`is_view` says it is none).
//!
//! When the title gives up a part of such a block, the rest is committed and
//! the block is one like any other from then on ([`freed`]).
//!
//! The title is told what it was told before of what it uses
//! ([`title_memory_lazy_owed`]: it sizes what it streams from the process's
//! commit, asked once before its world).
//!
//! Not covered: a call of the title's that goes straight to Windows, and
//! from there into the kernel, with a buffer in a piece nothing has touched
//! yet; Windows then refuses the call. Of the title's 587 imports those
//! found to do so are wrapped (`ReadFile`, `fread`, `WriteFile`, `fwrite`,
//! `GetLogicalProcessorInformation`; DirectStorage is the runtime's); its
//! sockets reach loopback only (`victory-hle`'s `net`) and are left as they
//! are; the rest fill what they are given from user mode, which faults and
//! is taken here. `VICTORY_LAZY_COMMIT_ONLY_WC=1` keeps to blocks the title
//! asked for write-combined, which it fills from files and with its own
//! writes and hands to no such call.

use std::sync::Mutex;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize};

/// The most blocks kept this way at once (the title makes four of 194 MB
/// and more); one more is committed whole, as before.
const MOST: usize = 16;

struct Block {
    at: usize,
    end: usize,
    /// What its pages are committed as: the host's part of the protection
    /// the title asked for.
    protect: u32,
    /// A piece is `1 << shift` bytes.
    shift: u32,
    /// One bit a piece: committed here.
    done: Box<[AtomicU64]>,
    /// The bytes of those pieces.
    committed: AtomicU64,
}

impl Block {
    /// (A piece past the end counts as committed: nothing is to be done there.)
    fn is_done(&self, piece: usize) -> bool {
        self.done.get(piece / 64).is_none_or(|w| w.load(Relaxed) & 1 << (piece % 64) != 0)
    }

    /// Notes `piece` committed; whether no one had.
    fn note(&self, piece: usize) -> bool {
        let first = self.done.get(piece / 64).is_some_and(|w| w.fetch_or(1 << (piece % 64), Relaxed) & 1 << (piece % 64) == 0);
        if first {
            let (from, to) = self.bounds(piece, piece + 1);
            self.committed.fetch_add((to - from) as u64, Relaxed);
        }
        first
    }

    fn pieces(&self) -> usize {
        (self.end - self.at).div_ceil(1 << self.shift)
    }

    /// The addresses of pieces `[first, last)`.
    fn bounds(&self, first: usize, last: usize) -> (usize, usize) {
        (self.at + (first << self.shift), (self.at + (last << self.shift)).min(self.end))
    }
}

/// The blocks, leaked: a pointer read here is good for the life of the
/// process, whatever became of the block (the fault handler reads them with
/// no lock).
static BLOCKS: [AtomicPtr<Block>; MOST] = [const { AtomicPtr::new(std::ptr::null_mut()) }; MOST];

/// The lowest address and the highest end of any block ever kept: what lies
/// outside is asked nothing more (every fault and every kernel copy asks).
static LOW: AtomicUsize = AtomicUsize::new(usize::MAX);
static HIGH: AtomicUsize = AtomicUsize::new(0);

/// Held while a block is put on the list or taken off it.
static CHANGING: Mutex<()> = Mutex::new(());

/// Why pieces are committed with no fault ([`commit`]).
#[derive(Clone, Copy)]
pub(crate) enum Ahead {
    /// A call of the title's that the runtime passes to Windows with a
    /// buffer there, or that needs pages there.
    Call = 0,
    /// Our write into title memory.
    Write = 1,
}

/// Pieces committed since the start at a fault: of the title's code or any
/// other in the process, and of our own copies (`crate::safecopy`).
static AT_FAULT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Pieces committed with no fault, by [`Ahead`].
static AHEAD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Bytes our reads took as zeros from pieces not committed ([`runs`]).
static READ_AS_ZEROS: AtomicU64 = AtomicU64::new(0);
/// Faults sent back because another thread had just committed the piece.
static MET: AtomicU64 = AtomicU64::new(0);
/// Commits Windows refused.
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Whether the switch is set at all (`VICTORY_LAZY_COMMIT_MB`): asked of the
/// environment and said to no log, for what is decided before one is open
/// (which of the title's imports the runtime wraps).
pub fn lazy_commit_asked() -> bool {
    floor_from(std::env::var("VICTORY_LAZY_COMMIT_MB").ok().as_deref()).is_some()
}

fn floor_from(value: Option<&str>) -> Option<usize> {
    value?.trim().parse::<usize>().ok().filter(|&mb| mb != 0).map(|mb| mb.saturating_mul(1 << 20))
}

/// Whether a block of `len` bytes that the title commits whole is reserved
/// instead, its pieces committed at their first touch: one of
/// `VICTORY_LAZY_COMMIT_MB` MiB or more, and with
/// `VICTORY_LAZY_COMMIT_ONLY_WC=1` one the title asked for write-combined.
pub fn lazy_commit_wanted(len: usize, write_combined: bool) -> bool {
    static ASKED: std::sync::OnceLock<Option<(usize, bool)>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let floor = floor_from(std::env::var("VICTORY_LAZY_COMMIT_MB").ok().as_deref())?;
        let only_wc = std::env::var_os("VICTORY_LAZY_COMMIT_ONLY_WC").is_some_and(|v| v == "1");
        tracing::info!(
            from_mb = floor >> 20,
            piece_kb = piece() >> 10,
            only_wc,
            "title memory of this size and more is committed at the first touch of each piece (VICTORY_LAZY_COMMIT_MB)"
        );
        Some((floor, only_wc))
    });
    asked.is_some_and(|(floor, only_wc)| len >= floor && (write_combined || !only_wc))
}

/// The bytes committed at once: 64 KiB, the console's page, or
/// `VICTORY_LAZY_COMMIT_KB` (a power of two from 64 to 65536).
fn piece() -> usize {
    static BYTES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| piece_from(std::env::var("VICTORY_LAZY_COMMIT_KB").ok().as_deref()))
}

fn piece_from(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(64 << 10, |kb| kb.clamp(64, 64 << 10).next_power_of_two() << 10)
}

/// The runtime reserved `[at, at + len)` for the title, which asked for it
/// committed as `protect`: its pieces are committed from here on. Without
/// room in the list it is committed whole now, as it was asked. Whether the
/// title can use the block.
pub fn title_memory_lazy(at: usize, len: usize, protect: u32) -> bool {
    let Some(end) = at.checked_add(len).filter(|_| at != 0 && len != 0) else { return false };
    // The title's first touch may come before anything else needed the
    // handler (its heaps are made before its device).
    crate::watch::install();
    let shift = piece().trailing_zeros();
    let words = len.div_ceil(1 << shift).div_ceil(64);
    let block = Box::into_raw(Box::new(Block {
        at,
        end,
        protect,
        shift,
        done: (0..words).map(|_| AtomicU64::new(0)).collect(),
        committed: AtomicU64::new(0),
    }));
    // (Before the block can be found: [`find`] looks at these first.)
    LOW.fetch_min(at, Relaxed);
    HIGH.fetch_max(end, Relaxed);
    let kept = {
        let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
        BLOCKS.iter().any(|slot| slot.compare_exchange(std::ptr::null_mut(), block, AcqRel, Relaxed).is_ok())
    };
    if !kept {
        // SAFETY: made above and given to no slot.
        drop(unsafe { Box::from_raw(block) });
        let whole = commit_run(at, len, protect);
        tracing::warn!(at = format_args!("{at:#x}"), len, whole, "lazy commit: no room for another block: committed whole");
        return whole;
    }
    tracing::info!(
        at = format_args!("{at:#x}"),
        mb = len >> 20,
        protect = format_args!("{protect:#x}"),
        "title memory reserved, to be committed at the first touch of each piece"
    );
    true
}

/// The block in `slot`.
fn at_slot(slot: &AtomicPtr<Block>) -> Option<&'static Block> {
    // SAFETY: leaked, see `BLOCKS`.
    unsafe { slot.load(Acquire).as_ref() }
}

/// The block that holds `at`.
fn find(at: usize) -> Option<&'static Block> {
    if at < LOW.load(Relaxed) || at >= HIGH.load(Relaxed) {
        return None;
    }
    BLOCKS.iter().filter_map(at_slot).find(|block| (block.at..block.end).contains(&at))
}

/// Whether `at` is in a block kept this way: committed memory as far as the
/// title goes, whatever Windows says of the page.
pub(crate) fn holds(at: usize) -> bool {
    find(at).is_some()
}

/// Whether all of `[at, at + len)` is in one such block.
pub(crate) fn covers(at: usize, len: usize) -> bool {
    find(at).is_some_and(|block| at.checked_add(len).is_some_and(|end| end <= block.end))
}

/// Whether any of `[at, at + len)` is in such a block.
pub(crate) fn overlaps(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len);
    if len == 0 || at >= HIGH.load(Relaxed) || end <= LOW.load(Relaxed) {
        return false;
    }
    BLOCKS.iter().filter_map(at_slot).any(|block| at < block.end && end > block.at)
}

/// For the title's own question about `at` (`VirtualQuery`): the block kept
/// this way that holds it, first and last address and what it is committed
/// as. To the title all of it is committed so, as it asked.
pub fn title_memory_lazy_block(at: usize) -> Option<(usize, usize, u32)> {
    find(at).map(|block| (block.at, block.end, block.protect))
}

/// What the blocks kept this way hold of bytes not committed yet: what the
/// process would have committed more without the switch. For the figure the
/// title is told of what it uses, which is our process's commit
/// (`victory-hle`'s `xmem`): told the same as before, it sizes what it
/// streams as it did.
pub fn title_memory_lazy_owed() -> usize {
    BLOCKS.iter().filter_map(at_slot).map(|block| (block.end - block.at).saturating_sub(block.committed.load(Relaxed) as usize)).sum()
}

/// Commits `[at, at + len)`, pages of one reservation; whether Windows did.
/// A refusal for want of commit is the PC out of it, which Windows may mend
/// by growing the page file: asked again for two seconds before the access
/// is left to fail. Any other refusal (the block freed under us) stands.
fn commit_run(at: usize, len: usize, protect: u32) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_COMMITMENT_LIMIT, ERROR_NOT_ENOUGH_MEMORY, GetLastError};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, VirtualAlloc};
    for tries in 0..100 {
        // SAFETY: pages of a reservation of the title's that the runtime made for it.
        if !unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, protect) }.is_null() {
            return true;
        }
        // SAFETY: plain call.
        let error = unsafe { GetLastError() };
        if tries == 0 {
            let n = REFUSED.fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::error!(n, at = format_args!("{at:#x}"), len, error, "lazy commit: Windows refused to commit title memory");
            }
        }
        if !matches!(error, ERROR_COMMITMENT_LIMIT | ERROR_NOT_ENOUGH_MEMORY) {
            return false;
        }
        // SAFETY: gives the processor away for a while.
        unsafe { windows_sys::Win32::System::Threading::Sleep(20) };
    }
    false
}

/// Commits the pieces `[first, last)` of `block` that are not committed
/// yet, neighbours in one call; how many of them this call was the first to
/// commit, and whether all of them are committed now.
fn commit_pieces(block: &Block, first: usize, last: usize) -> (u64, bool) {
    let last = last.min(block.pieces());
    let (mut made, mut all) = (0, true);
    let mut piece = first;
    while piece < last {
        if block.is_done(piece) {
            piece += 1;
            continue;
        }
        let mut to = piece + 1;
        while to < last && !block.is_done(to) {
            to += 1;
        }
        let (from, until) = block.bounds(piece, to);
        if commit_run(from, until - from, block.protect) {
            made += (piece..to).filter(|&p| block.note(p)).count() as u64;
        } else {
            all = false;
        }
        piece = to;
    }
    (made, all)
}

thread_local! {
    /// The address of this thread's last fault that found its piece
    /// committed already, and how often in a row.
    static STALE: std::cell::Cell<(usize, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// An access to `at` by the code at `code` faulted. Whether it is to be
/// made again: its piece was not committed and is now, or another thread
/// committed it between this thread's fault and here (twice in a row for
/// one address at most: a fault there for another reason, a guard's, is
/// then the handler's as before).
pub(crate) fn fault(at: usize, code: usize) -> bool {
    let Some(block) = find(at) else { return false };
    let piece = (at - block.at) >> block.shift;
    if !block.is_done(piece) {
        let (made, all) = commit_pieces(block, piece, piece + 1);
        if made != 0 {
            AT_FAULT[usize::from(crate::safecopy::failing_exit(code).is_some())].fetch_add(1, Relaxed);
        }
        return all;
    }
    let (last, times) = STALE.get();
    let times = if last == at { times } else { 0 };
    STALE.set((at, times.saturating_add(1)));
    if times >= 2 {
        return false;
    }
    MET.fetch_add(1, Relaxed);
    true
}

/// Commits what `[at, at + len)` holds of pieces that are not committed
/// yet: before the kernel reads or writes there, which is no fault of a
/// thread's that the handler could take, and before anything else that
/// needs the pages to be there.
pub(crate) fn commit(at: usize, len: usize, why: Ahead) {
    let end = at.saturating_add(len);
    if len == 0 || at >= HIGH.load(Relaxed) || end <= LOW.load(Relaxed) {
        return;
    }
    for block in BLOCKS.iter().filter_map(at_slot) {
        let (from, to) = (at.max(block.at), end.min(block.end));
        if from < to {
            let (made, _) = commit_pieces(block, (from - block.at) >> block.shift, ((to - 1 - block.at) >> block.shift) + 1);
            AHEAD[why as usize].fetch_add(made, Relaxed);
        }
    }
}

/// For our reads of title memory: `f(at, len, there)` for `[at, at + len)`
/// in order, a run at a time; `there` is false for pieces of a block kept
/// this way that nothing has committed yet. They hold zeros, and the reader
/// takes them as such: no page is made for a copy of ours to read (before,
/// the first copy of a buffer the title had filled a part of touched all of
/// it, and every page of it was in memory or in the page file from then on).
/// Whether every call said yes.
///
/// A piece the title commits and writes between this and the reader's zeros
/// is one it wrote after the read, as far as the write watch goes: its page
/// is told as written at the next asking.
pub(crate) fn runs(at: usize, len: usize, mut f: impl FnMut(usize, usize, bool) -> bool) -> bool {
    let end = at.saturating_add(len);
    let (mut cursor, mut ok) = (at, true);
    while cursor < end {
        let Some(block) = find(cursor) else {
            // To the next block above, or the end.
            let next = BLOCKS.iter().filter_map(at_slot).map(|b| b.at).filter(|&start| start > cursor).min().map_or(end, |s| s.min(end));
            ok &= f(cursor, next - cursor, true);
            cursor = next;
            continue;
        };
        let stop = end.min(block.end);
        while cursor < stop {
            let piece = (cursor - block.at) >> block.shift;
            let there = block.is_done(piece);
            let mut to = piece + 1;
            while block.bounds(to, to).0 < stop && block.is_done(to) == there {
                to += 1;
            }
            let until = block.bounds(piece, to).1.min(stop);
            if !there {
                READ_AS_ZEROS.fetch_add((until - cursor) as u64, Relaxed);
            }
            ok &= f(cursor, until - cursor, there);
            cursor = until;
        }
    }
    ok
}

/// [`commit`] for the runtime: a call of the title's is about to reach
/// `[at, at + len)` through the kernel, to read it or to fill it, or to
/// change what its pages are.
pub fn title_memory_lazy_commit(at: usize, len: usize) {
    commit(at, len, Ahead::Call);
}

/// The title frees or decommits `[at, at + len)` (`len` 0: the allocation
/// at `at`), before Windows is asked to. A block that goes whole is kept no
/// longer, before its addresses can be other memory's. One the title gives
/// up a part of is committed where it was not yet and kept no longer either:
/// what is committed in it is the title's to say from then on.
pub(crate) fn freed(at: usize, len: usize) {
    let end = at.saturating_add(len.max(1));
    if at >= HIGH.load(Relaxed) || end <= LOW.load(Relaxed) {
        return;
    }
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    for slot in &BLOCKS {
        let Some(block) = at_slot(slot) else { continue };
        let whole = if len == 0 { at == block.at } else { at <= block.at && end >= block.end };
        let part = !whole && len != 0 && at < block.end && end > block.at;
        if !whole && !part {
            continue;
        }
        let mb = |bytes: u64| bytes >> 20;
        let (of, committed) = ((block.end - block.at) as u64, block.committed.load(Relaxed));
        if part {
            let (_, all) = commit_pieces(block, 0, block.pieces());
            tracing::warn!(
                block = format_args!("{:#x}", block.at),
                at = format_args!("{at:#x}"),
                len,
                all,
                was_mb = mb(committed),
                of_mb = mb(of),
                "lazy commit: the title gives up a part of a block: the rest committed, and the block kept so no longer"
            );
        } else {
            tracing::info!(at = format_args!("{at:#x}"), was_mb = mb(committed), of_mb = mb(of), "title memory committed at first touch: freed");
        }
        slot.store(std::ptr::null_mut(), Release);
    }
}

/// For the log, now and then: how much of the blocks is committed and by
/// what; `None` while there is no such block.
pub(crate) fn line() -> Option<String> {
    let (mut blocks, mut of, mut committed) = (0, 0u64, 0u64);
    for block in BLOCKS.iter().filter_map(at_slot) {
        blocks += 1;
        of += (block.end - block.at) as u64;
        committed += block.committed.load(Relaxed);
    }
    (blocks != 0).then(|| {
        let n = |c: &AtomicU64| c.load(Relaxed);
        format!(
            "title memory committed at first touch: {} of {} MB in {} blocks; pieces of {} KiB committed at a fault {} (in our own copies {}), ahead of a call of the title's {}, of our writes {}; our reads took {} MB as zeros from pieces not committed; faults that met a piece just committed {}; commits refused {}",
            committed >> 20,
            of >> 20,
            blocks,
            piece() >> 10,
            n(&AT_FAULT[0]) + n(&AT_FAULT[1]),
            n(&AT_FAULT[1]),
            n(&AHEAD[Ahead::Call as usize]),
            n(&AHEAD[Ahead::Write as usize]),
            n(&READ_AS_ZEROS) >> 20,
            n(&MET),
            n(&REFUSED),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualQuery,
    };

    fn state(at: usize) -> u32 {
        // SAFETY: plain data the query fills in.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        info.State
    }

    /// Around each test's block: the reservations of tests that run beside each other may be
    /// neighbours, and a neighbour's block would answer for the address before or after.
    const MARGIN: usize = 1 << 20;

    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    /// `len` bytes reserved with a write watch, a margin on either side.
    fn reserve(len: usize) -> usize {
        // SAFETY: a reservation of our own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len + 2 * MARGIN, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        base + MARGIN
    }

    fn release(at: usize) {
        // SAFETY: [`reserve`]'s own reservation.
        assert_ne!(unsafe { VirtualFree((at - MARGIN) as *mut _, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn the_switch_is_a_size_in_mib() {
        assert_eq!(floor_from(None), None);
        assert_eq!(floor_from(Some("0")), None);
        assert_eq!(floor_from(Some("x")), None);
        assert_eq!(floor_from(Some(" 64 ")), Some(64 << 20));
    }

    #[test]
    fn the_piece_is_the_consoles_page_unless_said() {
        assert_eq!(piece_from(None), 64 << 10);
        assert_eq!(piece_from(Some("2048")), 2 << 20);
        assert_eq!(piece_from(Some("100")), 128 << 10);
        assert_eq!(piece_from(Some("1")), 64 << 10);
        assert_eq!(piece_from(Some("x")), 64 << 10);
    }

    /// A block reserved with its write watch: a fault commits its piece and no other, the way
    /// ahead of the kernel commits a range's, the watch answers over all of it, and a freed
    /// block is asked no more.
    #[test]
    fn pieces_are_committed_at_their_first_touch() {
        const LEN: usize = 4 << 20;
        let at = reserve(LEN);
        assert!(title_memory_lazy(at, LEN, PAGE_READWRITE));
        let piece = piece();
        assert!(holds(at) && holds(at + LEN - 1) && !holds(at + LEN));
        assert!(covers(at + 100, LEN - 100) && !covers(at + 100, LEN));
        assert!(overlaps(at - 100, 101) && !overlaps(at - 100, 100) && overlaps(at + LEN - 1, 100) && !overlaps(at + LEN, 100));
        assert_eq!(title_memory_lazy_block(at + 77), Some((at, at + LEN, PAGE_READWRITE)));
        assert_eq!(state(at + 5 * piece), MEM_RESERVE);
        // A fault in the sixth piece.
        assert!(fault(at + 5 * piece + 123, 0));
        assert_eq!(state(at + 5 * piece), MEM_COMMIT);
        assert_eq!(state(at + 4 * piece), MEM_RESERVE);
        assert_eq!(state(at + 6 * piece), MEM_RESERVE);
        // SAFETY: committed above.
        unsafe { ((at + 5 * piece + 123) as *mut u8).write(7) };
        // Another fault there is one that met the piece committed: made again twice, then not ours.
        assert!(fault(at + 5 * piece + 123, 0));
        assert!(fault(at + 5 * piece + 123, 0));
        assert!(!fault(at + 5 * piece + 123, 0));
        // Ahead of the kernel: from the middle of the second piece to the start of the fourth.
        commit(at + piece + 100, 2 * piece, Ahead::Call);
        assert_eq!(state(at), MEM_RESERVE);
        assert_eq!(state(at + piece), MEM_COMMIT);
        assert_eq!(state(at + 3 * piece), MEM_COMMIT);
        assert_eq!(state(at + 4 * piece), MEM_RESERVE);
        // The write watch over the whole block, pieces not committed among them.
        let (mut found, mut count, mut granularity) = ([0usize; 16], 16usize, 0u32);
        // SAFETY: room for `count` addresses.
        let failed = unsafe {
            windows_sys::Win32::System::Memory::GetWriteWatch(1, at as *const _, LEN, found.as_mut_ptr().cast(), &mut count, &mut granularity)
        };
        assert_eq!(failed, 0);
        assert!(found[..count].contains(&((at + 5 * piece + 123) & !4095)));
        // What it kept is still there after other pieces came.
        // SAFETY: committed above.
        assert_eq!(unsafe { ((at + 5 * piece + 123) as *const u8).read() }, 7);
        let line = line().unwrap();
        assert!(line.contains("blocks; pieces of 64 KiB"), "{line}");
        freed(at, 0);
        assert!(!holds(at));
        assert!(!fault(at + 9 * piece, 0));
        assert_eq!(state(at + 9 * piece), MEM_RESERVE);
        release(at);
    }

    /// The handler is there for the title's own first touch: a write to a piece nothing
    /// committed goes through, and lands.
    #[test]
    fn a_write_to_a_piece_not_committed_goes_through() {
        const LEN: usize = 1 << 20;
        let at = reserve(LEN);
        assert!(title_memory_lazy(at, LEN, PAGE_READWRITE));
        let p = (at + 3 * piece() + 9) as *mut u8;
        // SAFETY: a piece of the block above: the fault commits it and the write is made again.
        unsafe { std::ptr::write_volatile(p, 41) };
        // SAFETY: committed by the write.
        assert_eq!(unsafe { std::ptr::read_volatile(p) }, 41);
        // SAFETY: another piece, read before anything wrote it: zeros.
        assert_eq!(unsafe { std::ptr::read_volatile((at + 7 * piece()) as *const u8) }, 0);
        assert_eq!(state(at + 3 * piece()), MEM_COMMIT);
        assert_eq!(state(at + 7 * piece()), MEM_COMMIT);
        assert_eq!(state(at + 8 * piece()), MEM_RESERVE);
        freed(at, 0);
        release(at);
    }

    /// The title decommits a part: the rest is committed first, and the block is the title's
    /// to keep count of from then on.
    #[test]
    fn a_block_given_up_in_part_is_committed_whole() {
        const LEN: usize = 1 << 20;
        let at = reserve(LEN);
        assert!(title_memory_lazy(at, LEN, PAGE_READWRITE));
        let piece = piece();
        freed(at + 2 * piece, piece);
        assert!(!holds(at));
        assert_eq!(state(at), MEM_COMMIT);
        assert_eq!(state(at + LEN - 1), MEM_COMMIT);
        // SAFETY: a committed part of our own reservation, as the title's call would follow.
        assert_ne!(unsafe { VirtualFree((at + 2 * piece) as *mut _, piece, MEM_DECOMMIT) }, 0);
        assert_eq!(state(at + 2 * piece), MEM_RESERVE);
        assert_eq!(state(at + 3 * piece), MEM_COMMIT);
        release(at);
    }
}
