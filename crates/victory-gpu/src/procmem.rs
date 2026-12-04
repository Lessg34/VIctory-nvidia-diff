//! What holds the process's memory, said in the log every five seconds, in
//! every build.
//!
//! `copystat`'s memory lines (diagnostics builds) sort the process's memory
//! by what the layer's own counters say. This looks at the address space
//! itself (a walk with `VirtualQuery`) and splits the committed pages by
//! what they are:
//!
//! - private pages and pages of sections at console addresses (below 1 TiB:
//!   the title's own heaps and its page views, as `copystat`'s memory map
//!   takes them);
//! - private and mapped pages at host addresses (the layer's heap, thread
//!   stacks, the card's driver, our mapped files, DirectStorage's views);
//! - images (the title's executable, its libraries, the system's).
//!
//! Beside them the counters of what the layer holds in its own memory that
//! need no lock to read (translated shaders, shader containers, the pipeline
//! library's file, host copies of title memory, texture staging, upload
//! buffers held by lists, `XMemAlloc` blocks), which only the code that makes
//! them can say.
//!
//! The line is `process memory:`. What the system counts as private and the
//! census does not find at console addresses or in our counters is "unnamed"
//! there; the process heaps' retained free blocks can be asked for with
//! `VICTORY_PROCESS_HEAPS=1` (it walks the process heaps, which takes their
//! locks: off by default). The walk runs on a thread of its own, so a slow
//! one holds up no frame; `VICTORY_PROCESS_MEMORY=0` leaves the line out.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Console addresses lie below this; everything the host allocates, above.
const HOST: usize = 1 << 40;
/// The regions at host addresses named in the line, largest first.
const BIGGEST: usize = 4;

/// Blocks of the title's general allocator that are alive (`XMemAlloc`
/// without a hook of the title's own: the layer's heap), and their bytes.
static HEAP_BLOCKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Physical-memory sections made (`XMemAllocatePhysicalPages`), and the
/// bytes they reserve; their committed part is in the census.
static SECTIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// An `XMemAlloc` block of `size` bytes was made (`made`) or freed.
pub fn heap_block(size: usize, made: bool) {
    if made {
        HEAP_BLOCKS[0].fetch_add(1, Relaxed);
        HEAP_BLOCKS[1].fetch_add(size as u64, Relaxed);
    } else {
        HEAP_BLOCKS[0].fetch_sub(1, Relaxed);
        HEAP_BLOCKS[1].fetch_sub(size as u64, Relaxed);
    }
}

/// A section of physical pages of `bytes` bytes was made.
pub fn section_made(bytes: u64) {
    SECTIONS[0].fetch_add(1, Relaxed);
    SECTIONS[1].fetch_add(bytes, Relaxed);
}

/// What a committed region of the address space is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Private,
    Mapped,
    Image,
}

/// A committed region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Region {
    pub(crate) base: usize,
    pub(crate) size: u64,
    pub(crate) kind: Kind,
}

/// The committed bytes of the address space by owner.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Census {
    pub(crate) regions: u64,
    /// Private pages at console addresses, and at host addresses.
    pub(crate) private: [u64; 2],
    /// Pages of sections (or files) at console addresses, and at host ones.
    pub(crate) mapped: [u64; 2],
    pub(crate) image: u64,
    /// Private regions of exactly 32 MiB at host addresses: the slabs the NVIDIA driver records command lists into.
    pub(crate) slabs: u64,
    /// The largest regions at host addresses: address, bytes, kind.
    pub(crate) biggest: Vec<(usize, u64, Kind)>,
}

/// Sorts committed `regions` by owner; `in_title` says whether an address
/// is the title's (a console address).
pub(crate) fn tally(regions: impl IntoIterator<Item = Region>, in_title: impl Fn(usize) -> bool) -> Census {
    let mut c = Census::default();
    for r in regions {
        c.regions += 1;
        let title = r.kind != Kind::Image && in_title(r.base);
        match (r.kind, title) {
            (Kind::Private, true) => c.private[0] += r.size,
            (Kind::Private, false) => c.private[1] += r.size,
            (Kind::Mapped, true) => c.mapped[0] += r.size,
            (Kind::Mapped, false) => c.mapped[1] += r.size,
            (Kind::Image, _) => c.image += r.size,
        }
        if !title && r.kind == Kind::Private && r.size == 32 << 20 {
            c.slabs += 1;
        }
        if !title && r.kind != Kind::Image {
            let at = c.biggest.partition_point(|&(_, b, _)| b >= r.size);
            if at < BIGGEST {
                c.biggest.insert(at, (r.base, r.size, r.kind));
                c.biggest.truncate(BIGGEST);
            }
        }
    }
    c
}

