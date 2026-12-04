//! The picture of the numbers panel (F3): text, bars and a graph of the
//! frame times, painted by the CPU into plain sRGB pixels. Nothing here knows
//! of the card or the game: `super::panel` gathers the [`Numbers`], has them
//! painted on a thread of its own, and copies the result onto the frame.

use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::core::HSTRING;

/// The picture's size at scale 1 (a picture 1080 lines high).
pub(super) const WIDTH: f32 = 500.0;
pub(super) const HEIGHT: f32 = 424.0;

type Rgb = [u8; 3];

const BACK: Rgb = [15, 16, 20];
const BOX: Rgb = [22, 24, 30];
const LINE: Rgb = [38, 41, 49];
const DIM: Rgb = [112, 118, 130];
const SOFT: Rgb = [165, 171, 183];
const TEXT: Rgb = [232, 235, 240];
const RED: Rgb = [239, 83, 80];
const ORANGE: Rgb = [242, 166, 73];
const GREEN: Rgb = [52, 199, 137];
const BLUE: Rgb = [92, 145, 240];
const VIOLET: Rgb = [160, 120, 235];

/// What the panel says.
#[derive(Clone, Default, Debug)]
pub(super) struct Numbers {
    pub(super) build: String,
    /// Frames the game renders a second, and a frame's time in ms.
    pub(super) fps: f64,
    pub(super) ms: f64,
    /// Of a frame: the card's work and the submitting thread's, in ms.
    pub(super) gpu_ms: f64,
    pub(super) cpu_ms: f64,
    /// The last frame times in ms, the newest last.
    pub(super) frames: Vec<f32>,
    /// Pictures shown for each rendered one (frame generation).
    pub(super) shown_per: u32,
    pub(super) gpu: String,
    pub(super) output: [u32; 2],
    pub(super) scene: Option<[u32; 2]>,
    pub(super) upscaler: String,
    pub(super) rays: String,
    /// Bytes: the card's memory in use, what we may use, the PC's it holds.
    pub(super) vram: u64,
    pub(super) vram_budget: u64,
    pub(super) shared: u64,
    /// Of the card's memory: textures, the game's buffers, render targets.
    pub(super) parts: [u64; 3],
    pub(super) cpu: String,
    /// Each logical processor's use, 0 to 1, and the PC's and the game's.
    pub(super) cores: Vec<f32>,
    pub(super) cpu_pc: f64,
    pub(super) cpu_game: f64,
    /// Bytes: the PC's memory the game takes, what is free, all of it, and
    /// what is committed of what can be.
    pub(super) taken: u64,
    pub(super) free: u64,
    pub(super) total: u64,
    pub(super) committed: u64,
    pub(super) draws: f64,
    pub(super) dropped: f64,
    /// What the panel costs the submitting thread, in microseconds a frame.
    pub(super) cost_us: f64,
}

/// The frame rate of the slowest hundredth of `frames`, and the longest, ms.
fn lows(frames: &[f32]) -> (f64, f64) {
    if frames.is_empty() {
        return (0.0, 0.0);
    }
    let mut sorted = frames.to_vec();
    sorted.sort_unstable_by(|a, b| b.total_cmp(a));
    let n = sorted.len().div_ceil(100);
    let mean = sorted[..n].iter().map(|&ms| f64::from(ms)).sum::<f64>() / n as f64;
    (1e3 / mean.max(0.001), f64::from(sorted[0]))
}

/// A character's coverage, `width` across and the font's height down.
struct Glyph {
    width: usize,
    advance: f32,
    mask: Vec<u8>,
}

/// The printable ASCII characters and a few more of one size.
struct Font {
    height: usize,
    ascent: f32,
    glyphs: Vec<Glyph>,
}

/// Characters behind the ASCII ones.
const MORE: [char; 2] = ['\u{b7}', '\u{d7}'];
/// Characters are drawn this many times larger and averaged: even edges,
/// and widths that do not jump from size to size.
const FINE: usize = 4;

