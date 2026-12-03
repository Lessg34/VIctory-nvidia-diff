//! Host command allocators shared among host lists
//! (`VICTORY_ALLOCATOR_SHARE=1`; off: each host list keeps an allocator of
//! its own, as before).
//!
//! A D3D12 command allocator costs nothing until a list is opened on it;
//! then, on an RTX 5070 with the driver of 2026-12, 0.67 MB of the
//! process's memory and 0.2 MB of the PC's memory shared with the card,
//! which the system keeps locked and the driver gives back only in part
//! (250 of 341 MB for 512 destroyed allocators) and, of the shared part,
//! nothing (`procmem::tests::bench_what_a_command_list_costs`). Every host
//! list had one: with 1,000 to 1,400 host lists alive, about a gigabyte for
//! lists that record a few hundred commands each.
//!
//! D3D12 lets any number of lists record into one allocator, one at a time,
//! and wants it reset only when none of them records and none is still to
//! run. So an allocator here is a slot that lists take in turn: a list takes
//! a [`Lease`] when it is opened ([`take`]), says when it is closed
//! ([`Lease::recorded`]) and when it has been sent to the card ([`sent`]:
//! from then on the slot may open the next list), and lets the lease go
//! where it reset its own allocator before, once its last submission has
//! finished. A slot takes no new list after [`lists_most`] of them or
//! [`open_ms`] after the first (its lists then finish close together and it
//! is not kept from its reset by one late list after the other), and is
//! reset when its last lease is gone, by the next list to take it.
//!
//! Why the next list waits for the one before to be sent: the commands of a
//! closed list lie in the allocator, and `ExecuteCommandLists` may patch
//! them ("the driver is free to patch the submitted command lists"). With
//! the wait, what an allocator sees is what every D3D12 program does on one
//! thread: record, close, execute, record the next into the same allocator.
//! `VICTORY_ALLOCATOR_SHARE=2` does not wait (the next list is opened as
//! soon as the one before is closed, which the rules allow as far as they
//! say: a closed list does not record): fewer slots, not yet tried.
//!
//! A lease let go while its list is still open (a host list dropped as it
//! records) leaves its slot unusable: the allocator is retired with the
//! slot's last lease, never reset under an open list.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12Device};
use windows::core::Interface;

/// 0: off. 1: lists share allocators, a slot's next list after the one
/// before was sent. 2: after it was closed.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("VICTORY_ALLOCATOR_SHARE").ok().as_deref().map(str::trim) {
            Some("1") => 1,
            Some("2") => 2,
            _ => 0,
        };
        if mode != 0 {
            tracing::info!(
                "host lists share command allocators (VICTORY_ALLOCATOR_SHARE={mode}): at most {} lists on one between two \
                 resets (VICTORY_ALLOCATOR_SHARE_LISTS), none after {} ms (VICTORY_ALLOCATOR_SHARE_MS); the next list on \
                 one {}",
                lists_most(),
                open_ms(),
                if mode == 1 { "once the one before was sent to the card" } else { "as soon as the one before is closed" }
            );
        }
        mode
    })
}

/// Whether host lists share command allocators.
pub(crate) fn on() -> bool {
    mode() != 0
}

/// The most lists opened on a slot between two resets
/// (`VICTORY_ALLOCATOR_SHARE_LISTS`, 1 to 1024; 8). 1: a slot is one
/// list's from its opening to its reset, as an allocator of its own was,
/// and only lists that wait to be used hold none.
///
/// Each list opened takes 0.2 MB of the locked memory from the allocator,
/// shared or not, until the reset; the rest is the allocator's. With 825
/// lists of which 800 wait to be reset (`procmem::tests::
/// bench_host_lists_as_a_game_keeps_them`), working set and locked part:
/// not shared 640 and 223 MB; 1 list 640 and 223; 2: 432 and 201; 4: 335 and
/// 198; 8: 302 and 211; 16: 316 and 248; 32: 382 and 326 (emptied too late).
fn lists_most() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_ALLOCATOR_SHARE_LISTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8u32).clamp(1, 1024)
    })
}

