//! A stand-in for the radio, for trying or developing the app without one.
//! Set `IC7300_SIMULATE=1` to use it.

use crate::civ::{self, Decoder};
use crate::radio::{Found, Link, Radio};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const SWEEP_TIME: Duration = Duration::from_millis(70);
/// Offset from 14.074 MHz in hertz, width in hertz, and strength.
const SIGNALS: [(f64, f64, f64); 9] = [
    (-21_000.0, 90.0, 70.0),
    (-13_400.0, 2_400.0, 45.0),
    (-6_000.0, 120.0, 95.0),
    (600.0, 60.0, 60.0),
    (1_150.0, 60.0, 90.0),
    (1_900.0, 60.0, 50.0),
    (2_500.0, 60.0, 75.0),
    (11_800.0, 2_600.0, 60.0),
    (19_500.0, 100.0, 40.0),
];

pub fn enabled() -> bool {
    std::env::var_os("IC7300_SIMULATE").is_some()
}

pub fn connect() -> Found {
    Found { radio: Radio::with_link(Box::new(Simulator::default())), path: "simulator".into(), baud: 115_200 }
}

struct Simulator {
    decoder: Decoder,
    registers: HashMap<Vec<u8>, Vec<u8>>,
    out: Vec<u8>,
    last_sweep: Instant,
    noise: u32,
    transmitting_until: Instant,
}

impl Default for Simulator {
    fn default() -> Self {
        let registers = [
            (vec![0x03], civ::encode_freq(14_074_000).to_vec()),
            (vec![0x26, 0x00], vec![0x01, 0x01, 0x01]),
            (vec![0x1A, 0x03], vec![0x34]),
            (vec![0x15, 0x02], vec![0x01, 0x42]),
            (vec![0x15, 0x11], vec![0x01, 0x43]),
            (vec![0x15, 0x12], vec![0x00, 0x20]),
            (vec![0x15, 0x13], vec![0x00, 0x30]),
            (vec![0x14, 0x09], vec![0x01, 0x28]),
            (vec![0x14, 0x0C], vec![0x00, 0x85]),
            (vec![0x14, 0x01], vec![0x00, 0x72]),
            (vec![0x14, 0x02], vec![0x02, 0x55]),
            (vec![0x14, 0x03], vec![0x00, 0x00]),
            (vec![0x14, 0x06], vec![0x00, 0x90]),
            (vec![0x14, 0x0A], vec![0x01, 0x28]),
            (vec![0x14, 0x12], vec![0x01, 0x28]),
            (vec![0x16, 0x02], vec![0x01]),
            (vec![0x16, 0x12], vec![0x02]),
            (vec![0x27, 0x10], vec![0x01]),
            (vec![0x27, 0x15], [&[0x00][..], &civ::encode_freq(25_000)].concat()),
        ];
        Simulator {
            decoder: Decoder::default(),
            registers: registers.into(),
            out: Vec::new(),
            last_sweep: Instant::now(),
            noise: 1,
            transmitting_until: Instant::now(),
        }
    }
}

impl Simulator {
    fn reply(&mut self, body: &[u8]) {
        self.out.extend([0xFE, 0xFE, civ::CONTROLLER, civ::IC7300]);
        self.out.extend_from_slice(body);
        self.out.push(0xFD);
    }

    fn answer(&mut self, body: &[u8]) {
        let one_byte = matches!(body[0], 0x03 | 0x05 | 0x07 | 0x0F | 0x11 | 0x17);
        let (command, data) = body.split_at(if one_byte { 1 } else { 2 }.min(body.len()));
        let key = if command == [0x05] { vec![0x03] } else { command.to_vec() };
        match (command, data) {
            ([0x19, 0x00], []) => self.reply(&[0x19, 0x00, civ::IC7300]),
            ([0x1C, 0x00], []) => {
                let on = self.transmitting_until > Instant::now();
                self.reply(&[0x1C, 0x00, on.into()]);
            }
            ([0x17], [0xFF]) => {
                self.transmitting_until = Instant::now();
                self.reply(&[civ::OK]);
            }
            ([0x17], text) if text.len() > crate::morse::CHUNK => self.reply(&[civ::NG]),
            ([0x17], text) => {
                let on = |key: &[u8], values: &[u8]| {
                    self.registers.get(key).and_then(|v| v.first()).is_some_and(|v| values.contains(v))
                };
                if on(&[0x26, 0x00], &[0x03, 0x07]) && on(&[0x16, 0x47], &[1, 2]) {
                    let level = self.registers.get(&[0x14, 0x0C][..]).and_then(|v| civ::decode_level(v));
                    let wpm = crate::radio::key_speed_wpm(level.unwrap_or(0));
                    let seconds = crate::morse::seconds(&String::from_utf8_lossy(text), wpm);
                    self.transmitting_until =
                        self.transmitting_until.max(Instant::now()) + Duration::from_secs_f32(seconds);
                }
                self.reply(&[civ::OK]);
            }
            ([0x1A, 0x01], &[band, _]) => {
                let hz = civ::decode_byte(band)
                    .and_then(|n| crate::bands::BANDS.iter().find(|b| b.memory == Some(n)))
                    .map_or(14_074_000, |b| b.low + 74_000);
                let memory = [body, &civ::encode_freq(hz), &[0x01, 0x01, 0x00]].concat();
                self.reply(&memory);
            }
            // The scope settings name the scope they read, which is always 0.
            (&[0x27, 0x14 | 0x15], [0x00]) | (_, []) => {
                let value = self.registers.get(&key).cloned().unwrap_or_else(|| vec![0]);
                self.reply(&[command, &value].concat());
            }
            _ => {
                self.registers.insert(key, data.to_vec());
                self.reply(&[civ::OK]);
            }
        }
    }