impl Font {
    /// `None`: GDI refused.
    fn new(face: &str, px: f32, weight: i32) -> Option<Font> {
        // SAFETY: plain GDI calls on objects made and freed here; the bitmap's
        // bits are read after a flush, within their size.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let font = CreateFontW(
                -((px * FINE as f32).round() as i32),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                &HSTRING::from(face),
            );
            let old_font = SelectObject(dc, font.into());
            let mut metrics = TEXTMETRICW::default();
            let _ = GetTextMetricsW(dc, &mut metrics);
            let high = (metrics.tmHeight as usize).next_multiple_of(FINE);
            let wide = (metrics.tmMaxCharWidth as usize + 4 * FINE).next_multiple_of(FINE);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: wide as i32,
                    biHeight: -(high as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
            let mut out = None;
            if let Ok(bitmap) = bitmap {
                let old = SelectObject(dc, bitmap.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00FF_FFFF));
                let glyphs = (' '..='~')
                    .chain(MORE)
                    .map(|c| {
                        let text = [c as u16];
                        std::ptr::write_bytes(bits.cast::<u8>(), 0, wide * high * 4);
                        let mut size = SIZE::default();
                        let _ = GetTextExtentPoint32W(dc, &text, &mut size);
                        let _ = TextOutW(dc, 2 * FINE as i32, 0, &text);
                        let _ = GdiFlush();
                        let from = std::slice::from_raw_parts(bits.cast::<u8>(), wide * high * 4);
                        let (w, h) = (wide / FINE, high / FINE);
                        let mut mask = vec![0; w * h];
                        for (i, m) in mask.iter_mut().enumerate() {
                            let (x, y) = (i % w * FINE, i / w * FINE);
                            let sum: u32 = (0..FINE * FINE)
                                .map(|k| u32::from(from[((y + k / FINE) * wide + x + k % FINE) * 4 + 1]))
                                .sum();
                            *m = (sum / (FINE * FINE) as u32) as u8;
                        }
                        Glyph { width: w, advance: size.cx as f32 / FINE as f32, mask }
                    })
                    .collect();
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
                out = Some(Font { height: high / FINE, ascent: metrics.tmAscent as f32 / FINE as f32, glyphs });
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            out
        }
    }

    fn glyph(&self, c: char) -> &Glyph {
        let at = match MORE.iter().position(|&m| m == c) {
            Some(i) => 95 + i,
            None if (' '..='~').contains(&c) => c as usize - 32,
            None => '?' as usize - 32,
        };
        &self.glyphs[at]
    }
}

/// The fonts of the panel at one scale.
pub(super) struct Fonts {
    scale: f32,
    big: Font,
    title: Font,
    value: Font,
    body: Font,
    label: Font,
}

impl Fonts {
    pub(super) fn new(scale: f32) -> Option<Fonts> {
        Some(Fonts {
            scale,
            big: Font::new("Segoe UI", 38.0 * scale, 700)?,
            title: Font::new("Segoe UI", 16.0 * scale, 700)?,
            value: Font::new("Segoe UI", 15.0 * scale, 600)?,
            body: Font::new("Segoe UI", 12.5 * scale, 600)?,
            label: Font::new("Segoe UI", 10.5 * scale, 600)?,
        })
    }

    pub(super) fn scale(&self) -> f32 {
        self.scale
    }
}

/// Rows of sRGB pixels.
pub(super) struct Picture {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) pixels: Vec<Rgb>,
    scale: f32,
}

fn mix(a: Rgb, b: Rgb, part: f32) -> Rgb {
    let part = part.clamp(0.0, 1.0);
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * part).round() as u8)
}