/// The committed regions of this process, by a walk over the address space.
fn committed_regions() -> Vec<Region> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        // SAFETY: plain data the call fills in; it reads the address space's
        // bookkeeping, not the memory at `at`.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let read = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if read == 0 || info.RegionSize == 0 {
            break;
        }
        if info.State == MEM_COMMIT {
            let kind = match info.Type {
                MEM_PRIVATE => Some(Kind::Private),
                MEM_MAPPED => Some(Kind::Mapped),
                MEM_IMAGE => Some(Kind::Image),
                _ => None,
            };
            if let Some(kind) = kind {
                out.push(Region { base: info.BaseAddress as usize, size: info.RegionSize as u64, kind });
            }
        }
        match (info.BaseAddress as usize).checked_add(info.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    out
}

/// The process's memory in bytes: in physical memory, and committed
/// (private bytes).
pub(crate) fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

/// The PC's memory in bytes: physical memory free, and what is left to
/// commit.
pub(crate) fn system_memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullAvailPageFile)
}

/// What the process heaps hold: bytes allocated and bytes committed
/// (the difference is free but kept), and how many heaps.
fn heaps() -> (u64, u64, usize) {
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HEAP_SUMMARY, HeapSummary};
    // SAFETY: plain queries; the handle array is sized by the first call
    // (and some room for heaps made since).
    unsafe {
        let n = GetProcessHeaps(0, std::ptr::null_mut()) as usize;
        let mut handles = vec![std::ptr::null_mut(); n + 8];
        let n = (GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) as usize).min(handles.len());
        let (mut allocated, mut committed) = (0u64, 0u64);
        for &h in &handles[..n] {
            let mut s: HEAP_SUMMARY = std::mem::zeroed();
            s.cb = size_of::<HEAP_SUMMARY>() as u32;
            if HeapSummary(h, 0, &mut s) != 0 {
                allocated += s.cbAllocated as u64;
                committed += s.cbCommitted as u64;
            }
        }
        (allocated, committed, n)
    }
}

/// Whether the private memory at host addresses is listed by allocation, once a minute
/// (`VICTORY_PROCESS_REGIONS=1`; off by default). The layer's counters name its host copies and
/// its shaders; the rest of the private bytes at host addresses (6 to 8 GB of 20 in play on a
/// 16 GB PC, 2026-12-01) is the driver's, the allocator's and the process heaps', and only the
/// address space says how it is cut: many small allocations are a heap's, a few of hundreds of MiB
/// are the driver's or reserved arenas.
fn regions_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PROCESS_REGIONS").is_some_and(|v| v == "1"))
}

/// One allocation's committed private pages: its base, their bytes, the regions they are in, and
/// the protection of the first.
type Allocation = (usize, u64, u32, u32);

/// Sums committed private regions (allocation base, bytes, protection) by allocation.
fn by_allocation(regions: impl IntoIterator<Item = (usize, u64, u32)>) -> Vec<Allocation> {
    let mut all: std::collections::BTreeMap<usize, (u64, u32, u32)> = std::collections::BTreeMap::new();
    for (base, bytes, protection) in regions {
        let entry = all.entry(base).or_insert((0, 0, protection));
        entry.0 += bytes;
        entry.1 += 1;
    }
    all.into_iter().map(|(base, (bytes, regions, protection))| (base, bytes, regions, protection)).collect()
}

/// The committed private regions at host addresses: allocation base, bytes, protection.
fn host_private_regions() -> Vec<(usize, u64, u32)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut out = Vec::new();
    let mut at = HOST;
    loop {
        // SAFETY: plain data the call fills in; it reads the address space's bookkeeping.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let read = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if read == 0 || info.RegionSize == 0 {
            break;
        }
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
            out.push((info.AllocationBase as usize, info.RegionSize as u64, info.Protect));
        }
        match (info.BaseAddress as usize).checked_add(info.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    out
}

