//! The buffers of ours that are alive, by the kind of memory they lie in and
//! by who made them (`VICTORY_BUFFER_CENSUS=1`; off: nothing is kept).
//!
//! The PC's memory shared with the card is RAM the system holds locked for
//! as long as a buffer in it lives, touched or not
//! (`procmem::tests::bench_what_host_buffers_cost`), and the system's
//! counters give its sum only. With the census on, every buffer whose making
//! tells [`crate::residency::placed`] stands here with its size, the class of
//! its heap and, once [`crate::host::name`] names it, its name up to the
//! first digit; a COM object left on the buffer as private data takes it out
//! again when the buffer is destroyed (as `book` does for the device-removed
//! report). [`report`] is said with the periodic "process memory" line.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{ID3D12Object, ID3D12Resource};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

use crate::residency::HeapClass;

/// Whether the census is kept (`VICTORY_BUFFER_CENSUS=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BUFFER_CENSUS").is_some_and(|v| v == "1"))
}

struct Entry {
    bytes: u64,
    class: HeapClass,
    name: Option<Box<str>>,
}

static LIVE: Mutex<Option<HashMap<u64, Entry>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Private data of a buffer in the census: its number here.
const NUMBER: GUID = GUID::from_u128(0x6f0c2b7e_31d4_4c58_9a6e_2d94b1e07a41);
/// Private data of a buffer in the census: the object released with it.
const GONE: GUID = GUID::from_u128(0x6f0c2b7e_31d4_4c58_9a6e_2d94b1e07a42);

fn with<T>(f: impl FnOnce(&mut HashMap<u64, Entry>) -> T) -> T {
    f(LIVE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

#[repr(C)]
struct Notice {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    id: u64,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}
static NOTICE: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    HRESULT(0x8000_4002_u32 as i32)
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Notice>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Notice>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Notice>());
            with(|live| live.remove(&gone.id));
        }
        left
    }
}

/// A buffer of `bytes` in a heap of `class` was made. (Told twice of one
/// buffer, the later telling stands: the first one's object is released as
/// the second takes its place.)
pub(crate) fn made(resource: &ID3D12Resource, bytes: u64, class: HeapClass) {
    if !on() {
        return;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed) + 1;
    with(|live| live.insert(id, Entry { bytes, class, name: None }));
    let notice = Box::into_raw(Box::new(Notice { methods: &NOTICE.0, references: AtomicU32::new(1), id }));
    // SAFETY: eight bytes of ours are copied by the call; `notice` is a COM
    // object of ours with one reference, which this drops: the buffer takes
    // its own, or (refused) the drop takes the entry out again.
    unsafe {
        let _ = resource.SetPrivateData(&NUMBER, 8, Some((&raw const id).cast()));
        let notice = IUnknown::from_raw(notice.cast());
        let _ = resource.SetPrivateDataInterface(&GONE, &notice);
    }
}

/// `object` is named `text` ([`crate::host::name`]): a buffer of the census
/// stands under it, up to its first digit, from now on.
pub(crate) fn named(object: &impl Interface, text: &str) {
    let Ok(object) = object.cast::<ID3D12Object>() else {
        return;
    };
    let (mut id, mut size) = (0u64, 8u32);
    // SAFETY: at most eight bytes of private data are written to `id`.
    if unsafe { object.GetPrivateData(&NUMBER, &raw mut size, Some((&raw mut id).cast())) }.is_err() || id == 0 {
        return;
    }
    let group = text.split(|c: char| c.is_ascii_digit()).next().unwrap_or("").trim_end();
    with(|live| {
        if let Some(entry) = live.get_mut(&id) {
            entry.name = Some(group.into());
        }
    });
}

/// What the system takes for a buffer of `bytes` made alone: whole steps of
/// 64 KiB.
fn taken(bytes: u64) -> u64 {
    bytes.max(1).next_multiple_of(64 << 10)
}

/// The buffers alive: for each class of memory their count, their bytes and
/// what the system takes for them, then the same by name (the most first).
pub(crate) fn report() -> String {
    const NAMES: [(HeapClass, &str); 6] = [
        (HeapClass::CpuVisible, "the PC's memory, write-back (custom)"),
        (HeapClass::Staging, "upload"),
        (HeapClass::Readback, "read back"),
        (HeapClass::MappedVram, "card memory the CPU maps"),
        (HeapClass::DeviceLocal, "the card's own"),
        (HeapClass::Other, "other"),
    ];
    let mut by: Vec<HashMap<String, [u64; 3]>> = (0..NAMES.len()).map(|_| HashMap::new()).collect();
    with(|live| {
        for entry in live.values() {
            let Some(class) = NAMES.iter().position(|(c, _)| *c == entry.class) else {
                continue;
            };
            let name = match &entry.name {
                Some(name) => name.to_string(),
                None => format!(
                    "(no name, {})",
                    match entry.bytes {
                        b if b < 64 << 10 => "under 64 KiB",
                        b if b < 1 << 20 => "64 KiB to 1 MiB",
                        b if b < 16 << 20 => "1 to 16 MiB",
                        _ => "16 MiB and more",
                    }
                ),
            };
            let sum = by[class].entry(name).or_default();
            sum[0] += 1;
            sum[1] += entry.bytes;
            sum[2] += taken(entry.bytes);
        }
    });
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let mut out = String::new();
    for (class, (_, what)) in NAMES.iter().enumerate() {
        if by[class].is_empty() {
            continue;
        }
        let mut names: Vec<(&String, &[u64; 3])> = by[class].iter().collect();
        names.sort_by_key(|(_, sum)| std::cmp::Reverse(sum[2]));
        let all = names.iter().fold([0u64; 3], |a, (_, s)| [a[0] + s[0], a[1] + s[1], a[2] + s[2]]);
        if !out.is_empty() {
            out += " | ";
        }
        out += &format!("{what}: {} buffers, {:.0} MB asked, {:.0} MB taken:", all[0], mb(all[1]), mb(all[2]));
        for (name, sum) in names.iter().take(14) {
            out += &format!(" [{name}] {} {:.1}/{:.1} MB,", sum[0], mb(sum[1]), mb(sum[2]));
        }
        out.pop();
    }
    if out.is_empty() { "none".into() } else { out }
}
