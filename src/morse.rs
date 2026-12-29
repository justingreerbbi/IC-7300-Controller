//! Morse code as text: preparing messages to send, and reading received tones.

use std::collections::VecDeque;
use std::f32::consts::TAU;

/// The most characters the radio accepts in one command.
pub const CHUNK: usize = 30;

#[rustfmt::skip]
const TABLE: [(char, &str); 50] = [
    ('A', ".-"), ('B', "-..."), ('C', "-.-."), ('D', "-.."), ('E', "."), ('F', "..-."), ('G', "--."),
    ('H', "...."), ('I', ".."), ('J', ".---"), ('K', "-.-"), ('L', ".-.."), ('M', "--"), ('N', "-."),
    ('O', "---"), ('P', ".--."), ('Q', "--.-"), ('R', ".-."), ('S', "..."), ('T', "-"), ('U', "..-"),
    ('V', "...-"), ('W', ".--"), ('X', "-..-"), ('Y', "-.--"), ('Z', "--.."),
    ('0', "-----"), ('1', ".----"), ('2', "..---"), ('3', "...--"), ('4', "....-"), ('5', "....."),
    ('6', "-...."), ('7', "--..."), ('8', "---.."), ('9', "----."),
    ('/', "-..-."), ('?', "..--.."), ('.', ".-.-.-"), ('-', "-....-"), (',', "--..--"), (':', "---..."),
    ('\'', ".----."), ('(', "-.--."), (')', "-.--.-"), ('=', "-...-"), ('+', ".-.-."), ('"', ".-..-."),
    ('@', ".--.-."), ('#', "...-.-"),
];
/// `#` stands for the "end of contact" signal, which has no character of its own.
const END_OF_CONTACT: char = '#';

fn code(c: char) -> Option<&'static str> {
    TABLE.iter().find(|(t, _)| *t == c).map(|(_, code)| *code)
}

fn letter(code: &str) -> Option<char> {
    TABLE.iter().find(|(_, t)| *t == code).map(|(c, _)| *c)
}

/// Capitals and single spaces, or the characters Morse on this radio cannot carry.
pub fn clean(text: &str) -> Result<String, String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase();
    let mut bad: Vec<char> =
        text.chars().filter(|&c| c != ' ' && (c == END_OF_CONTACT || code(c).is_none())).collect();
    bad.sort_unstable();
    bad.dedup();
    if bad.is_empty() { Ok(text) } else { Err(bad.iter().map(char::to_string).collect::<Vec<_>>().join(" ")) }
}

/// Splits a cleaned message into pieces the radio accepts, between words where it can.
pub fn chunks(text: &str) -> VecDeque<String> {
    let mut out = VecDeque::new();
    let mut rest = text;
    while rest.len() > CHUNK {
        // The space stays with the first piece, so the gap between words is still sent.
        let at = rest[..CHUNK].rfind(' ').map_or(CHUNK, |i| i + 1);
        out.push_back(rest[..at].to_string());
        rest = &rest[at..];
    }
    if !rest.is_empty() {
        out.push_back(rest.to_string());
    }
    out
}

/// Seconds of key down (true) and key up (false), at a speed in words per minute.
pub fn timing(text: &str, wpm: f32) -> Vec<(bool, f32)> {
    let dot = 1.2 / wpm;
    let mut out: Vec<(bool, f32)> = Vec::new();
    for c in text.chars() {
        let Some(code) = code(c) else {
            // A word gap is seven dots, three of which follow the last letter already.
            out.push((false, 4.0 * dot));
            continue;
        };
        for element in code.chars() {
            out.push((true, if element == '-' { 3.0 * dot } else { dot }));
            out.push((false, dot));
        }
        out.push((false, 2.0 * dot));
    }
    out
}