/// The text of the allocations' line: totals by size of allocation, and the largest.
fn regions_text(mut all: Vec<Allocation>) -> String {
    const MIB: u64 = 1 << 20;
    const EDGES: [(u64, &str); 6] =
        [(MIB, "under 1 MiB"), (4 * MIB, "1 to 4"), (16 * MIB, "4 to 16"), (64 * MIB, "16 to 64"), (256 * MIB, "64 to 256"), (u64::MAX, "256 and more")];
    let mut buckets = [(0u64, 0u64); 6];
    for &(_, bytes, _, _) in &all {
        let at = EDGES.iter().position(|&(edge, _)| bytes < edge).unwrap_or(5);
        buckets[at].0 += 1;
        buckets[at].1 += bytes;
    }
    let total: u64 = all.iter().map(|a| a.1).sum();
    let sizes: Vec<String> =
        EDGES.iter().zip(buckets).map(|(&(_, name), (n, bytes))| format!("{name}: {n} ({} MB)", bytes >> 20)).collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.1));
    let largest: Vec<String> = all
        .iter()
        .take(20)
        .map(|&(base, bytes, regions, protection)| format!("{base:#x} {} MB in {regions} (protection {protection:#x})", bytes >> 20))
        .collect();
    format!(
        "{} MB in {} allocations; by an allocation's committed MiB: {}; the largest: {}",
        total >> 20,
        all.len(),
        sizes.join(", "),
        largest.join(", ")
    )
}

/// Whether the line is made (`VICTORY_PROCESS_MEMORY=0`: not).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PROCESS_MEMORY").is_none_or(|v| v != "0"))
}

/// Starts the line on a thread of its own; called with the frame-rate
/// line's five-second part. A walk still running when the next is due is
/// not doubled.
pub(crate) fn line() {
    static WALKING: AtomicBool = AtomicBool::new(false);
    if !on() || WALKING.swap(true, Relaxed) {
        return;
    }
    let started = std::thread::Builder::new().name("victory-process-memory".into()).spawn(|| {
        log();
        WALKING.store(false, Relaxed);
    });
    if started.is_err() {
        WALKING.store(false, Relaxed);
    }
}