/// After this long since its first list a slot takes no new one until its
/// reset (`VICTORY_ALLOCATOR_SHARE_MS`, 0 to 10,000; 250): the lists of one
/// slot are then of the same moment, and done at about the same time.
fn open_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_ALLOCATOR_SHARE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250u64).min(10_000)
    })
}

/// A slot nobody took for this long goes, but for [`KEPT`] of them.
const IDLE_MS: u64 = 30_000;
const KEPT: usize = 8;

/// An allocator several lists record into, one after the other.
struct Slot<A> {
    allocator: A,
    /// Whose it is: the device's address (tests make several devices).
    device: usize,
    /// Leases alive: lists that record into it or may still run.
    users: u32,
    /// Lists opened on it since its reset.
    lists: u32,
    /// A list is open on it.
    recording: bool,
    /// The leases ([`Lease::serial`]) of its lists closed and not yet sent
    /// to the card, where the next list waits for that.
    unsent: Vec<u64>,
    /// It stands in [`Pool::ready`].
    ready: bool,
    /// A lease went while its list was open: never reset, retired with its
    /// last lease.
    spoilt: bool,
    /// When it was made, when its first list since its reset was opened, and
    /// when its last lease went ([`crate::host::now_ms`]).
    made: u64,
    first: u64,
    idle: u64,
}

/// What [`Pool::take`] found.
enum Taken<A> {
    /// A slot, taken: open the list on `allocator`, after resetting it if
    /// `reset` (the caller is alone with it).
    Slot { index: u32, serial: u64, allocator: A, reset: bool },
    /// None to take: make an allocator and [`Pool::insert`] it.
    None,
}

struct Pool<A> {
    slots: Vec<Option<Slot<A>>>,
    holes: Vec<u32>,
    /// Slots a list may be opened on: none open on them, none of theirs
    /// waiting to be sent, not full, not spoilt. The last put there is taken
    /// first: the slots in use stay few, the others grow idle and go.
    ready: Vec<u32>,
    /// The next lease's serial.
    serial: u64,
    /// [`lists_most`], [`open_ms`].
    most: u32,
    open_ms: u64,
    /// Whether a slot's next list waits for the one before to be sent.
    wait_sent: bool,
    /// After how long an allocator is replaced by a new one at its reset
    /// (`crate::host::allocator_trim`): it keeps the memory of the most its
    /// lists ever recorded between two resets.
    old_ms: Option<u64>,
}

impl<A: Clone> Pool<A> {
    const fn new() -> Pool<A> {
        Pool {
            slots: Vec::new(),
            holes: Vec::new(),
            ready: Vec::new(),
            serial: 1,
            most: 32,
            open_ms: 250,
            wait_sent: true,
            old_ms: None,
        }
    }

    fn slot(&mut self, index: u32) -> &mut Slot<A> {
        self.slots[index as usize].as_mut().expect("a lease names a slot that lives")
    }

    fn remove(&mut self, index: u32) -> A {
        let slot = self.slots[index as usize].take().expect("a slot removed once");
        if slot.ready {
            self.ready.retain(|&i| i != index);
        }
        self.holes.push(index);
        slot.allocator
    }

    fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial - 1
    }

    /// Slot `index` joins [`Pool::ready`] if a list may be opened on it now.
    fn offer(&mut self, index: u32, now: u64) {
        let (most, open_ms) = (self.most, self.open_ms);
        let slot = self.slot(index);
        let free = !slot.ready && !slot.recording && !slot.spoilt && slot.unsent.is_empty();
        if free && (slot.users == 0 || (slot.lists < most && now.saturating_sub(slot.first) <= open_ms)) {
            slot.ready = true;
            self.ready.push(index);
        }
    }

    /// A slot of `device` for a list to be opened on, taken; slots too old
    /// to be reset once more are put in `gone` on the way.
    fn take(&mut self, device: usize, now: u64, gone: &mut Vec<A>) -> Taken<A> {
        let (most, open_ms, old_ms) = (self.most, self.open_ms, self.old_ms);
        let mut at = self.ready.len();
        while at > 0 {
            at -= 1;
            let index = self.ready[at];
            if self.slot(index).device != device {
                continue;
            }
            self.ready.remove(at);
            let slot = self.slot(index);
            slot.ready = false;
            if slot.users > 0 {
                // Lists of an earlier moment are still to run: no new one
                // joins them (it stands ready again when they are done).
                if slot.lists >= most || now.saturating_sub(slot.first) > open_ms {
                    continue;
                }
            } else if slot.lists > 0 && old_ms.is_some_and(|old| now.saturating_sub(slot.made) > old) {
                gone.push(self.remove(index));
                continue;
            }
            let serial = self.next_serial();
            let slot = self.slot(index);
            let reset = slot.users == 0 && slot.lists > 0;
            if slot.users == 0 {
                (slot.lists, slot.first) = (0, now);
            }
            slot.users += 1;
            slot.lists += 1;
            slot.recording = true;
            return Taken::Slot { index, serial, allocator: slot.allocator.clone(), reset };
        }
        Taken::None
    }

    /// A new allocator, taken by the list it was made for: its slot and the
    /// lease's serial.
    fn insert(&mut self, allocator: A, device: usize, now: u64) -> (u32, u64) {
        let slot = Slot {
            allocator,
            device,
            users: 1,
            lists: 1,
            recording: true,
            unsent: Vec::new(),
            ready: false,
            spoilt: false,
            made: now,
            first: now,
            idle: now,
        };
        let serial = self.next_serial();
        let index = match self.holes.pop() {
            Some(index) => {
                self.slots[index as usize] = Some(slot);
                index
            }
            None => {
                self.slots.push(Some(slot));
                self.slots.len() as u32 - 1
            }
        };
        (index, serial)
    }

    /// The list of lease `serial`, opened on slot `index`, is closed.
    fn recorded(&mut self, index: u32, serial: u64, now: u64) {
        let wait_sent = self.wait_sent;
        let slot = self.slot(index);
        slot.recording = false;
        if wait_sent {
            slot.unsent.push(serial);
        } else {
            self.offer(index, now);
        }
    }

    /// The list of lease `serial` was sent to the card. (A lease that is
    /// gone, or sent before: nothing.)
    fn sent(&mut self, index: u32, serial: u64, now: u64) {
        let Some(slot) = self.slots.get_mut(index as usize).and_then(Option::as_mut) else {
            return;
        };
        let Some(at) = slot.unsent.iter().position(|&s| s == serial) else {
            return;
        };
        slot.unsent.swap_remove(at);
        self.offer(index, now);
    }

    /// Lease `serial` on slot `index` is gone, its list still open on the
    /// slot if `recording`. The allocator, if the slot goes with it: to be
    /// retired.
    fn release(&mut self, index: u32, serial: u64, recording: bool, now: u64) -> Option<A> {
        let slot = self.slot(index);
        slot.users -= 1;
        // (Closed and never sent: the next list does not wait for it.)
        if let Some(at) = slot.unsent.iter().position(|&s| s == serial) {
            slot.unsent.swap_remove(at);
        }
        if recording {
            slot.spoilt = true;
        }
        if slot.users == 0 {
            if slot.spoilt {
                return Some(self.remove(index));
            }
            slot.idle = now;
        }
        self.offer(index, now);
        None
    }

    /// The slots no list holds and none took for [`IDLE_MS`], but for the
    /// [`KEPT`] taken last.
    fn trim(&mut self, now: u64) -> Vec<A> {
        let idle: Vec<u32> = self
            .ready
            .iter()
            .copied()
            .filter(|&i| self.slots[i as usize].as_ref().is_some_and(|s| s.users == 0 && now.saturating_sub(s.idle) > IDLE_MS))
            .collect();
        let spare = idle.len().saturating_sub(KEPT);
        idle.into_iter().take(spare).map(|i| self.remove(i)).collect()
    }

    /// Slots alive; of them ready for a list, with a list open, with a
    /// closed list not yet sent, and waiting for their lists to run.
    fn census(&self) -> [u64; 5] {
        let mut c = [0u64; 5];
        for slot in self.slots.iter().flatten() {
            c[0] += 1;
            let state = if slot.ready {
                1
            } else if slot.recording {
                2
            } else if !slot.unsent.is_empty() {
                3
            } else {
                4
            };
            c[state] += 1;
        }
        c
    }
}

