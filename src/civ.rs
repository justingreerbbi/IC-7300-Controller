//! Icom CI-V framing and data encoding.

pub const CONTROLLER: u8 = 0xE0;
pub const IC7300: u8 = 0x94;
const PREAMBLE: u8 = 0xFE;
const END: u8 = 0xFD;
pub const OK: u8 = 0xFB;
pub const NG: u8 = 0xFA;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub to: u8,
    pub from: u8,
    /// Command byte, sub-command and data, without the address bytes or terminator.
    pub body: Vec<u8>,
}

pub fn encode(to: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 5);
    out.extend([PREAMBLE, PREAMBLE, to, CONTROLLER]);
    out.extend_from_slice(body);
    out.push(END);
    out
}

/// Splits a serial byte stream into frames, skipping noise and collided frames.
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn next_frame(&mut self) -> Option<Frame> {
        while let Some(end) = self.buf.iter().position(|&b| b == END) {
            let raw: Vec<u8> = self.buf.drain(..=end).collect();
            let raw = &raw[..end];
            // The frame starts after the last preamble pair. Neither 0xFE nor 0xFD can occur in data.
            let Some(start) = raw.windows(2).rposition(|w| w == [PREAMBLE, PREAMBLE]) else {
                continue;
            };
            let content = &raw[start + 2..];
            if content.len() >= 3 && !content.contains(&PREAMBLE) {
                return Some(Frame { to: content[0], from: content[1], body: content[2..].to_vec() });
            }
        }
        // A line carrying something other than CI-V never sends a terminator.
        if self.buf.len() > 4096 {
            self.buf.clear();
        }
        None
    }
}

fn to_bcd(n: u8) -> u8 {
    (n / 10) << 4 | (n % 10)
}

fn from_bcd(b: u8) -> Option<u8> {
    let (hi, lo) = (b >> 4, b & 0x0F);
    (hi < 10 && lo < 10).then_some(hi * 10 + lo)
}

/// Frequencies are five BCD bytes, least significant pair first.
pub fn encode_freq(mut hz: u64) -> [u8; 5] {
    let mut out = [0; 5];
    for b in &mut out {
        *b = to_bcd((hz % 100) as u8);
        hz /= 100;
    }
    out
}

pub fn decode_freq(data: &[u8]) -> Option<u64> {
    if data.len() != 5 {
        return None;
    }
    data.iter().rev().try_fold(0, |acc, &b| Some(acc * 100 + u64::from(from_bcd(b)?)))
}

/// Levels are two BCD bytes, most significant pair first.
pub fn encode_level(v: u16) -> [u8; 2] {
    [to_bcd((v / 100) as u8), to_bcd((v % 100) as u8)]
}

pub fn decode_level(data: &[u8]) -> Option<u16> {
    match data {
        [hi, lo] => Some(u16::from(from_bcd(*hi)?) * 100 + u16::from(from_bcd(*lo)?)),
        _ => None,
    }
}

pub fn encode_byte(v: u8) -> u8 {
    to_bcd(v)
}

pub fn decode_byte(b: u8) -> Option<u8> {
    from_bcd(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequency_round_trip() {
        assert_eq!(encode_freq(14_074_000), [0x00, 0x40, 0x07, 0x14, 0x00]);
        for hz in [30_000, 7_123_456, 14_074_000, 50_313_000, 74_800_000] {
            assert_eq!(decode_freq(&encode_freq(hz)), Some(hz));
        }
        assert_eq!(decode_freq(&[0xFF, 0, 0, 0, 0]), None);
    }

    #[test]
    fn level_round_trip() {
        assert_eq!(encode_level(255), [0x02, 0x55]);
        for v in 0..=255 {
            assert_eq!(decode_level(&encode_level(v)), Some(v));
        }
    }

    #[test]
    fn decoder_handles_split_noise_and_collisions() {
        let mut d = Decoder::default();
        d.push(&[0x12, 0xFE]);
        assert_eq!(d.next_frame(), None);
        d.push(&[0xFE, 0xE0, 0x94, 0xFB, 0xFD, 0xFE, 0xFE, 0xE0, 0xFE, 0xFE, 0xE0, 0x94, 0x03]);
        assert_eq!(d.next_frame().unwrap().body, [OK]);
        assert_eq!(d.next_frame(), None);
        d.push(&[0xFD]);
        assert_eq!(d.next_frame().unwrap().body, [0x03]);
    }
}