pub fn seconds(text: &str, wpm: f32) -> f32 {
    timing(text, wpm).iter().map(|(_, s)| s).sum()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// The current transmission so far. Earlier letters can change as the speed becomes clear.
    Partial(String),
    /// The transmission is over.
    Done(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reception {
    pub tone: bool,
    pub pitch: f32,
    pub wpm: Option<f32>,
}

/// Tones to look for on each side of the radio's CW pitch, in hertz.
const SEARCH: i32 = 200;
const STEP: i32 = 25;
const HOP: f32 = 0.005;
/// How far a signal must rise above the average noise. Static alone rarely gets to three times.
const SIGNAL_TO_NOISE: f32 = 2.8;
/// Machine-sent Morse stays near 0.2, static near 0.55.
const MOST_UNEVEN: f32 = 0.38;
/// Marks to keep while waiting for something that looks like Morse.
const UNPROVEN: usize = 14;
/// Hops of history behind the noise measurement, which is six seconds.
const HISTORY: usize = 1200;

/// Turns receiver audio into text. Speed, tone and signal level are all worked out on the way.
pub struct Decoder {
    rate: f32,
    pitch: f32,
    samples: VecDeque<f32>,
    window: Vec<f32>,
    until_hop: usize,
    /// Average strength of each candidate tone.
    tones: Vec<f32>,
    strengths: VecDeque<f32>,
    peak: f32,
    floor: f32,
    /// The last few seconds of levels, for telling a signal from the noise around it.
    recent: VecDeque<f32>,
    /// The average level of the noise alone.
    noise: f32,
    /// Hops left to learn the noise level before reading anything.
    settling: u32,
    on: bool,
    /// Hops since the key last changed.
    held: u32,
    /// Lengths of the current transmission's key-downs and key-ups in hops, starting with a key-down.
    marks: Vec<u32>,
    gaps: Vec<u32>,
    dot: f32,
    shown: String,
}

impl Decoder {
    pub fn new(rate: f32, pitch: f32) -> Decoder {
        let length = (rate * 0.020) as usize;
        let window =
            (0..length).map(|i| 0.5 - 0.5 * (TAU * (i as f32 + 0.5) / length as f32).cos()).collect();
        Decoder {
            rate,
            pitch,
            samples: VecDeque::from(vec![0.0; length]),
            window,
            until_hop: (rate * HOP) as usize,
            tones: vec![0.0; (2 * SEARCH / STEP + 1) as usize],
            strengths: VecDeque::new(),
            peak: 0.0,
            floor: 0.0,
            recent: VecDeque::new(),
            noise: 0.0,
            settling: 100,
            on: false,
            held: 0,
            marks: Vec::new(),
            gaps: Vec::new(),
            // 20 words per minute until there is something to measure.
            dot: 0.06 / HOP,
            shown: String::new(),
        }
    }

    pub fn set_pitch(&mut self, pitch: f32) {
        if (pitch - self.pitch).abs() > 1.0 {
            self.pitch = pitch;
            self.tones.fill(0.0);
        }
    }

    pub fn reception(&self) -> Reception {
        let wpm = (self.marks.len() >= 5).then_some(1.2 / (self.dot * HOP));
        Reception { tone: self.on, pitch: self.tone_hz(self.best_tone()), wpm }
    }

    pub fn push(&mut self, audio: &[f32]) -> Vec<Heard> {
        let mut heard = Vec::new();
        for &sample in audio {
            self.samples.pop_front();
            self.samples.push_back(sample);
            self.until_hop -= 1;
            if self.until_hop == 0 {
                self.until_hop = (self.rate * HOP) as usize;
                let strength = self.measure();
                heard.extend(self.key(strength));
            }
        }
        heard
    }

    /// Ends the current transmission early, for example when the radio starts to transmit.
    pub fn finish(&mut self) -> Option<Heard> {
        let text = self.text();
        let worth_showing = self.has_letters();
        self.marks.clear();
        self.gaps.clear();
        self.shown.clear();
        self.on = false;
        self.held = 0;
        worth_showing.then_some(Heard::Done(text))
    }

    fn tone_hz(&self, i: usize) -> f32 {
        self.pitch + (i as i32 * STEP - SEARCH) as f32
    }

    fn best_tone(&self) -> usize {
        (0..self.tones.len()).max_by(|&a, &b| self.tones[a].total_cmp(&self.tones[b])).unwrap_or(0)
    }

    /// The strength of the strongest nearby tone over the last 20 milliseconds.
    fn measure(&mut self) -> f32 {
        let mut now = Vec::with_capacity(self.tones.len());
        for i in 0..self.tones.len() {
            let c = 2.0 * (TAU * self.tone_hz(i) / self.rate).cos();
            let (mut a, mut b) = (0.0f32, 0.0f32);
            for (sample, weight) in self.samples.iter().zip(&self.window) {
                (a, b) = (sample * weight + c * a - b, a);
            }
            now.push((a * a + b * b - c * a * b).max(0.0).sqrt() / self.window.len() as f32);
        }
        // Quick to find a new signal, then about a second of memory so it does not jump between letters.
        let loudest = now.iter().copied().fold(0.0, f32::max);
        let new = self.marks.is_empty() || loudest > 3.0 * self.tones[self.best_tone()];
        let speed = if new { 0.04 } else { 0.005 };
        for (average, now) in self.tones.iter_mut().zip(&now) {
            *average += (now - *average) * speed;
        }
        now[self.best_tone()]
    }

    /// The quietest part of the recent past is noise, even while someone is sending.
    fn measure_noise(&mut self, level: f32) {
        self.recent.push_back(level);
        if self.recent.len() > HISTORY {
            self.recent.pop_front();
        }
        if self.recent.len().is_multiple_of(20)
            || self.recent.len() == HISTORY && self.held.is_multiple_of(20)
        {
            let mut sorted: Vec<f32> = self.recent.iter().copied().collect();
            let quarter = sorted.len() / 4;
            let (_, &mut quiet, _) = sorted.select_nth_unstable_by(quarter, f32::total_cmp);
            // In plain static a quarter of the levels lie below 0.6 times the average.
            self.noise = quiet / 0.6;
        }
    }

    fn key(&mut self, strength: f32) -> Option<Heard> {
        self.strengths.push_back(strength);
        if self.strengths.len() > 3 {
            self.strengths.pop_front();
        }
        let mut recent: Vec<f32> = self.strengths.iter().copied().collect();
        recent.sort_by(f32::total_cmp);
        let level = recent[recent.len() / 2];
        self.measure_noise(level);

        if self.settling > 0 {
            self.settling -= 1;
            self.floor = if self.floor == 0.0 { level } else { self.floor * 0.95 + level * 0.05 };
            self.peak = self.floor;
            return None;
        }

        // The peak falls and the floor rises slowly, so both follow fading.
        self.peak =
            if level > self.peak { self.peak + (level - self.peak) * 0.3 } else { self.peak * 0.9985 };
        self.floor += (level - self.floor) * if level < self.floor { 0.1 } else { 0.002 };
        let clear = self.peak > self.noise * SIGNAL_TO_NOISE && self.peak > 1e-5;
        let part = if self.on { 0.35 } else { 0.5 };
        let on = clear && level > self.floor + (self.peak - self.floor) * part;

        self.held += 1;
        if on != self.on {
            let length = std::mem::take(&mut self.held);
            self.on = on;
            if !on {
                // Longer than a dash at 5 words per minute is a carrier, not Morse.
                if length as f32 * HOP > 0.9 {
                    return self.finish();
                }
                self.marks.push(length);
                self.drop_blip();
                self.measure_speed();
                return self.update();
            }
            if !self.marks.is_empty() {
                self.gaps.push(length);
            }
            return None;
        }

        // Two seconds of silence, or longer for slow senders, ends a transmission.
        let quiet = self.held as f32 * HOP;
        if !self.on && !self.marks.is_empty() && quiet > (15.0 * self.dot * HOP).max(2.0) {
            return self.finish();
        }
        None
    }

    /// Takes back a key-down far too short to be a dot, such as a crackle of static.
    fn drop_blip(&mut self) {
        let Some(&last) = self.marks.last() else { return };
        if last as f32 > (self.dot * 0.3).max(2.0) {
            return;
        }
        self.marks.pop();
        if let Some(before) = self.gaps.pop() {
            self.held = before + last;
        }
    }

    /// Finds the dot length by splitting the key-downs into a short and a long group.
    fn measure_speed(&mut self) {
        // With enough to go on, the dot length that explains most of the timing wins. One crackle
        // of static then cannot upset it.
        if self.marks.len() >= 8 {
            let speeds = (0..=60).map(|i| 0.020 / HOP * 12f32.powf(i as f32 / 60.0));
            if let Some((_, dot)) =
                speeds.map(|dot| (self.unevenness(dot), dot)).min_by(|a, b| a.0.total_cmp(&b.0))
            {
                self.dot = dot;
            }
            return;
        }
        let mut marks: Vec<f32> = self.marks.iter().rev().take(60).map(|&m| m as f32).collect();
        marks.sort_by(f32::total_cmp);
        let split = (1..marks.len())
            .max_by(|&a, &b| (marks[a] / marks[a - 1]).total_cmp(&(marks[b] / marks[b - 1])))
            .filter(|&i| marks[i] / marks[i - 1] > 1.5);
        let average = |m: &[f32]| m.iter().sum::<f32>() / m.len() as f32;
        let dot = match split {
            Some(i) => (average(&marks[..i]) + average(&marks[i..]) / 3.0) / 2.0,
            None if marks.len() >= 3 => {
                // All one length: the gaps inside a letter say whether they are dots or dashes.
                let shortest = self.gaps.iter().copied().min().unwrap_or(0) as f32;
                let mark = average(&marks);
                if mark > 2.0 * shortest { mark / 3.0 } else { mark }
            }
            None => return,
        };
        // 5 to 60 words per minute.
        self.dot = dot.clamp(0.020 / HOP, 0.240 / HOP);
    }

    fn letters(&self) -> Vec<(String, bool)> {
        let mut letters = Vec::new();
        let mut code = String::new();
        for (i, &mark) in self.marks.iter().enumerate() {
            code.push(if mark as f32 > 2.0 * self.dot { '-' } else { '.' });
            let gap = self.gaps.get(i).map_or(f32::INFINITY, |&g| g as f32);
            if gap > 2.0 * self.dot {
                letters.push((std::mem::take(&mut code), gap > 5.0 * self.dot));
            }
        }
        letters
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for (code, word_ends) in self.letters() {
            match letter(&code) {
                Some(END_OF_CONTACT) => text.push_str("<SK>"),
                Some(c) => text.push(c),
                None => text.push('_'),
            }
            if word_ends {
                text.push(' ');
            }
        }
        text.trim_end().to_string()
    }

    /// How unevenly timed the recent keying is. Morse has two lengths of mark and three of gap,
    /// while static has every length.
    fn unevenness(&self, dot: f32) -> f32 {
        let average = |lengths: &[u32], proper: &[f32]| {
            let off = |&length: &u32| {
                let length = length as f32 / dot;
                proper.iter().map(|p| (length / p).ln().abs()).fold(f32::INFINITY, f32::min)
            };
            let recent = lengths.len().min(40);
            lengths.iter().rev().take(recent).map(off).sum::<f32>() / recent.max(1) as f32
        };
        average(&self.marks, &[1.0, 3.0]) + average(&self.gaps, &[1.0, 3.0, 7.0])
    }

    /// Whether this is a transmission and not a few crackles of static.
    fn has_letters(&self) -> bool {
        if self.shown.is_empty() && (self.marks.len() < 6 || self.unevenness(self.dot) > MOST_UNEVEN) {
            return false;
        }
        self.letters().iter().any(|(code, _)| code.len() >= 3 && code.contains('-') && letter(code).is_some())
    }

    fn update(&mut self) -> Option<Heard> {
        if !self.has_letters() {
            if self.marks.len() > UNPROVEN {
                self.marks.remove(0);
                self.gaps.remove(0);
            }
            return None;
        }
        let text = self.text();
        if text == self.shown {
            return None;
        }
        self.shown.clone_from(&text);
        Some(Heard::Partial(text))
    }
}

/// Makes the sound of a message, for the simulator and tests.
pub fn tone(text: &str, wpm: f32, pitch: f32, rate: f32) -> Vec<f32> {
    let mut out = Vec::new();
    let ramp = rate * 0.004;
    for (on, seconds) in timing(text, wpm) {
        let n = (seconds * rate) as usize;
        for i in 0..n {
            let edge = (i.min(n - 1 - i) as f32 / ramp).min(1.0);
            let level = if on { 0.2 * edge } else { 0.0 };
            out.push(level * (TAU * pitch * out.len() as f32 / rate).sin());
        }
    }
    out
}

/// White noise with a roughly normal spread, reproducible from its seed.
pub struct Noise(pub u32);

impl Noise {
    pub fn sample(&mut self) -> f32 {
        let mut sum = 0.0;
        for _ in 0..6 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            sum += self.0 as f32 / u32::MAX as f32 - 0.5;
        }
        sum * std::f32::consts::SQRT_2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 12_000.0;

    /// Everything decoded from audio with noise of the given level around it.
    fn hear(audio: &[f32], noise: f32, pitch: f32) -> Vec<String> {
        let mut noise_source = Noise(7);
        let quiet = vec![0.0; (RATE * 2.5) as usize];
        let mut decoder = Decoder::new(RATE, pitch);
        let mut out = Vec::new();
        for part in [&quiet[..RATE as usize], audio, &quiet] {
            let noisy: Vec<f32> = part.iter().map(|s| s + noise * noise_source.sample()).collect();
            for heard in noisy.chunks(480).flat_map(|c| decoder.push(c)) {
                if let Heard::Done(text) = heard {
                    out.push(text);
                }
            }
        }
        out
    }

    const MESSAGE: &str = "CQ CQ DE W1AW/7 W1AW/7 PSE K";

    #[test]
    fn reads_common_speeds() {
        for wpm in [8.0, 13.0, 18.0, 25.0, 35.0] {
            assert_eq!(hear(&tone(MESSAGE, wpm, 600.0, RATE), 0.01, 600.0), [MESSAGE], "{wpm} wpm");
        }
    }

    #[test]
    fn reads_through_noise_and_off_tune() {
        // Noise as strong as the tone itself, across the whole audio band.
        assert_eq!(hear(&tone(MESSAGE, 18.0, 600.0, RATE), 0.14, 600.0), [MESSAGE]);
        assert_eq!(hear(&tone(MESSAGE, 18.0, 690.0, RATE), 0.05, 600.0), [MESSAGE]);
    }

    /// How much of a message survives as noise rises. Run with `--ignored --nocapture`.
    #[test]
    #[ignore = "prints a table"]
    fn accuracy_table() {
        for noise in [0.05, 0.1, 0.14, 0.2, 0.28] {
            for (wpm, pitch) in [(12.0, 600.0), (18.0, 680.0), (25.0, 540.0)] {
                println!("{noise} {wpm} {pitch}: {:?}", hear(&tone(MESSAGE, wpm, pitch, RATE), noise, 600.0));
            }
        }
    }

    #[test]
    fn each_transmission_is_its_own_line() {
        let mut audio = tone("UR RST 599", 20.0, 600.0, RATE);
        audio.extend(vec![0.0; (RATE * 3.0) as usize]);
        audio.extend(tone("R TU 73", 14.0, 620.0, RATE));
        assert_eq!(hear(&audio, 0.02, 600.0), ["UR RST 599", "R TU 73"]);
    }

    #[test]
    fn noise_alone_says_nothing() {
        for seed_level in [0.01, 0.1, 0.3] {
            assert!(hear(&vec![0.0; (RATE * 30.0) as usize], seed_level, 600.0).is_empty());
        }
    }

    #[test]
    fn prepares_messages() {
        assert_eq!(clean("  cq  de w1aw k\n").unwrap(), "CQ DE W1AW K");
        assert_eq!(clean("50% & é#").unwrap_err(), "# % & É");
        let long = "THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG 0123456789012345678901234567890123456789";
        let parts = chunks(long);
        assert!(parts.iter().all(|p| p.len() <= CHUNK));
        assert_eq!(parts.iter().map(String::as_str).collect::<String>(), long);
        assert_eq!(parts[0], "THE QUICK BROWN FOX JUMPS ");
    }

    #[test]
    fn paris_sets_the_speed() {
        // By definition, sending PARIS twenty times at 20 words per minute takes a minute.
        assert!((seconds("PARIS ", 20.0) * 20.0 - 60.0).abs() < 0.01);
    }
}