static POOL: Mutex<Pool<ID3D12CommandAllocator>> = Mutex::new(Pool::new());

/// Since the start: allocators made for the pool, resets, allocators let
/// go, leases taken.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pool() -> std::sync::MutexGuard<'static, Pool<ID3D12CommandAllocator>> {
    static SET: std::sync::Once = std::sync::Once::new();
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    SET.call_once(|| {
        pool.most = lists_most();
        pool.open_ms = open_ms();
        pool.wait_sent = mode() != 2;
        pool.old_ms = crate::host::allocator_trim().map(|s| s * 1000);
    });
    pool
}

fn let_go(gone: Vec<ID3D12CommandAllocator>) {
    COUNTS[2].fetch_add(gone.len() as u64, Ordering::Relaxed);
    // (Their lists have run; retired all the same, as an allocator taken
    // anew is: behind the submissions still in the air.)
    gone.into_iter().for_each(crate::host::retire);
}

/// A list's hold on a shared allocator, from its opening until its last
/// submission has finished.
pub(crate) struct Lease {
    index: u32,
    serial: u64,
    allocator: ID3D12CommandAllocator,
    /// The list is open on the allocator.
    recording: AtomicBool,
}

/// Names a lease to [`sent`], on whatever thread sends its list.
#[derive(Clone, Copy)]
pub(crate) struct Ticket {
    index: u32,
    serial: u64,
}

impl Lease {
    /// The allocator the list is to be opened on (a new list made on it, or
    /// the list reset to it), by the thread that took the lease.
    pub(crate) fn allocator(&self) -> &ID3D12CommandAllocator {
        &self.allocator
    }

    /// Whether the list is still open, as far as the lease was told.
    pub(crate) fn recording(&self) -> bool {
        self.recording.load(Ordering::Acquire)
    }

    /// The list is closed. (Said once more: nothing.)
    pub(crate) fn recorded(&self) {
        if self.recording.swap(false, Ordering::AcqRel) {
            pool().recorded(self.index, self.serial, crate::host::now_ms());
        }
    }

    pub(crate) fn ticket(&self) -> Ticket {
        Ticket { index: self.index, serial: self.serial }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let recording = *self.recording.get_mut();
        let gone = pool().release(self.index, self.serial, recording, crate::host::now_ms());
        if let Some(gone) = gone {
            let_go(vec![gone]);
        }
    }
}

