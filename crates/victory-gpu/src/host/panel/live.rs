//! The painted numbers panel ([`super::super::dash`]) of a running game. The
//! submitting thread only counts frames and copies the finished picture; what
//! is slower (the PC's and the card's numbers, the painting) runs on a thread
//! of its own twice a second.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::super::dash::{self, Fonts, Numbers};
use super::super::{Host, HostList};
use super::{Buffers, Counters, EVERY, cpu_percent, cpu_times, pc_memory, process_memory};

/// Frame times kept for the graph and the slowest ones.
const FRAMES: usize = 600;

/// The picture the panel goes on: its format and size.
type Target = (DXGI_FORMAT, (u32, u32));

struct Job {
    numbers: Numbers,
    target: Target,
}

struct Painted {
    bytes: Vec<u8>,
    size: (u32, u32),
    target: Target,
}

static PAINTED: Mutex<Option<Painted>> = Mutex::new(None);

fn scale((_, height): (u32, u32)) -> f32 {
    (height as f32 / 1080.0).clamp(0.67, 3.0)
}

/// Where the painting thread takes its work; `None`: there is no thread.
fn painter() -> Option<&'static SyncSender<Job>> {
    static PAINTER: OnceLock<Option<SyncSender<Job>>> = OnceLock::new();
    PAINTER
        .get_or_init(|| {
            let (to, from) = sync_channel(1);
            std::thread::Builder::new().name("panel".into()).spawn(move || paint_all(&from)).ok().map(|_| to)
        })
        .as_ref()
}

fn paint_all(jobs: &Receiver<Job>) {
    let mut fonts: Option<Fonts> = None;
    let mut cpu = (cpu_times(), Instant::now());
    let mut cores = core_times();
    for Job { mut numbers, target } in jobs {
        let now = (cpu_times(), Instant::now());
        let count = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        (numbers.cpu_game, numbers.cpu_pc) = cpu_percent(cpu.0, now.0, (now.1 - cpu.1).as_secs_f64(), count);
        cpu = now;
        let times = core_times();
        numbers.cores = core_use(&cores, &times);
        cores = times;
        numbers.cpu = cpu_name().to_owned();
        machine(&mut numbers);
        let scale = scale(target.1);
        if fonts.as_ref().is_none_or(|f| f.scale() != scale) {
            fonts = Fonts::new(scale);
        }
        let Some(fonts) = &fonts else {
            tracing::warn!("the numbers panel is not painted: no font");
            return;
        };
        let picture = dash::paint(&numbers, fonts);
        let Some(bytes) = encode(&picture, target.0) else { continue };
        let size = (picture.width as u32, picture.height as u32);
        *PAINTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Painted { bytes, size, target });
    }
}

/// The memory of the PC and of the card, and the card's name.
fn machine(n: &mut Numbers) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(host) = super::super::host() else { return };
    static CARD: OnceLock<String> = OnceLock::new();
    n.gpu = CARD
        .get_or_init(|| {
            // SAFETY: a plain query of a live adapter.
            let desc = host.adapter.as_ref().and_then(|a| unsafe { a.GetDesc1() }.ok());
            desc.map_or_else(String::new, |d| {
                let len = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                String::from_utf16_lossy(&d.Description[..len])
            })
        })
        .clone();
    let [budget, used, _, shared] = host.video_memory().unwrap_or_default();
    (n.vram, n.vram_budget, n.shared) = (used, budget, shared);
    n.parts = [
        crate::resource::HOST_TEXTURES[1].load(Relaxed),
        crate::shadow::live_copies()[1],
        crate::alias_rt::allocated_bytes(),
    ];
    let (free, total, _) = pc_memory();
    // (As the plain panel counts it: the game's pages in memory, and what the
    // card holds of the PC's.)
    (n.taken, n.free, n.total) = (process_memory().0 + shared, free, total);
    n.committed = committed();
}

/// What is committed on the whole PC, in bytes.
fn committed() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    m.ullTotalPageFile.saturating_sub(m.ullAvailPageFile)
}

fn cpu_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let mut bytes = Vec::new();
        for leaf in 0x8000_0002..=0x8000_0004_u32 {
            #[allow(unused_unsafe)]
            // SAFETY: every 64-bit processor the layer runs on has these.
            let r = unsafe { std::arch::x86_64::__cpuid(leaf) };
            for part in [r.eax, r.ebx, r.ecx, r.edx] {
                bytes.extend(part.to_le_bytes());
            }
        }
        let name = String::from_utf8_lossy(&bytes);
        let name = name.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        // ("AMD Ryzen 7 9800X3D 8-Core Processor")
        name.split_whitespace().take_while(|w| !w.ends_with("-Core") && *w != "@").collect::<Vec<_>>().join(" ")
    })
}