impl Picture {
    fn blend(&mut self, x: i32, y: i32, colour: Rgb, part: f32) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            let at = y as usize * self.width + x as usize;
            self.pixels[at] = mix(self.pixels[at], colour, part);
        }
    }

    /// A box with round corners of `r`, in the panel's units.
    fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, colour: Rgb) {
        let s = self.scale;
        let (x0, y0, x1, y1, r) = (x * s, y * s, (x + w) * s, (y + h) * s, (r * s).min(w * s / 2.0).min(h * s / 2.0));
        for py in y0.floor() as i32..y1.ceil() as i32 {
            for px in x0.floor() as i32..x1.ceil() as i32 {
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                // How far the pixel's middle lies outside of the box.
                let dx = (x0 + r - cx).max(cx - (x1 - r)).max(0.0);
                let dy = (y0 + r - cy).max(cy - (y1 - r)).max(0.0);
                let out = if r > 0.0 { (dx * dx + dy * dy).sqrt() - r } else { dx.max(dy) };
                self.blend(px, py, colour, 0.5 - out);
            }
        }
    }

    /// Text whose upper left corner is at `x`, `y`; returns where it ends.
    fn text(&mut self, font: &Font, x: f32, y: f32, colour: Rgb, text: &str) -> f32 {
        let s = self.scale;
        let mut at = x * s;
        let top = (y * s).round() as i32;
        for c in text.chars() {
            let glyph = font.glyph(c);
            // (Two pixels stand before each character.)
            let left = at.round() as i32 - 2;
            for (i, &m) in glyph.mask.iter().enumerate() {
                if m != 0 {
                    let (gx, gy) = (i % glyph.width, i / glyph.width);
                    self.blend(left + gx as i32, top + gy as i32, colour, f32::from(m) / 255.0);
                }
            }
            at += glyph.advance;
        }
        at / s
    }

    fn width_of(&self, font: &Font, text: &str) -> f32 {
        text.chars().map(|c| font.glyph(c).advance).sum::<f32>() / self.scale
    }

    /// Text that ends at `x`.
    fn right(&mut self, font: &Font, x: f32, y: f32, colour: Rgb, text: &str) -> f32 {
        let from = x - self.width_of(font, text);
        self.text(font, from, y, colour, text);
        from
    }

    fn rule(&mut self, y: f32) {
        self.fill(0.0, y, WIDTH, 1.0, 0.0, LINE);
    }
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// Green, orange or red: `value` under `good`, under `fair`, or over.
fn grade(value: f64, good: f64, fair: f64) -> Rgb {
    if value <= good {
        GREEN
    } else if value <= fair {
        ORANGE
    } else {
        RED
    }
}

/// The size in pixels at a scale.
pub(super) fn size(scale: f32) -> (u32, u32) {
    ((WIDTH * scale).round() as u32, (HEIGHT * scale).round() as u32)
}

