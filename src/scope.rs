//! The radio's spectrum scope: decoding its sweeps and drawing them.

use crate::civ;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::collections::VecDeque;

/// Half-widths the radio offers in center mode, in hertz.
pub const SPANS: [u32; 8] = [2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000];

/// Points in one sweep. Each is a level from 0 to 160.
pub const POINTS: usize = 475;

#[derive(Debug, Clone, PartialEq)]
pub struct Sweep {
    pub low: u64,
    pub high: u64,
    /// True when the radio shows fixed band edges, false when it centers on the frequency.
    pub fixed: bool,
    pub levels: Vec<u8>,
}

/// Puts a sweep back together. Over USB the radio sends each one in 11 numbered parts.
#[derive(Default)]
pub struct Assembler {
    partial: Option<Sweep>,
    next: u8,
}

impl Assembler {
    /// Takes the data after the command bytes, and returns a sweep when its last part arrives.
    pub fn push(&mut self, data: &[u8]) -> Option<Sweep> {
        let [_scope, part, parts, rest @ ..] = data else { return None };
        let (part, parts) = (civ::decode_byte(*part)?, civ::decode_byte(*parts)?);
        let mut levels = rest;
        if part == 1 {
            self.partial = None;
            let (header, first) = rest.split_at_checked(12)?;
            let (a, b) = (civ::decode_freq(&header[1..6])?, civ::decode_freq(&header[6..11])?);
            let fixed = header[0] != 0;
            let out_of_range = header[11] != 0;
            if out_of_range {
                return None;
            }
            // Fixed mode reports its two edges, center mode the center and the half-width.
            let (low, high) = if fixed { (a, b) } else { (a.saturating_sub(b), a + b) };
            if high <= low {
                return None;
            }
            self.partial = Some(Sweep { low, high, fixed, levels: Vec::with_capacity(POINTS) });
            levels = first;
        } else if part != self.next {
            // A part went missing, so wait for the next sweep.
            self.partial = None;
        }
        self.next = part + 1;
        self.partial.as_mut()?.levels.extend_from_slice(levels);
        if part == parts { self.partial.take().filter(|s| s.levels.len() == POINTS) } else { None }
    }
}

pub const WIDTH: u32 = 950;
pub const TRACE_HEIGHT: u32 = 150;
pub const ROWS: u32 = 220;

/// Recent sweeps, newest first, kept with their frequencies so signals stay in line while tuning.
#[derive(Default)]
pub struct History {
    sweeps: VecDeque<Sweep>,
    floor: f32,
}

impl History {
    pub fn push(&mut self, sweep: Sweep) {
        let mut sorted = sweep.levels.clone();
        let (_, median, _) = sorted.select_nth_unstable(POINTS / 2);
        let median = f32::from(*median);
        // Follow the noise level slowly, so one strong signal does not flash the whole picture.
        self.floor = if self.sweeps.is_empty() { median } else { self.floor * 0.95 + median * 0.05 };
        self.sweeps.push_front(sweep);
        self.sweeps.truncate(ROWS as usize);
    }

    pub fn clear(&mut self) {
        self.sweeps.clear();
    }

    pub fn latest(&self) -> Option<&Sweep> {
        self.sweeps.front()
    }

    /// Brightness from 0 to 1, with the noise level just above black.
    fn brightness(&self, level: f32) -> f32 {
        ((level - self.floor + 8.0) / 85.0).clamp(0.0, 1.0)
    }

    /// One row per sweep, lined up with the newest one's frequencies.
    pub fn waterfall(&self) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut image = SharedPixelBuffer::new(POINTS as u32, ROWS);
        let pixels = image.make_mut_slice();
        pixels.fill(palette(0.0));
        let Some(view) = self.latest() else { return image };
        let colors: Vec<_> = (0..=255u8).map(|l| palette(self.brightness(l.into()))).collect();
        let hz_per_point = (view.high - view.low) as f64 / POINTS as f64;
        for (row, sweep) in pixels.as_chunks_mut::<POINTS>().0.iter_mut().zip(&self.sweeps) {
            let scale = hz_per_point * POINTS as f64 / (sweep.high - sweep.low) as f64;
            let offset =
                (view.low as f64 - sweep.low as f64) * POINTS as f64 / (sweep.high - sweep.low) as f64;
            for (x, pixel) in row.iter_mut().enumerate() {
                let i = (offset + (x as f64 + 0.5) * scale).floor();
                if i >= 0.0 && i < POINTS as f64 {
                    *pixel = colors[usize::from(sweep.levels[i as usize])];
                }
            }
        }
        image
    }

    /// The newest sweep as a filled line.
    pub fn trace(&self) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut image = SharedPixelBuffer::new(WIDTH, TRACE_HEIGHT);
        let pixels = image.make_mut_slice();
        pixels.fill(palette(0.0));
        let Some(sweep) = self.latest() else { return image };
        let height = TRACE_HEIGHT as f32;
        let top = |x: usize| {
            let at = x as f32 / (WIDTH - 1) as f32 * (POINTS - 1) as f32;
            let (i, part) = (at as usize, at.fract());
            let next = sweep.levels[(i + 1).min(POINTS - 1)];
            let level = f32::from(sweep.levels[i]) * (1.0 - part) + f32::from(next) * part;
            height - 2.0 - self.brightness(level) * (height - 6.0)
        };
        for x in 0..WIDTH as usize {
            let (here, next) = (top(x), top((x + 1).min(WIDTH as usize - 1)));
            let (line_top, line_bottom) = (here.min(next) - 1.0, here.max(next) + 1.0);
            for y in 0..TRACE_HEIGHT as usize {
                let y_mid = y as f32 + 0.5;
                // Soft edges a pixel wide on both sides of the line.
                let line = (y_mid - line_top + 0.5).min(line_bottom - y_mid + 0.5).clamp(0.0, 1.0);
                let fill = if y_mid > line_bottom { 0.28 } else { 0.0 };
                let strength = line.max(fill);
                if strength > 0.0 {
                    pixels[y * WIDTH as usize + x] =
                        mix(palette(0.0), Rgba8Pixel::new(120, 205, 255, 255), strength);
                }
            }
        }
        image
    }
}