/// Each logical processor's idle time and all its time, in 100 ns units.
fn core_times() -> Vec<(i64, i64)> {
    /// `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION`; the kernel time holds the idle.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Core {
        idle: i64,
        kernel: i64,
        user: i64,
        dpc: i64,
        interrupt: i64,
        interrupts: u32,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: u32, to: *mut Core, bytes: u32, got: *mut u32) -> i32;
    }
    let mut cores = [Core::default(); 64];
    let mut got = 0;
    // SAFETY: room for 64 processors (one group), and its size.
    let status = unsafe { NtQuerySystemInformation(8, cores.as_mut_ptr(), size_of_val(&cores) as u32, &mut got) };
    if status < 0 {
        return Vec::new();
    }
    cores[..(got as usize / size_of::<Core>()).min(64)].iter().map(|c| (c.idle, c.kernel + c.user)).collect()
}

/// Each processor's use between two [`core_times`], 0 to 1.
fn core_use(before: &[(i64, i64)], now: &[(i64, i64)]) -> Vec<f32> {
    let part = |(&(idle0, all0), &(idle1, all1)): (&(i64, i64), &(i64, i64))| {
        let all = (all1 - all0).max(0) as f32;
        if all > 0.0 { (1.0 - (idle1 - idle0) as f32 / all).clamp(0.0, 1.0) } else { 0.0 }
    };
    before.iter().zip(now).map(part).collect()
}

/// A number from 0 to 1 as a half.
fn half(v: f32) -> u16 {
    if v < 6.2e-5 {
        return 0;
    }
    let bits = v.to_bits();
    ((((bits >> 23) as i32 - 127 + 15) as u16) << 10) | ((bits >> 13) & 0x3FF) as u16
}

/// The picture as rows of a buffer texture copies read, for a swap chain of
/// `format`; `None`: not one of those we know.
fn encode(picture: &dash::Picture, format: DXGI_FORMAT) -> Option<Vec<u8>> {
    let bytes = super::colours(format)?[0].len();
    let pitch = (picture.width * bytes).next_multiple_of(256);
    let linear: Vec<[u8; 2]> = (0..256)
        .map(|i| {
            let c = i as f32 / 255.0;
            half(if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }).to_le_bytes()
        })
        .collect();
    let mut out = vec![0; pitch * picture.height];
    for (row, pixels) in out.chunks_exact_mut(pitch).zip(picture.pixels.chunks_exact(picture.width)) {
        for (to, &[r, g, b]) in row.chunks_exact_mut(bytes).zip(pixels) {
            match format {
                DXGI_FORMAT_B8G8R8A8_UNORM => to.copy_from_slice(&[b, g, r, 0xFF]),
                DXGI_FORMAT_R10G10B10A2_UNORM => {
                    let ten = |c: u8| (u32::from(c) * 1023 + 127) / 255;
                    to.copy_from_slice(&(ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30).to_le_bytes());
                }
                DXGI_FORMAT_R16G16B16A16_FLOAT => {
                    for (to, c) in to.chunks_exact_mut(2).zip([r, g, b]) {
                        to.copy_from_slice(&linear[usize::from(c)]);
                    }
                    to[6..].copy_from_slice(&0x3C00_u16.to_le_bytes());
                }
                _ => to.copy_from_slice(&[r, g, b, 0xFF]),
            }
        }
    }
    Some(out)
}

/// The submitting thread's side.
pub(super) struct Live {
    since: Instant,
    last: Instant,
    /// Frames since `since`.
    count: u32,
    /// It was hidden: the next frame starts over.
    hidden: bool,
    frames: VecDeque<f32>,
    before: Counters,
    /// What this took since the last numbers.
    cost: Duration,
    target: Option<Target>,
    buffers: Option<(Target, Buffers)>,
}

impl Live {
    pub(super) fn new() -> Live {
        let now = Instant::now();
        Live {
            since: now,
            last: now,
            count: 0,
            hidden: true,
            frames: VecDeque::with_capacity(FRAMES),
            before: Counters::default(),
            cost: Duration::ZERO,
            target: None,
            buffers: None,
        }
    }

    /// Frame times kept.
    #[cfg(test)]
    pub(super) fn kept(&self) -> usize {
        self.frames.len()
    }

    pub(super) fn hide(&mut self) {
        self.hidden = true;
    }