fn log() {
    static N: AtomicU64 = AtomicU64::new(0);
    static LISTED: AtomicU64 = AtomicU64::new(0);
    // (Every twelfth line: once a minute.)
    if regions_on() && LISTED.fetch_add(1, Relaxed).is_multiple_of(12) {
        tracing::info!(
            "process memory, private at host addresses by allocation (VICTORY_PROCESS_REGIONS=1): {}",
            regions_text(by_allocation(host_private_regions()))
        );
    }
    let started = std::time::Instant::now();
    let (working, private) = process_memory();
    let census = tally(committed_regions(), |at| at < HOST);
    let walked = started.elapsed();
    let mb = |b: u64| b >> 20;
    let (free, _) = system_memory();
    let [shaders, shader_bytes, translated, translated_bytes, library, saved, trimmed] = crate::pipeline::kept();
    let copies = crate::shadow::live_copies();
    let staging = crate::texture::live_staging_bytes();
    let blocks = crate::pool::host_blocks();
    let drained = crate::texture::drained();
    let windows = crate::shadow::windows_by_place();
    let rehomed = crate::shadow::rehomed();
    // (At the same instant as the counts above, to set one against the other.)
    let video = crate::host::host().and_then(|host| host.video_memory_groups()).unwrap_or_default();
    let [lists_held, lists_held_bytes] = [crate::host::ALIVE[6].load(Relaxed), crate::host::ALIVE[7].load(Relaxed)];
    let heap = [HEAP_BLOCKS[0].load(Relaxed), HEAP_BLOCKS[1].load(Relaxed)];
    let sections = [SECTIONS[0].load(Relaxed), SECTIONS[1].load(Relaxed)];
    // The pipeline library's file is mapped: file pages, not commit.
    let mapped_other = census.mapped[1].saturating_sub(library);
    // Ours, in the process's own commit. The texture staging and the upload
    // buffers are the card driver's (system memory it shares with the card).
    let ours = shader_bytes + translated_bytes + copies[1] + heap[1];
    let found = census.private[0] + ours;
    let seen = census.private[0] + census.private[1] + census.mapped[0] + mapped_other;
    let heaps = if std::env::var_os("VICTORY_PROCESS_HEAPS").is_some_and(|v| v != "0") {
        let (allocated, committed, n) = heaps();
        format!(
            "; the process's {n} heaps hold {} MB in blocks and {} MB committed ({} MB free but kept)",
            mb(allocated),
            mb(committed),
            mb(committed.saturating_sub(allocated))
        )
    } else {
        String::new()
    };
    let biggest: Vec<String> = census
        .biggest
        .iter()
        .map(|&(at, b, k)| format!("{at:#x} {} MB {}", mb(b), if k == Kind::Private { "private" } else { "mapped" }))
        .collect();
    tracing::info!(
        n = N.fetch_add(1, Relaxed) + 1,
        "process memory: {} MB private by the system ({} MB in memory), {} MB committed found by address in {} regions \
         ({} ms): at console addresses (the title's own) {} MB private and {} MB mapped ({} sections made, {} MB \
         reserved), at host addresses {} MB private (the layer's heap, stacks, the driver) and {} MB mapped (without the \
         pipeline library's file, {} MB), images {} MB; the PC has {} MB free | held by us, in the process: shader \
         containers {} ({} MB), translated shaders {} ({} MB host code), host copies of title memory {} ({} MB), XMem \
         heap blocks {} ({} MB); the pipeline library file {} MB, last save {} MB, {} MB let go from memory | in the \
         PC's memory shared with the card: staging of textures {} MB in blocks of {} MB ({} let go for their block to \
         be emptied, {} MB), blocks of upload buffers {} MB ({} MB taken) and of shared buffers {} MB ({} MB taken), \
         upload buffers held by lists {} ({} MB); windows of title memory: {} in card memory the CPU maps ({} MB), \
         {} with a side on the card ({} MB), {} in the PC's memory ({} MB), {} made again on the card since the \
         start ({} MB); as the system counts it now: the card's own {} MB, the PC's shared with the card {} MB | named \
         {} MB, unnamed {} MB of the private bytes; 32 MiB private slabs {}; largest at host addresses: {}{heaps}",
        mb(private),
        mb(working),
        mb(seen),
        census.regions,
        walked.as_millis(),
        mb(census.private[0]),
        mb(census.mapped[0]),
        sections[0],
        mb(sections[1]),
        mb(census.private[1]),
        mb(mapped_other),
        mb(library),
        mb(census.image),
        mb(free),
        shaders,
        mb(shader_bytes),
        translated,
        mb(translated_bytes),
        copies[0],
        mb(copies[1]),
        heap[0],
        mb(heap[1]),
        mb(library),
        mb(saved),
        mb(trimmed),
        mb(staging),
        mb(blocks[0][0]),
        drained[0],
        mb(drained[1]),
        mb(blocks[1][0]),
        mb(blocks[1][1]),
        mb(blocks[2][0]),
        mb(blocks[2][1]),
        lists_held,
        mb(lists_held_bytes),
        windows[0][0],
        mb(windows[0][1]),
        windows[1][0],
        mb(windows[1][1]),
        windows[2][0],
        mb(windows[2][1]),
        rehomed[0],
        mb(rehomed[1]),
        mb(video[0][1]),
        mb(video[1][1]),
        mb(found),
        mb(private.saturating_sub(found)),
        census.slabs,
        if biggest.is_empty() { "none".to_owned() } else { biggest.join(", ") },
    );
    if crate::bufcensus::on() {
        // (A host list and what it recorded lie in the PC's memory shared
        // with the card too, and in the process's heap: 256 lists of 4,000
        // copies took 170 MB of the one and 318 MB of the other,
        // `tests::bench_what_else_is_shared`.)
        tracing::info!(
            "buffers alive by the memory they lie in (VICTORY_BUFFER_CENSUS; the system counts {} MB in the PC's memory shared with the card and {} MB in the card's own; host lists alive {}, of them idle in the pool {}, preludes alive {}, allocators taken anew since the start {} and {} of preludes, idle lists destroyed {}): {}",
            mb(video[1][1]),
            mb(video[0][1]),
            crate::host::ALIVE[0].load(Relaxed),
            crate::list::idle_lists(),
            crate::host::PRELUDES_ALIVE.load(Relaxed),
            crate::host::ALLOCATOR_TRIMS[0].load(Relaxed),
            crate::host::ALLOCATOR_TRIMS[1].load(Relaxed),
            crate::list::TRIMMED_LISTS.load(Relaxed),
            crate::bufcensus::report()
        );
        if crate::allocshare::on() {
            let [alive, ready, open, unsent, waiting, made, resets, gone, leases] = crate::allocshare::counts();
            tracing::info!(
                "shared command allocators (VICTORY_ALLOCATOR_SHARE): {alive} alive, {ready} ready for a list, {open} with a list open, 
                 {unsent} with a list not sent yet, {waiting} waiting for their lists to run; since the start {made} made, {resets} 
                 resets, {gone} let go, {leases} lists opened"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(base: usize, size: u64, kind: Kind) -> Region {
        Region { base, size, kind }
    }

    /// Regions of one allocation are one entry, and the line sorts allocations by size.
    #[test]
    fn private_regions_are_summed_by_allocation() {
        const MIB: u64 = 1 << 20;
        let all = by_allocation([(0x10, 3 * MIB, 4), (0x10, 2 * MIB, 4), (0x20, 300 * MIB, 0x404), (0x30, 4096, 4)]);
        assert_eq!(all, vec![(0x10, 5 * MIB, 2, 4), (0x20, 300 * MIB, 1, 0x404), (0x30, 4096, 1, 4)]);
        let text = regions_text(all);
        assert!(text.starts_with("305 MB in 3 allocations"), "{text}");
        assert!(text.contains("under 1 MiB: 1 (0 MB)") && text.contains("4 to 16: 1 (5 MB)") && text.contains("256 and more: 1 (300 MB)"), "{text}");
        assert!(text.contains("the largest: 0x20 300 MB in 1 (protection 0x404), 0x10 5 MB in 2 (protection 0x4)"), "{text}");
    }

    #[test]
    fn regions_are_sorted_by_owner() {
        let title = |at: usize| (0x1000..0x9000).contains(&at);
        let c = tally(
            [
                region(0x1000, 10, Kind::Private),
                region(0x2000, 20, Kind::Mapped),
                region(0x10000, 30, Kind::Private),
                region(0x20000, 40, Kind::Mapped),
                region(0x30000, 50, Kind::Image),
                region(0x4000, 60, Kind::Image),
            ],
            title,
        );
        assert_eq!(c.private, [10, 30]);
        assert_eq!(c.mapped, [20, 40]);
        assert_eq!(c.image, 110, "an image is an image wherever it lies");
        assert_eq!(c.regions, 6);
    }

    #[test]
    fn the_largest_regions_at_host_addresses_are_named_in_order() {
        let c = tally((0..10).map(|i| region(0x10_0000 + i * 0x1000, (i as u64 % 5) * 7 + 1, Kind::Private)), |_| false);
        let sizes: Vec<u64> = c.biggest.iter().map(|b| b.1).collect();
        assert_eq!(sizes.len(), BIGGEST);
        assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
        assert_eq!(sizes[0], 29);
        let inside = tally([region(0x10, 1 << 30, Kind::Private)], |_| true);
        assert!(inside.biggest.is_empty(), "the title's own are not asked about");
    }

    /// What a host buffer of each kind costs when it is made, when every
    /// page of it has been written, and when our working set is emptied
    /// (what stays in RAM then is held locked): in the PC's free memory, in
    /// what is left to commit, in our working set and private bytes, and in
    /// the system's two groups of card memory. Ordinary memory first, as the
    /// reference.
    /// `cargo test -p victory-gpu --lib bench_what_host_buffers_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement on this PC's card: run with --ignored --nocapture"]
    fn bench_what_host_buffers_cost() {
        use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
        let Some(host) = crate::host::host() else { return };
        const SIZE: u64 = 1 << 30;
        let read = || {
            std::thread::sleep(std::time::Duration::from_millis(2000));
            let (ws, private) = process_memory();
            let (free, commit) = system_memory();
            let groups = host.video_memory_groups().unwrap_or_default();
            [free, commit, ws, private, groups[0][1], groups[1][1]].map(|b| (b >> 20) as i64)
        };
        let say = |what: &str, before: [i64; 6], after: [i64; 6]| {
            let d: Vec<i64> = before.iter().zip(&after).map(|(b, a)| a - b).collect();
            println!(
                "{what}: PC free {:+} MB, left to commit {:+}, working set {:+}, private {:+}, card {:+}, shared with the card {:+}",
                d[0], d[1], d[2], d[3], d[4], d[5]
            );
        };
        let empty = || {
            // SAFETY: our own process.
            unsafe {
                windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet(
                    windows_sys::Win32::System::Threading::GetCurrentProcess(),
                )
            };
            // (Time for the system to compress what it took.)
            std::thread::sleep(std::time::Duration::from_secs(6));
        };
        let start = read();
        let mut plain: Vec<u8> = Vec::new();
        plain.reserve_exact(SIZE as usize);
        say("ordinary memory, reserved", start, read());
        plain.resize(SIZE as usize, 0x5a);
        say("ordinary memory, written", start, read());
        empty();
        say("ordinary memory, working set emptied", start, read());
        std::hint::black_box(&plain);
        drop(plain);
        say("ordinary memory, let go", start, read());
        for kind in 0..4 {
            let name = ["upload", "shared (custom, write-back)", "card memory the CPU maps", "card memory"][kind];
            let start = read();
            let made: Option<(ID3D12Resource, *mut u8)> = match kind {
                0 => host.upload_buffer_own(SIZE),
                1 => host.shared_buffer_own(SIZE),
                2 => host.mapped_card_buffer(SIZE, false),
                _ => host.uav_buffer_now(SIZE).map(|b| (b, std::ptr::null_mut())),
            };
            let Some((buffer, data)) = made else {
                println!("{name}: not made");
                continue;
            };
            say(&format!("{name}, made"), start, read());
            if !data.is_null() {
                // SAFETY: the buffer's mapping, `SIZE` bytes.
                unsafe { std::ptr::write_bytes(data, 0x5a, SIZE as usize) };
                say(&format!("{name}, written"), start, read());
                empty();
                say(&format!("{name}, working set emptied"), start, read());
            }
            drop(buffer);
            say(&format!("{name}, let go"), start, read());
        }
    }

    /// Where the system puts upload buffers made one after the other: in the
    /// card's own memory, or in the PC's memory shared with the card (RAM it
    /// holds locked). In the game the first three blocks of texture staging
    /// went to the card and every later one to the PC's memory (run
    /// r-map-rehome, 2026-12-03).
    /// `cargo test -p victory-gpu --lib bench_where_upload_buffers_go -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement on this PC's card: run with --ignored --nocapture"]
    fn bench_where_upload_buffers_go() {
        let Some(host) = crate::host::host() else { return };
        let read = || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            let groups = host.video_memory_groups().unwrap_or_default();
            [groups[0][1], groups[1][1]].map(|b| (b >> 20) as i64)
        };
        let round = |what: &str, size: u64, n: usize, every: usize| {
            let mut held = Vec::new();
            let mut line = String::new();
            let start = read();
            let mut before = start;
            for i in 0..n {
                let Some(made) = host.upload_buffer_own(size) else {
                    line += &format!(" (none made at {i})");
                    break;
                };
                // SAFETY: the buffer's mapping, `size` bytes.
                unsafe { std::ptr::write_bytes(made.1, 0x5a, size as usize) };
                held.push(made);
                if (i + 1) % every == 0 {
                    let after = read();
                    line += &format!(" {}:{:+}/{:+}", i + 1, after[0] - before[0], after[1] - before[1]);
                    before = after;
                }
            }
            let end = read();
            println!(
                "{what}{n} upload buffers of {} KiB, card/shared MB at each step:{line}; in all: card {:+}, shared {:+}",
                size >> 10,
                end[0] - start[0],
                end[1] - start[1]
            );
            drop(held);
            std::thread::sleep(std::time::Duration::from_secs(2));
        };
        round("", 64 << 20, 24, 1);
        round("", 4 << 20, 128, 16);
        round("", 64 << 10, 2048, 256);
        // (As the windows of title memory do in the game.)
        let mapped = host.mapped_card_buffer(1 << 30, false);
        round(if mapped.is_some() { "with 1 GiB of card memory the CPU maps held: " } else { "(no card memory the CPU maps) " }, 64 << 20, 12, 1);
        drop(mapped);
        // (With the PC's own memory short, as it is in the game: 9 GiB written and held.)
        let (free, _) = system_memory();
        let take = free.saturating_sub(2 << 30).min(11 << 30) as usize;
        let mut plain: Vec<u8> = Vec::new();
        plain.reserve_exact(take);
        plain.resize(take, 0x5a);
        round(&format!("with {} MB of ordinary memory held ({} MB of the PC's free now): ", take >> 20, system_memory().0 >> 20), 64 << 20, 12, 1);
        std::hint::black_box(&plain);
    }

    /// What else than buffers the system counts in the PC's memory shared
    /// with the card: descriptor heaps, and command lists with what they
    /// recorded. (The census of buffers left some 520 MB of it unexplained
    /// at the house, run r-census of 2026-12-03.)
    /// `cargo test -p victory-gpu --lib bench_what_else_is_shared -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement on this PC's card: run with --ignored --nocapture"]
    fn bench_what_else_is_shared() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, ID3D12DescriptorHeap,
        };
        let Some(host) = crate::host::host() else { return };
        let read = || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let (ws, private) = process_memory();
            let (free, _) = system_memory();
            let groups = host.video_memory_groups().unwrap_or_default();
            [free, ws, private, groups[0][1], groups[1][1]].map(|b| (b >> 10) as i64)
        };
        let say = |what: &str, before: [i64; 5], after: [i64; 5]| {
            let d: Vec<f64> = before.iter().zip(&after).map(|(b, a)| (a - b) as f64 / 1024.0).collect();
            println!(
                "{what}: PC free {:+.1} MB, working set {:+.1}, private {:+.1}, card {:+.1}, shared with the card {:+.1}",
                d[0], d[1], d[2], d[3], d[4]
            );
        };
        for (what, kind, count, flags) in [
            ("a shader-visible view heap of 1,000,000", D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1_000_000u32, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE),
            ("a second shader-visible view heap of 1,000,000", D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1_000_000, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE),
            ("a view heap of 1,000,000 shaders do not see", D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1_000_000, D3D12_DESCRIPTOR_HEAP_FLAG_NONE),
            ("a shader-visible sampler heap of 2,048", D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, 2048, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE),
        ] {
            let before = read();
            // SAFETY: plain heap creation.
            let heap: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: count, Flags: flags, NodeMask: 0 })
            };
            match &heap {
                Ok(_) => say(what, before, read()),
                Err(e) => println!("{what}: not made ({e})"),
            }
            std::mem::forget(heap);
        }
        // Command lists with what they recorded, from none to many commands;
        // then let go, with work on the queue since (a driver frees behind
        // what runs), and once more after ten seconds.
        let (Some(from), Some(to)) = (host.uav_buffer_now(64 << 10), host.uav_buffer_now(64 << 10)) else { return };
        let start = read();
        for (n, copies) in [(512usize, 0u64), (512, 40), (512, 400), (256, 4000), (256, 4000)] {
            let before = read();
            let mut lists = Vec::new();
            for _ in 0..n {
                let Ok(list) = host.new_list() else { break };
                for i in 0..copies {
                    // SAFETY: recorded only, never run.
                    unsafe { list.list.CopyBufferRegion(&to, (i % 64) * 256, &from, (i % 64) * 256, 256) };
                }
                lists.push(list);
            }
            say(&format!("{} command lists of {copies} copies each, recorded", lists.len()), before, read());
            drop(lists);
            for _ in 0..8 {
                if let Ok(list) = host.new_list() {
                    list.close();
                    host.execute(&[&list]);
                }
            }
            say("    let go, and eight empty lists run since", before, read());
            say("    (all of it, since the first list)", start, read());
        }
        std::thread::sleep(std::time::Duration::from_secs(10));
        say("ten seconds later, since the first list", start, read());
    }

    /// What a command allocator and a command list cost each, apart: 512
    /// empty host lists took 348 MB of working set and 103 MB of the PC's
    /// memory shared with the card ([`bench_what_else_is_shared`]), and the
    /// game keeps some 1,600 of them.
    /// `cargo test -p victory-gpu --lib bench_what_a_command_list_costs -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement on this PC's card: run with --ignored --nocapture"]
    fn bench_what_a_command_list_costs() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_FLAG_NONE, D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12Device4,
            ID3D12GraphicsCommandList,
        };
        use windows::core::Interface;
        let Some(host) = crate::host::host() else { return };
        let read = || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let (ws, private) = process_memory();
            let (free, _) = system_memory();
            let groups = host.video_memory_groups().unwrap_or_default();
            [free, ws, private, groups[0][1], groups[1][1]].map(|b| (b >> 10) as i64)
        };
        let say = |what: &str, before: [i64; 5], after: [i64; 5]| {
            let d: Vec<f64> = before.iter().zip(&after).map(|(b, a)| (a - b) as f64 / 1024.0).collect();
            println!(
                "{what}: PC free {:+.1} MB, working set {:+.1}, private {:+.1}, card {:+.1}, shared with the card {:+.1}",
                d[0], d[1], d[2], d[3], d[4]
            );
        };
        const N: usize = 512;
        let Ok(device) = host.device.cast::<ID3D12Device4>() else { return };
        let start = read();
        let before = read();
        // SAFETY: plain object creation, here and below; nothing is run.
        let allocators: Vec<ID3D12CommandAllocator> =
            (0..N).filter_map(|_| unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.ok()).collect();
        say(&format!("{} command allocators alone", allocators.len()), before, read());
        let before = read();
        let lists: Vec<ID3D12GraphicsCommandList> = (0..N)
            .filter_map(|_| unsafe { device.CreateCommandList1(0, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_FLAG_NONE) }.ok())
            .collect();
        say(&format!("{} command lists made closed, with no allocator", lists.len()), before, read());
        let before = read();
        for (list, allocator) in lists.iter().zip(&allocators) {
            let _ = unsafe { list.Reset(allocator, None) };
        }
        say("  each reset onto an allocator of its own (open, nothing recorded)", before, read());
        let before = read();
        for list in &lists {
            let _ = unsafe { list.Close() };
        }
        say("  each closed", before, read());
        let before = read();
        for allocator in &allocators {
            let _ = unsafe { allocator.Reset() };
        }
        say("  the allocators reset", before, read());
        let before = read();
        drop(lists);
        say("  the lists let go, the allocators kept", before, read());
        // One list that records onto each allocator in turn, as a pool of
        // allocators with few lists would.
        let before = read();
        if let Ok(list) = unsafe { device.CreateCommandList1::<ID3D12GraphicsCommandList>(0, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_FLAG_NONE) } {
            for allocator in &allocators {
                let _ = unsafe { list.Reset(allocator, None) };
                let _ = unsafe { list.Close() };
            }
        }
        say("  one list reset onto each allocator in turn and closed", before, read());
        let before = read();
        drop(allocators);
        say("  the allocators let go", before, read());
        say("all of it", start, read());
    }

    /// What the host lists a game keeps cost, and what a frame's worth of them
    /// costs to record and send: to be run with `VICTORY_ALLOCATOR_SHARE=1` and
    /// without.
    /// `cargo test -p victory-gpu --lib bench_host_lists_as_a_game_keeps_them -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement on this PC's card: run with --ignored --nocapture"]
    fn bench_host_lists_as_a_game_keeps_them() {
        let Some(host) = crate::host::host() else { return };
        let read = || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let (ws, private) = process_memory();
            let groups = host.video_memory_groups().unwrap_or_default();
            [ws, private, groups[0][1], groups[1][1]].map(|b| (b >> 10) as i64)
        };
        let say = |what: &str, before: [i64; 4], after: [i64; 4]| {
            let d: Vec<f64> = before.iter().zip(&after).map(|(b, a)| (a - b) as f64 / 1024.0).collect();
            println!("{what}: working set {:+.1} MB, private {:+.1}, card {:+.1}, shared with the card {:+.1}", d[0], d[1], d[2], d[3]);
        };
        println!("allocators shared: {}", crate::allocshare::on());
        // 200 lists a frame, recorded 25 at a time and sent; each is reset
        // four frames after it was sent, as in the game, where it waits for
        // the card and for the bury lag. 200 more wait to be used.
        const FRAME: usize = 200;
        const LATER: usize = 4 * FRAME;
        const FRAMES: usize = 150;
        let start = read();
        let mut idle: Vec<crate::host::HostList> = Vec::new();
        let mut flying: std::collections::VecDeque<crate::host::HostList> = Default::default();
        let mut made = 0;
        for _ in 0..FRAME {
            if let Ok(list) = host.new_list() {
                list.close();
                list.park();
                idle.push(list);
                made += 1;
            }
        }
        say(&format!("{made} host lists idle"), start, read());
        let mut spent = std::time::Duration::ZERO;
        for _ in 0..FRAMES {
            for _ in 0..FRAME / 25 {
                let began = std::time::Instant::now();
                let mut batch = Vec::new();
                for _ in 0..25 {
                    let list = match idle.pop() {
                        Some(list) => {
                            list.unpark();
                            list
                        }
                        None => {
                            made += 1;
                            host.new_list().expect("host list")
                        }
                    };
                    batch.push(list);
                }
                // (All open at once, as the title's threads record.)
                for list in &batch {
                    for i in 0..400u32 {
                        // SAFETY: an open list; state alone, nothing is drawn.
                        unsafe {
                            list.list.OMSetStencilRef(i & 255);
                            list.list.OMSetBlendFactor(Some(&[i as f32; 4]));
                        }
                    }
                    list.close();
                }
                host.execute(&batch.iter().collect::<Vec<_>>());
                flying.extend(batch);
                while flying.len() > LATER {
                    let list = flying.pop_front().expect("a list");
                    list.park();
                    idle.push(list);
                }
                spent += began.elapsed();
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        println!("{made} host lists, {:.2} ms a frame of {FRAME}", spent.as_secs_f64() * 1e3 / FRAMES as f64);
        say("after the frames, since the start", start, read());
        println!("slots [alive, ready, open, unsent, waiting, made, resets, gone, leases]: {:?}", crate::allocshare::counts());
        drop((idle, flying));
        say("the lists let go, since the start", start, read());
    }

    #[test]
    fn a_walk_of_this_process_finds_what_it_holds() {
        let big = vec![1u8; 64 << 20];
        let c = tally(committed_regions(), |_| false);
        assert!(c.private[1] >= 64 << 20, "{} MB private", c.private[1] >> 20);
        assert!(c.image > 0);
        assert!(c.regions > 10);
        drop(big);
    }
}