/// A lease for a list of `device` about to be opened: on a slot with lists
/// of this moment, on one whose lists have all run (reset here), or on a new
/// allocator.
pub(crate) fn take(device: &ID3D12Device) -> windows::core::Result<Lease> {
    let key = device.as_raw() as usize;
    COUNTS[3].fetch_add(1, Ordering::Relaxed);
    loop {
        let mut gone = Vec::new();
        let taken = pool().take(key, crate::host::now_ms(), &mut gone);
        let_go(gone);
        match taken {
            Taken::Slot { index, serial, allocator, reset } => {
                let lease = Lease { index, serial, allocator, recording: AtomicBool::new(true) };
                if reset {
                    COUNTS[1].fetch_add(1, Ordering::Relaxed);
                    // SAFETY: every list recorded into it has run (no lease
                    // was left) and none is open on it but the one to come.
                    if let Err(e) = unsafe { lease.allocator.Reset() } {
                        // (Dropped as recording: the slot goes, unreset.)
                        tracing::warn!(error = %e, "a shared command allocator did not reset: another is taken");
                        continue;
                    }
                }
                return Ok(lease);
            }
            Taken::None => {
                // SAFETY: plain object creation.
                let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }?;
                COUNTS[0].fetch_add(1, Ordering::Relaxed);
                let (index, serial) = pool().insert(allocator.clone(), key, crate::host::now_ms());
                return Ok(Lease { index, serial, allocator, recording: AtomicBool::new(true) });
            }
        }
    }
}

/// The lists of these leases were sent to the card (`ExecuteCommandLists`
/// has returned): their slots may open the next list.
pub(crate) fn sent(tickets: &[Ticket]) {
    if tickets.is_empty() {
        return;
    }
    let now = crate::host::now_ms();
    let mut pool = pool();
    for ticket in tickets {
        pool.sent(ticket.index, ticket.serial, now);
    }
}

/// The slots nobody took for a while go (from the sweep).
pub(crate) fn trim() {
    if !on() {
        return;
    }
    let gone = pool().trim(crate::host::now_ms());
    let_go(gone);
}

