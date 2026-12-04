//! `VICTORY_HEAP_CENSUS=<s>` (builds with `ab` or `diagnostics`): so many
//! seconds after the first present, what the process's Windows heaps hold.
//!
//! Our own code allocates with mimalloc in such a build (not with
//! `diagnostics`), so what is in these heaps is the graphics driver's,
//! Direct3D's and the libraries'. For each heap: what is in use, what is
//! committed, and the sizes that hold the most with what their first words
//! point into (an object's table of functions names its library). The heap is
//! locked while it is walked: the title stands still for some seconds, once.

use std::collections::BTreeMap;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Memory::{
    GetProcessHeaps, HEAP_SUMMARY, HeapLock, HeapSummary, HeapUnlock, HeapWalk, PROCESS_HEAP_ENTRY,
};

/// A block in use, as `HeapWalk` flags it.
const BUSY: u16 = 4;

/// Starts the census's thread at the first call, if it is asked for.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        // Seconds after the first present, `,` between several.
        let mut after: Vec<u64> =
            std::env::var("VICTORY_HEAP_CENSUS").unwrap_or_default().split([',', '+']).filter_map(|v| v.trim().parse().ok()).collect();
        if after.is_empty() {
            return;
        }
        after.sort_unstable();
        let _ = std::thread::Builder::new().name("victory-heap-census".into()).spawn(move || {
            let began = std::time::Instant::now();
            for at in after {
                std::thread::sleep(std::time::Duration::from_secs(at).saturating_sub(began.elapsed()));
                census();
            }
        });
    });
}

/// Of the blocks of one size: how many, and the first word of some of them.
#[derive(Default)]
struct Size {
    blocks: u64,
    words: [usize; 8],
}

fn census() {
    let mut heaps: [HANDLE; 512] = [std::ptr::null_mut(); 512];
    // SAFETY: room for as many handles as it is told of.
    let n = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) } as usize;
    let mb = |v: usize| v >> 20;
    use std::sync::atomic::Ordering::Relaxed;
    tracing::info!(
        "heap census: {} host lists alive, {} of them idle in the pool, {} preludes made; the title made {} lists; host pipelines {} made, {} loaded, {} kept for the library's end, {} shared, {} title pipelines drawn with",
        crate::host::ALIVE[0].load(Relaxed),
        crate::list::idle_lists(),
        crate::host::LISTS[1].load(Relaxed),
        crate::list::TITLE_LISTS.load(Relaxed),
        crate::pipeline::library_counts()[0],
        crate::pipeline::library_counts()[1],
        crate::pipeline::library_counts()[2],
        crate::pipeline::library_counts()[3],
        crate::pipeline::library_counts()[4]
    );
    for (i, &heap) in heaps.iter().take(n.min(512)).enumerate() {
        // SAFETY: plain data with its size set.
        let mut sum: HEAP_SUMMARY = unsafe { std::mem::zeroed() };
        sum.cb = size_of::<HEAP_SUMMARY>() as u32;
        // SAFETY: a heap of this process and a sized structure.
        if unsafe { HeapSummary(heap, 0, &mut sum) } == 0 || mb(sum.cbCommitted) < 16 {
            continue;
        }
        let (sizes, took) = walk(heap);
        let blocks: u64 = sizes.values().map(|s| s.blocks).sum();
        tracing::info!(
            "heap census: heap {i} of {n}: {} MB in use in {blocks} blocks, {} MB committed, {} MB reserved (walked in {took} ms)",
            mb(sum.cbAllocated),
            mb(sum.cbCommitted),
            mb(sum.cbReserved)
        );
        // By size class (powers of two): the many small blocks the list below leaves out.
        let mut classes: BTreeMap<u32, (u64, u64)> = BTreeMap::new();
        for (size, s) in &sizes {
            let class = classes.entry(usize::BITS - size.leading_zeros()).or_default();
            class.0 += s.blocks;
            class.1 += *size as u64 * s.blocks;
        }
        let classes: Vec<String> =
            classes.iter().map(|(bits, (blocks, bytes))| format!("under {} B: {blocks} ({} MB)", 1u64 << bits, bytes >> 20)).collect();
        tracing::info!("heap census:   by size: {}", classes.join(", "));
        let mut most: Vec<(&usize, &Size)> = sizes.iter().collect();
        most.sort_by_key(|(size, s)| std::cmp::Reverse(**size as u64 * s.blocks));
        for (size, s) in most.into_iter().take(90) {
            let mut owners: Vec<String> = s.words.iter().filter_map(|&w| module(w)).collect();
            owners.sort();
            owners.dedup();
            tracing::info!(
                "heap census:   {} MB in {} blocks of {size} bytes, first words point into [{}]",
                (*size as u64 * s.blocks) >> 20,
                s.blocks,
                owners.join(" ")
            );
        }
    }
    tracing::info!("heap census: done");
}

/// The blocks in use of `heap` by size, and the milliseconds it took. Nothing
/// here may allocate from a Windows heap: ours is mimalloc.
fn walk(heap: HANDLE) -> (BTreeMap<usize, Size>, u128) {
    let started = std::time::Instant::now();
    let mut sizes: BTreeMap<usize, Size> = BTreeMap::new();
    // SAFETY: a heap of this process, unlocked below.
    if unsafe { HeapLock(heap) } == 0 {
        return (sizes, 0);
    }
    // SAFETY: plain data; a null `lpData` begins the walk.
    let mut e: PROCESS_HEAP_ENTRY = unsafe { std::mem::zeroed() };
    // SAFETY: the heap is locked and the entry is the walk's own.
    while unsafe { HeapWalk(heap, &mut e) } != 0 {
        if e.wFlags & BUSY == 0 {
            continue;
        }
        let s = sizes.entry(e.cbData as usize).or_default();
        if e.cbData >= 8 {
            // SAFETY: a block in use of at least eight bytes, the heap locked.
            s.words[(s.blocks % 8) as usize] = unsafe { e.lpData.cast::<usize>().read_unaligned() };
        }
        s.blocks += 1;
    }
    // SAFETY: locked above.
    unsafe { HeapUnlock(heap) };
    (sizes, started.elapsed().as_millis())
}

/// The file name of the module that holds `address`, if one does.
fn module(address: usize) -> Option<String> {
    let mut found = std::ptr::null_mut();
    // SAFETY: looks up the module holding the address, no reference taken.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut found,
        )
    };
    if ok == 0 || found.is_null() {
        return None;
    }
    let mut name = [0u16; 512];
    // SAFETY: room for as many characters as it is told of.
    let len = unsafe { GetModuleFileNameW(found, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..len.min(name.len())]);
    path.rsplit(std::path::MAIN_SEPARATOR).next().map(str::to_string)
}