    /// As [`super::Panel::frame`], while the panel is shown.
    pub(super) fn frame(&mut self, line: bool) {
        let now = Instant::now();
        if std::mem::take(&mut self.hidden) {
            (self.since, self.last, self.count, self.before) = (now, now, 0, Counters::now());
            self.frames.clear();
            return;
        }
        self.count += 1;
        if self.frames.len() == FRAMES {
            self.frames.pop_front();
        }
        self.frames.push_back((now - self.last).as_secs_f32() * 1e3);
        self.last = now;
        let elapsed = now - self.since;
        if elapsed < EVERY && !(line && elapsed * 2 >= EVERY) {
            return;
        }
        let frames = f64::from(self.count);
        let counters = Counters::now();
        let c = counters.since(self.before, frames);
        let ms = elapsed.as_secs_f64() * 1e3 / frames;
        let cost_us = self.cost.as_secs_f64() * 1e6 / frames;
        (self.before, self.since, self.count, self.cost) = (counters, now, 0, Duration::ZERO);
        if let (Some(target), Some(painter)) = (self.target, painter()) {
            use crate::streamline::FramegenReading;
            let dlss = crate::streamline::upscaled_lately();
            let numbers = Numbers {
                build: env!("VICTORY_BUILD").to_owned(),
                fps: 1e3 / ms.max(0.001),
                ms,
                gpu_ms: ms - (c[1] / 1e3).min(ms),
                cpu_ms: c[0] / 1e3,
                frames: self.frames.iter().copied().collect(),
                shown_per: match crate::streamline::framegen_reading() {
                    FramegenReading::Dlss(Some(per)) => per,
                    FramegenReading::Fsr => 2,
                    _ => 1,
                },
                output: [target.1.0, target.1.1],
                scene: dlss.map(|(_, scene, _, _)| scene),
                upscaler: if dlss.is_some() { "DLSS" } else { "game's own" }.to_owned(),
                rays: if crate::hwrt::active() {
                    "hardware"
                } else if std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1") {
                    "software"
                } else {
                    "off"
                }
                .to_owned(),
                draws: c[10],
                dropped: c[8],
                cost_us,
                ..Default::default()
            };
            // (Still painting: this half second's numbers are left out.)
            let _ = painter.try_send(Job { numbers, target });
        }
        self.cost += now.elapsed();
    }

    /// As [`super::Panel::draw`], while the panel is shown.
    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, size: (u32, u32), format: DXGI_FORMAT) {
        let began = Instant::now();
        // Not the title's: the frame recorder leaves it out.
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let target = (format, size);
        self.target = Some(target);
        let painted = PAINTED.try_lock().ok().and_then(|mut p| p.take());
        if let Some(painted) = painted.filter(|p| p.target == target) {
            if self.buffers.as_ref().is_none_or(|(of, _)| *of != target) {
                // (What the card may still read stays: a picture's size changes once or twice in a run.)
                std::mem::forget(self.buffers.take());
                self.buffers = Buffers::sized(host, painted.size, format).map(|b| (target, b));
            }
            if let Some((_, buffers)) = &mut self.buffers {
                buffers.put(&painted.bytes);
            }
        }
        if let Some((_, buffers)) = self.buffers.as_mut().filter(|(of, _)| *of == target) {
            let rim = (12.0 * scale(size)) as u32;
            buffers.copy(&list.list, back, (rim, rim), size);
        }
        self.cost += began.elapsed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processors_are_told_apart() {
        assert_eq!(core_use(&[(0, 0), (0, 0), (5, 9)], &[(50, 100), (0, 100), (5, 9)]), [0.5, 1.0, 0.0]);
        assert!(!core_times().is_empty());
        assert!(!cpu_name().is_empty());
    }

    #[test]
    fn halves_are_right() {
        assert_eq!([half(0.0), half(0.5), half(1.0)], [0, 0x3800, 0x3C00]);
    }

    #[test]
    fn every_format_of_a_swap_chain_is_written_in_its_rows() {
        let fonts = Fonts::new(1.0).unwrap();
        let picture = dash::paint(&Numbers::default(), &fonts);
        for (format, bytes) in [
            (DXGI_FORMAT_R8G8B8A8_UNORM, 4),
            (DXGI_FORMAT_B8G8R8A8_UNORM, 4),
            (DXGI_FORMAT_R10G10B10A2_UNORM, 4),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8),
        ] {
            let rows = encode(&picture, format).unwrap();
            assert_eq!(rows.len(), (picture.width * bytes).next_multiple_of(256) * picture.height);
        }
        assert!(encode(&picture, DXGI_FORMAT_R8_UNORM).is_none());
    }
}