fn mix(a: Rgba8Pixel, b: Rgba8Pixel, t: f32) -> Rgba8Pixel {
    let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Rgba8Pixel::new(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b), 255)
}

/// Near black through blue to pale yellow, getting steadily lighter so weak signals still show.
fn palette(t: f32) -> Rgba8Pixel {
    const STOPS: [(f32, [u8; 3]); 6] = [
        (0.0, [10, 14, 22]),
        (0.2, [16, 42, 86]),
        (0.45, [22, 104, 170]),
        (0.65, [64, 180, 200]),
        (0.85, [240, 220, 120]),
        (1.0, [255, 250, 225]),
    ];
    let i = STOPS.iter().rposition(|(at, _)| t >= *at).unwrap_or(0).min(STOPS.len() - 2);
    let ((t0, a), (t1, b)) = (STOPS[i], STOPS[i + 1]);
    let color = |c: [u8; 3]| Rgba8Pixel::new(c[0], c[1], c[2], 255);
    mix(color(a), color(b), (t - t0) / (t1 - t0))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A sweep split into the 11 parts the radio sends, each as data after `27 00`.
    pub fn parts(fixed: bool, a: u64, b: u64, levels: &[u8]) -> Vec<Vec<u8>> {
        let mut first = vec![0, 0x01, 0x11, fixed.into()];
        first.extend(civ::encode_freq(a));
        first.extend(civ::encode_freq(b));
        first.push(0);
        let mut all = vec![first];
        for (i, chunk) in levels.chunks(50).enumerate() {
            let mut part = vec![0, civ::encode_byte(i as u8 + 2), 0x11];
            part.extend(chunk);
            all.push(part);
        }
        all
    }

    fn feed(a: &mut Assembler, parts: &[Vec<u8>]) -> Vec<Sweep> {
        parts.iter().filter_map(|p| a.push(p)).collect()
    }

    #[test]
    fn assembles_center_and_fixed_sweeps() {
        let levels: Vec<u8> = (0..POINTS).map(|i| (i % 161) as u8).collect();
        let mut a = Assembler::default();
        let center = parts(false, 14_074_000, 25_000, &levels);
        assert_eq!(center.len(), 11);
        let got = feed(&mut a, &center);
        assert_eq!(got, [Sweep { low: 14_049_000, high: 14_099_000, fixed: false, levels: levels.clone() }]);
        let got = feed(&mut a, &parts(true, 7_000_000, 7_300_000, &levels));
        assert_eq!((got[0].low, got[0].high, got[0].fixed), (7_000_000, 7_300_000, true));
    }

    #[test]
    fn drops_a_sweep_with_a_missing_part_then_recovers() {
        let all = parts(false, 14_074_000, 25_000, &[9; POINTS]);
        let mut broken = all.clone();
        broken.remove(5);
        let mut a = Assembler::default();
        assert!(feed(&mut a, &broken).is_empty());
        assert_eq!(feed(&mut a, &all).len(), 1);
        assert!(a.push(&[0]).is_none());
    }

    #[test]
    fn a_signal_stays_on_its_frequency_while_tuning() {
        let mut h = History::default();
        let sweep = |center: u64, peak: usize| {
            let mut levels = vec![10; POINTS];
            levels[peak] = 160;
            Sweep { low: center - 23_750, high: center + 23_750, fixed: false, levels }
        };
        // 100 Hz per point: tuning up 1 kHz moves the same signal 10 points left.
        h.push(sweep(14_000_000, 300));
        h.push(sweep(14_001_000, 290));
        let image = h.waterfall();
        let brightest = |row: usize| {
            let row = &image.as_slice()[row * POINTS..][..POINTS];
            (0..POINTS).max_by_key(|&x| row[x].r).unwrap()
        };
        assert_eq!((brightest(0), brightest(1)), (290, 290));
    }
}