/// Paints the panel.
pub(super) fn paint(n: &Numbers, f: &Fonts) -> Picture {
    let (width, height) = size(f.scale);
    let (width, height) = (width as usize, height as usize);
    let mut p = Picture { width, height, pixels: vec![BACK; width * height], scale: f.scale };
    const L: f32 = 14.0;
    const R: f32 = WIDTH - 14.0;

    // The name.
    let x = p.text(&f.title, L, 7.0, TEXT, "LESSG FORK");
    p.text(&f.label, x + 10.0, 12.0, DIM, &n.build);
    p.right(&f.label, R, 12.0, DIM, "F1 menu \u{b7} F3");
    p.rule(36.0);

    // The frame rate and where a frame's time goes.
    let tone = grade(n.ms, 20.0, 36.0);
    p.text(&f.big, L, 37.0, tone, &format!("{:.0}", n.fps));
    let (low, longest) = lows(&n.frames);
    let columns = [
        ("FPS \u{b7} FRAME", format!("{:.1} ms", n.ms), tone),
        ("GPU TIME", format!("{:.1} ms", n.gpu_ms), grade(n.gpu_ms, 16.7, 33.3)),
        ("CPU SUBMIT", format!("{:.1} ms", n.cpu_ms), grade(n.cpu_ms, 16.7, 33.3)),
        ("1% LOW / MAX", format!("{low:.0} \u{b7} {longest:.0} ms"), grade(longest, 40.0, 60.0)),
    ];
    for (i, (label, value, colour)) in columns.iter().enumerate() {
        let x = 90.0 + i as f32 * 102.0;
        p.text(&f.label, x, 45.0, DIM, label);
        p.text(&f.value, x, 59.0, *colour, value);
    }

    // The frame times, 0 to 66.7 ms.
    const TOP: f32 = 92.0;
    const HIGH: f32 = 74.0;
    const MOST: f32 = 66.7;
    p.fill(L, TOP, R - L, HIGH, 6.0, BOX);
    let of = |ms: f32| TOP + HIGH - 4.0 - (ms / MOST).clamp(0.0, 1.0) * (HIGH - 8.0);
    let s = f.scale;
    for ms in [16.7_f32, 33.3] {
        let y = of(ms);
        let mut x = L + 4.0;
        while x < R - 6.0 {
            p.fill(x, y, 3.0, 1.0, 0.0, LINE);
            x += 7.0;
        }
    }
    let (from, to) = (((L + 3.0) * s) as i32, ((R - 3.0) * s) as i32);
    let mut last: Option<f32> = None;
    for px in from..to {
        // The newest frame on the right, two pixels of the panel each.
        let back = ((to - 1 - px) as f32 / (2.0 * s)) as usize;
        let Some(&ms) = n.frames.len().checked_sub(1 + back).and_then(|i| n.frames.get(i)) else { continue };
        let colour = grade(f64::from(ms), 20.0, 40.0);
        let y = of(ms) * s;
        let (high, low) = last.map_or((y, y), |was| (was.min(y), was.max(y)));
        last = Some(y);
        let bottom = (TOP + HIGH - 3.0) * s;
        for py in high as i32..bottom as i32 {
            let line = py as f32 <= low + 1.2 * s;
            let part = if line { 1.0 } else { 0.30 * (1.0 - (py as f32 - low) / (bottom - low).max(1.0)) };
            p.blend(px, py, colour, part);
        }
    }
    for (ms, label) in [(16.7_f32, "16.7 ms"), (33.3, "33.3 ms")] {
        let y = of(ms) - 6.0;
        let w = p.width_of(&f.label, label) + 8.0;
        p.fill(L + 4.0, y, w, 13.0, 3.0, BACK);
        p.text(&f.label, L + 8.0, y - 1.0, DIM, label);
    }
    p.rule(176.0);

    // The card.
    let busy = (n.gpu_ms / n.ms.max(0.001) * 100.0).clamp(0.0, 100.0);
    let x = p.text(&f.label, L, 186.0, DIM, "GPU");
    p.text(&f.value, x + 8.0, 181.0, TEXT, &n.gpu);
    let out = format!(" \u{b7} {}\u{d7}{}", n.output[0], n.output[1]);
    let x = p.right(&f.body, R, 184.0, DIM, &out);
    p.right(&f.body, x, 184.0, grade(busy, 85.0, 95.0), &format!("{busy:.0}% busy"));
    let rest = n.vram.saturating_sub(n.parts.iter().sum());
    let kinds = [("TEX", n.parts[0], BLUE), ("BUF", n.parts[1], GREEN), ("RT", n.parts[2], VIOLET), ("OTHER", rest, SOFT)];
    const CELLS: usize = 62;
    let cell = (R - L) / CELLS as f32;
    for i in 0..CELLS {
        let at = (i as f64 + 0.5) / CELLS as f64 * n.vram_budget.max(1) as f64;
        let mut sum = 0.0;
        let colour = kinds.iter().find_map(|&(_, bytes, colour)| {
            sum += bytes as f64;
            (at < sum).then_some(colour)
        });
        p.fill(L + i as f32 * cell, 206.0, cell - 2.0, 11.0, 1.5, colour.unwrap_or(LINE));
    }
    let used = n.vram as f64 / n.vram_budget.max(1) as f64 * 100.0;
    let x = p.text(&f.body, L, 220.0, TEXT, &format!("{:.1} / {:.1} GB", gb(n.vram), gb(n.vram_budget)));
    p.text(&f.body, x + 8.0, 220.0, grade(used, 80.0, 92.0), &format!("{used:.0}%"));
    let mut x = R;
    for &(name, bytes, colour) in kinds.iter().rev().filter(|k| k.1 > 0) {
        x = p.right(&f.label, x, 222.0, SOFT, &format!("{name} {:.1}", gb(bytes))) - 10.0;
        p.fill(x, 226.0, 7.0, 7.0, 1.5, colour);
        x -= 9.0;
    }
    p.rule(244.0);

    // The processor.
    let x = p.text(&f.label, L, 254.0, DIM, "CPU");
    p.text(&f.value, x + 8.0, 249.0, TEXT, &n.cpu);
    let x = p.right(&f.body, R, 252.0, grade(n.cpu_pc, 70.0, 90.0), &format!("{:.0}%", n.cpu_pc));
    p.right(&f.body, x, 252.0, DIM, &format!("game {:.0}% \u{b7} PC ", n.cpu_game));
    let cores = n.cores.len().max(1) as f32;
    let cell = (R - L) / cores;
    for (i, &use_) in n.cores.iter().enumerate() {
        let x = L + i as f32 * cell;
        p.fill(x, 274.0, cell - 3.0, 22.0, 2.0, BOX);
        let high = (use_.clamp(0.0, 1.0) * 22.0).max(1.5);
        p.fill(x, 296.0 - high, cell - 3.0, high, 1.5, grade(f64::from(use_), 0.7, 0.9));
    }
    p.rule(306.0);

    // The PC's memory: the game's part, the rest in use, what is free.
    let free = gb(n.free);
    let tone = if free >= 2.5 {
        GREEN
    } else if free >= 1.2 {
        ORANGE
    } else {
        RED
    };
    let x = p.text(&f.label, L, 316.0, DIM, "RAM");
    let x = p.text(&f.value, x + 8.0, 311.0, TEXT, &format!("{:.1} GB", gb(n.taken)));
    p.text(&f.body, x + 5.0, 314.0, DIM, "game");
    let x = p.right(&f.body, R, 314.0, DIM, &format!(" free of {:.1}", gb(n.total)));
    p.right(&f.value, x, 311.0, tone, &format!("{free:.1} GB"));
    p.fill(L, 335.0, R - L, 9.0, 3.0, BOX);
    let all = n.total.max(1) as f32;
    let used = n.total.saturating_sub(n.free) as f32 / all;
    p.fill(L, 335.0, (R - L) * used, 9.0, 3.0, SOFT);
    p.fill(L, 335.0, (R - L) * (n.taken as f32 / all).min(used), 9.0, 3.0, tone);
    p.text(&f.label, L, 347.0, DIM, &format!("SHARED WITH GPU {:.1} GB", gb(n.shared)));
    p.right(&f.label, R, 347.0, DIM, &format!("COMMITTED {:.1} GB", gb(n.committed)));
    p.rule(368.0);

    // The rest.
    let shown = n.fps * f64::from(n.shown_per.max(1));
    let generated = if n.shown_per > 1 { format!("{}x \u{b7} {shown:.0}", n.shown_per) } else { "off".to_owned() };
    let picture = match n.scene {
        Some([w, h]) => format!("{} {w}\u{d7}{h}", n.upscaler),
        None => n.upscaler.clone(),
    };
    let columns = [
        (0.0, "DRAWS / DROP", format!("{:.0} / {:.0}", n.draws, n.dropped), if n.dropped >= 1.0 { ORANGE } else { TEXT }),
        (112.0, "FRAME GEN", generated, if n.shown_per > 1 { GREEN } else { DIM }),
        (206.0, "RAY TRACING", n.rays.clone(), if n.rays == "off" { DIM } else { GREEN }),
        (302.0, "UPSCALER", picture, TEXT),
    ];
    for (x, label, value, colour) in columns {
        p.text(&f.label, L + x, 375.0, DIM, label);
        p.text(&f.body, L + x, 389.0, colour, &value);
    }
    p.right(&f.label, R, 407.0, LINE, &format!("panel {:.0} us", n.cost_us));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slowest_hundredth_is_told() {
        let mut frames = vec![10.0; 198];
        frames.extend([40.0, 60.0]);
        assert_eq!(lows(&frames), (20.0, 60.0));
        assert_eq!(lows(&[]), (0.0, 0.0));
    }

    #[test]
    fn it_is_painted_without_any_number_and_with_absurd_ones() {
        for scale in [0.67, 1.0, 2.0] {
            let fonts = Fonts::new(scale).expect("GDI makes the fonts");
            let none = paint(&Numbers::default(), &fonts);
            assert_eq!((none.width as u32, none.height as u32), size(scale));
            let much = Numbers {
                fps: 1e9,
                ms: 1e9,
                frames: vec![f32::INFINITY, -1.0, 1e9],
                vram: u64::MAX,
                parts: [1 << 40; 3],
                cores: vec![7.0; 64],
                taken: u64::MAX,
                gpu: "A card with a name far too long for the line it stands in, and then some".into(),
                ..Default::default()
            };
            paint(&much, &fonts);
        }
    }
}