/// For the memory line: slots alive; of them ready for a list, with a list
/// open, with a closed list not yet sent, waiting for their lists to run;
/// since the start, allocators made, resets, allocators let go, leases.
pub(crate) fn counts() -> [u64; 9] {
    let [alive, ready, recording, unsent, waiting] = pool().census();
    let [made, resets, gone, leases] = [0, 1, 2, 3].map(|i| COUNTS[i].load(Ordering::Relaxed));
    [alive, ready, recording, unsent, waiting, made, resets, gone, leases]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(most: u32) -> Pool<u32> {
        let mut p = Pool::new();
        p.most = most;
        p
    }

    /// Takes a slot as [`take`] does, the allocators being numbers: the
    /// slot, the lease's serial, whether the allocator is to be reset.
    fn open(p: &mut Pool<u32>, next: &mut u32, now: u64) -> (u32, u64, bool) {
        let mut gone = Vec::new();
        match p.take(1, now, &mut gone) {
            Taken::Slot { index, serial, reset, .. } => (index, serial, reset),
            Taken::None => {
                *next += 1;
                let (index, serial) = p.insert(*next, 1, now);
                (index, serial, false)
            }
        }
    }

    /// Closes and sends the list of a lease.
    fn close_send(p: &mut Pool<u32>, (slot, serial, _): (u32, u64, bool), now: u64) {
        p.recorded(slot, serial, now);
        p.sent(slot, serial, now);
    }

    #[test]
    fn the_next_list_waits_for_the_one_before_to_be_sent() {
        let mut p = pool(4);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        // The first list still records: the second cannot join it.
        let b = open(&mut p, &mut made, 1);
        assert_ne!(a.0, b.0);
        assert_eq!(made, 2);
        p.recorded(a.0, a.1, 2);
        // Closed, not sent: its commands may still be patched as they go.
        let c = open(&mut p, &mut made, 3);
        assert_eq!(made, 3, "a third allocator");
        assert_eq!(p.census(), [3, 0, 2, 1, 0]);
        p.sent(a.0, a.1, 4);
        // Sent: the next list records into the same allocator, unreset.
        let d = open(&mut p, &mut made, 5);
        assert_eq!((d.0, d.2), (a.0, false));
        assert_eq!(made, 3);
        // Told twice, or of a lease that never closed: nothing.
        p.sent(a.0, a.1, 6);
        p.sent(c.0, c.1, 6);
        assert_eq!(p.census(), [3, 0, 3, 0, 0]);
    }

    #[test]
    fn without_the_wait_a_closed_list_frees_its_slot() {
        let mut p = pool(4);
        p.wait_sent = false;
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        p.recorded(a.0, a.1, 1);
        let b = open(&mut p, &mut made, 2);
        assert_eq!((b.0, b.2), (a.0, false));
        assert_eq!(made, 1);
    }

    #[test]
    fn a_slot_is_reset_only_when_its_last_list_is_done() {
        let mut p = pool(8);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        close_send(&mut p, a, 1);
        let b = open(&mut p, &mut made, 2);
        assert_eq!(b.0, a.0);
        close_send(&mut p, b, 3);
        // One of the two has run: the slot still holds the other's commands.
        assert!(p.release(a.0, a.1, false, 4).is_none());
        let c = open(&mut p, &mut made, 5);
        assert_eq!((c.0, c.2), (a.0, false), "it joins the list still to run, unreset");
        close_send(&mut p, c, 6);
        assert!(p.release(b.0, b.1, false, 7).is_none());
        assert!(p.release(c.0, c.1, false, 8).is_none());
        // All gone: the next to take it resets it.
        let d = open(&mut p, &mut made, 9);
        assert_eq!((d.0, d.2), (a.0, true));
        assert_eq!(made, 1);
    }

    #[test]
    fn a_full_slot_takes_no_list_until_it_is_reset() {
        let mut p = pool(2);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        close_send(&mut p, a, 1);
        let b = open(&mut p, &mut made, 2);
        assert_eq!(b.0, a.0);
        close_send(&mut p, b, 3);
        // Two lists on it: the third gets another allocator.
        let c = open(&mut p, &mut made, 4);
        assert_ne!(c.0, a.0);
        assert_eq!(made, 2);
        close_send(&mut p, c, 5);
        assert!(p.release(a.0, a.1, false, 6).is_none());
        assert!(p.release(b.0, b.1, false, 7).is_none());
        // Empty again: it is taken (the last made ready), and reset.
        let d = open(&mut p, &mut made, 8);
        assert_eq!((d.0, d.2), (a.0, true));
    }

    #[test]
    fn one_list_a_slot_is_an_allocator_of_its_own() {
        let mut p = pool(1);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        close_send(&mut p, a, 1);
        // Sent, not done: nothing else records into it.
        let b = open(&mut p, &mut made, 2);
        assert_ne!(b.0, a.0);
        assert!(p.release(a.0, a.1, false, 3).is_none());
        let c = open(&mut p, &mut made, 4);
        assert_eq!((c.0, c.2), (a.0, true));
        assert_eq!(made, 2);
    }

    #[test]
    fn a_slot_with_lists_of_an_earlier_moment_takes_no_new_one() {
        let mut p = pool(32);
        let mut made = 0;
        let late = p.open_ms + 2;
        let a = open(&mut p, &mut made, 0);
        close_send(&mut p, a, 1);
        // Long after: its first list has not run yet, a new list would keep
        // the slot from its reset for as long again.
        let b = open(&mut p, &mut made, late);
        assert_ne!(b.0, a.0);
        close_send(&mut p, b, late + 1);
        assert!(p.release(a.0, a.1, false, late + 2).is_none());
        let c = open(&mut p, &mut made, late + 3);
        assert_eq!((c.0, c.2), (a.0, true), "its list has run: reset and taken again");
    }

    #[test]
    fn a_list_closed_late_does_not_put_its_slot_back() {
        let mut p = pool(32);
        let mut made = 0;
        let late = p.open_ms + 2;
        let a = open(&mut p, &mut made, 0);
        // Recorded for longer than the slot stays open: it is not offered.
        close_send(&mut p, a, late);
        let b = open(&mut p, &mut made, late + 1);
        assert_ne!(b.0, a.0);
        assert_eq!(p.census(), [2, 0, 1, 0, 1]);
    }

    #[test]
    fn a_lease_gone_with_its_list_open_spoils_the_slot() {
        let mut p = pool(8);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        close_send(&mut p, a, 1);
        let b = open(&mut p, &mut made, 2);
        assert_eq!(b.0, a.0);
        // The second list is dropped as it records; the first is still to run.
        assert!(p.release(b.0, b.1, true, 3).is_none());
        let c = open(&mut p, &mut made, 4);
        assert_ne!(c.0, a.0, "nothing is opened on an allocator a list may be open on");
        // With the last lease the allocator goes, unreset.
        assert_eq!(p.release(a.0, a.1, false, 5), Some(1));
        assert_eq!(p.census()[0], 1);
    }

    #[test]
    fn a_list_closed_and_never_sent_does_not_hold_the_slot() {
        let mut p = pool(8);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        close_send(&mut p, a, 1);
        let b = open(&mut p, &mut made, 2);
        assert_eq!(b.0, a.0);
        p.recorded(b.0, b.1, 3);
        // Closed, then reset by its owner without a submission: the lease
        // goes, and the slot (the first list is still to run) is offered.
        assert!(p.release(b.0, b.1, false, 4).is_none());
        let c = open(&mut p, &mut made, 5);
        assert_eq!((c.0, c.2), (a.0, false));
        assert_eq!(made, 1);
    }

    #[test]
    fn idle_slots_go_but_for_a_few() {
        let mut p = pool(1);
        let mut made = 0;
        let leases: Vec<_> = (0..KEPT as u32 + 5).map(|_| open(&mut p, &mut made, 0)).collect();
        for &l in &leases {
            close_send(&mut p, l, 1);
            assert!(p.release(l.0, l.1, false, 2).is_none());
        }
        assert!(p.trim(IDLE_MS).is_empty(), "not idle for long enough");
        assert_eq!(p.trim(IDLE_MS + 3).len(), 5);
        assert_eq!(p.census(), [KEPT as u64, KEPT as u64, 0, 0, 0]);
        // A hole is filled by the next allocator made.
        let before = p.slots.len();
        for _ in 0..KEPT + 2 {
            open(&mut p, &mut made, IDLE_MS + 4);
        }
        assert_eq!(p.slots.len(), before);
    }

    #[test]
    fn an_old_allocator_is_not_reset_once_more() {
        let mut p = pool(8);
        p.old_ms = Some(1000);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        close_send(&mut p, a, 1);
        assert!(p.release(a.0, a.1, false, 2).is_none());
        let mut gone = Vec::new();
        assert!(matches!(p.take(1, 2000, &mut gone), Taken::None));
        assert_eq!(gone, vec![1]);
        assert_eq!(p.census()[0], 0);
    }

    #[test]
    fn a_slot_serves_its_own_device_only() {
        let mut p = pool(8);
        let (a, serial) = p.insert(1, 7, 0);
        p.recorded(a, serial, 1);
        p.sent(a, serial, 1);
        let mut gone = Vec::new();
        assert!(matches!(p.take(9, 2, &mut gone), Taken::None));
        assert!(matches!(p.take(7, 2, &mut gone), Taken::Slot { index, reset: false, .. } if index == a));
    }

    #[test]
    fn a_stale_ticket_touches_no_other_slot() {
        let mut p = pool(1);
        let mut made = 0;
        let a = open(&mut p, &mut made, 0);
        p.recorded(a.0, a.1, 1);
        // Closed and let go; the slot is too old for a reset, and its place
        // is given to a new allocator.
        assert!(p.release(a.0, a.1, false, 2).is_none());
        p.old_ms = Some(1);
        let b = open(&mut p, &mut made, 100);
        assert_eq!(b.0, a.0, "the hole is filled");
        p.recorded(b.0, b.1, 101);
        // The first lease's ticket comes late: the new slot's list is still unsent.
        p.sent(a.0, a.1, 102);
        assert_eq!(p.census(), [1, 0, 0, 1, 0]);
    }
}