    fn random(&mut self) -> f64 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 17;
        self.noise ^= self.noise << 5;
        f64::from(self.noise) / f64::from(u32::MAX)
    }

    fn sweep(&mut self) {
        let read = |key: &[u8], skip: usize| {
            self.registers.get(key).and_then(|v| civ::decode_freq(&v[skip..])).unwrap_or(25_000)
        };
        let (center, span) = (read(&[0x03], 0), read(&[0x27, 0x15], 1));
        let fixed = self.registers.get(&[0x27, 0x14][..]).is_some_and(|v| v.last() == Some(&1));
        let (a, b) = if fixed { (14_000_000, 14_350_000) } else { (center, span) };
        let (low, high) = if fixed { (a, b) } else { (a.saturating_sub(b), a + b) };

        let mut header = vec![0x27, 0x00, 0x00, 0x01, 0x11, fixed.into()];
        header.extend(civ::encode_freq(a));
        header.extend(civ::encode_freq(b));
        header.push(0);
        self.reply(&header);

        let step = (high - low) as f64 / crate::scope::POINTS as f64;
        let levels: Vec<u8> = (0..crate::scope::POINTS)
            .map(|i| {
                let hz = low as f64 + (i as f64 + 0.5) * step - 14_074_000.0;
                let mut level = 18.0 + self.random() * 14.0;
                for (at, width, strength) in SIGNALS {
                    let away = ((hz - at).abs() - width / 2.0).max(0.0) / step.max(40.0);
                    let voice = if width > 1_000.0 { 0.4 + 0.6 * self.random() } else { 1.0 };
                    level += strength * voice * (-away * away).exp();
                }
                level.min(160.0) as u8
            })
            .collect();
        for (i, chunk) in levels.chunks(50).enumerate() {
            self.reply(&[&[0x27, 0x00, 0x00, civ::encode_byte(i as u8 + 2), 0x11], chunk].concat());
        }
    }
}

impl Link for Simulator {
    fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.decoder.push(bytes);
        while let Some(frame) = self.decoder.next_frame() {
            self.answer(&frame.body);
        }
        Ok(())
    }

    fn receive(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let streaming = self.registers.get(&[0x27, 0x11][..]).is_some_and(|v| v == &[1]);
        if streaming && self.last_sweep.elapsed() >= SWEEP_TIME {
            self.last_sweep = Instant::now();
            self.sweep();
        }
        if self.out.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let n = self.out.len().min(buf.len());
        buf[..n].copy_from_slice(&self.out[..n]);
        self.out.drain(..n);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_sweeps_between_other_commands() {
        let mut radio = connect().radio;
        radio.identify(civ::IC7300).unwrap();
        radio.start_scope().unwrap();
        radio.set_span(50_000).unwrap();
        let start = Instant::now();
        let mut sweeps = Vec::new();
        while start.elapsed() < Duration::from_millis(400) {
            assert_eq!(radio.frequency().unwrap(), 14_074_000);
            radio.listen(Duration::from_millis(20)).unwrap();
            sweeps.extend(radio.take_sweeps());
        }
        assert!(sweeps.len() >= 3, "{}", sweeps.len());
        assert_eq!((sweeps[1].low, sweeps[1].high), (14_024_000, 14_124_000));
        radio.stop_scope().unwrap();
    }
}
