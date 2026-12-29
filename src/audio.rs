//! Listens to the radio's USB sound input and hands it to the Morse decoder.

use crate::morse::{Decoder, Heard, Noise, Reception, tone};
use crate::simulator;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

/// How the IC-7300's sound chip names itself.
const RADIO_INPUT: &str = "USB Audio CODEC";
/// Plenty for Morse tones, and much less work than the full rate.
const RATE: u32 = 12_000;
const RETRY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub enum AudioEvent {
    Listening(String),
    Problem(String),
    Heard(Heard),
    Reception(Reception),
}

/// What the rest of the app tells the listener while it runs.
#[derive(Default)]
pub struct Controls {
    /// The radio's CW pitch in hertz.
    pub pitch: AtomicU32,
    /// Set while the radio transmits or is not in a CW mode.
    pub muted: AtomicBool,
    stopped: AtomicBool,
}

/// Listens until dropped.
pub struct Listener {
    pub controls: Arc<Controls>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.controls.stopped.store(true, Relaxed);
    }
}

/// Names of the sound inputs, the radio's first.
pub fn inputs() -> Vec<String> {
    let mut names: Vec<String> = cpal::default_host()
        .input_devices()
        .map(|devices| devices.filter_map(|d| name(&d)).collect())
        .unwrap_or_default();
    names.sort_by_key(|n| !n.contains(RADIO_INPUT));
    names
}

fn name(device: &Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

/// Listens to the named input, or finds the radio's own.
pub fn listen(input: Option<String>, on_event: impl Fn(AudioEvent) + Send + 'static) -> Listener {
    let controls = Arc::new(Controls::default());
    controls.pitch.store(600, Relaxed);
    let shared = controls.clone();
    std::thread::Builder::new()
        .name("morse".into())
        .spawn(move || run(input, &shared, &on_event))
        .expect("the system can start a thread");
    Listener { controls }
}

fn run(input: Option<String>, controls: &Controls, emit: &dyn Fn(AudioEvent)) {
    if simulator::enabled() {
        return simulate(controls, emit);
    }
    let mut last_problem = String::new();
    while !controls.stopped.load(Relaxed) {
        let (tx, rx) = mpsc::channel();
        let problem = match open(input.as_deref(), tx) {
            // The stream records until it is dropped at the end of this block.
            Ok((_stream, device, rate)) => {
                last_problem.clear();
                emit(AudioEvent::Listening(device));
                decode(&rx, rate, controls, emit);
                "The radio's sound input stopped".to_string()
            }
            Err(problem) => problem,
        };
        if controls.stopped.load(Relaxed) {
            return;
        }
        if problem != last_problem {
            emit(AudioEvent::Problem(problem.clone()));
            last_problem = problem;
        }
        std::thread::sleep(RETRY);
    }
}

/// Starts recording. The channel closes if the device goes away.
fn open(input: Option<&str>, tx: Sender<Vec<f32>>) -> Result<(cpal::Stream, String, f32), String> {
    let wanted = input.unwrap_or(RADIO_INPUT);
    let device = cpal::default_host()
        .input_devices()
        .map_err(|e| format!("Could not list sound inputs: {e}"))?
        .find(|d| name(d).is_some_and(|n| n.contains(wanted)))
        .ok_or("The radio's sound input was not found. Check the USB cable, or pick another input.")?;
    let label = name(&device).unwrap_or_default();
    let failed = |e: cpal::Error| format!("Could not listen to {label}: {e}");
    let config = device.default_input_config().map_err(failed)?;
    let (channels, format) = (usize::from(config.channels()), config.sample_format());
    let mut down = Downsampler::new(config.sample_rate(), channels);
    let rate = config.sample_rate() as f32 * channels as f32 / down.group as f32;

    /// Dropping the sender from the error callback is what ends `decode`.
    macro_rules! stream {
        ($sample:ty, $scale:expr) => {{
            let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
            let on_error = tx.clone();
            device.build_input_stream(
                config.into(),
                move |data: &[$sample], _: &_| {
                    let audio = down.push(data.iter().map(|&s| f32::from(s) * $scale));
                    if let Ok(tx) = tx.lock()
                        && let Some(tx) = tx.as_ref()
                    {
                        let _ = tx.send(audio);
                    }
                },
                move |e: cpal::Error| {
                    use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
                    if !matches!(e.kind(), DeviceChanged | RealtimeDenied | Xrun)
                        && let Ok(mut tx) = on_error.lock()
                    {
                        tx.take();
                    }
                },
                None,
            )
        }};
    }
    let stream = match format {
        SampleFormat::F32 => stream!(f32, 1.0),
        SampleFormat::I16 => stream!(i16, 1.0 / 32_768.0),
        other => return Err(format!("{label} uses a sound format the app cannot read ({other})")),
    }
    .map_err(failed)?;
    stream.play().map_err(failed)?;
    Ok((stream, label, rate))
}

/// Mixes to one channel and averages groups of samples to lower the rate.
struct Downsampler {
    /// Samples averaged into one, over all channels.
    group: usize,
    sum: f32,
    count: usize,
}

impl Downsampler {
    fn new(rate: u32, channels: usize) -> Downsampler {
        Downsampler { group: channels * (rate / RATE).max(1) as usize, sum: 0.0, count: 0 }
    }

    fn push(&mut self, samples: impl Iterator<Item = f32>) -> Vec<f32> {
        let mut out = Vec::new();
        for s in samples {
            self.sum += s;
            self.count += 1;
            if self.count == self.group {
                out.push(self.sum / self.group as f32);
                (self.sum, self.count) = (0.0, 0);
            }
        }
        out
    }
}

struct Ear<'a> {
    decoder: Decoder,
    controls: &'a Controls,
    emit: &'a dyn Fn(AudioEvent),
    muted: bool,
    last: Reception,
}

impl<'a> Ear<'a> {
    fn new(rate: f32, controls: &'a Controls, emit: &'a dyn Fn(AudioEvent)) -> Ear<'a> {
        let decoder = Decoder::new(rate, controls.pitch.load(Relaxed) as f32);
        Ear { decoder, controls, emit, muted: false, last: Reception::default() }
    }

    fn push(&mut self, audio: &[f32]) {
        let muted = self.controls.muted.load(Relaxed);
        if muted
            && !self.muted
            && let Some(heard) = self.decoder.finish()
        {
            (self.emit)(AudioEvent::Heard(heard));
        }
        if muted != self.muted {
            self.last = Reception::default();
            (self.emit)(AudioEvent::Reception(self.last));
        }
        self.muted = muted;
        if muted {
            return;
        }
        self.decoder.set_pitch(self.controls.pitch.load(Relaxed) as f32);
        for heard in self.decoder.push(audio) {
            (self.emit)(AudioEvent::Heard(heard));
        }
        let now = self.decoder.reception();
        if now != self.last {
            self.last = now;
            (self.emit)(AudioEvent::Reception(now));
        }
    }
}

fn decode(rx: &Receiver<Vec<f32>>, rate: f32, controls: &Controls, emit: &dyn Fn(AudioEvent)) {
    let mut ear = Ear::new(rate, controls, emit);
    while !controls.stopped.load(Relaxed) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(audio) => ear.push(&audio),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Plays one side of a short contact, over and over. It waits while the user transmits.
fn simulate(controls: &Controls, emit: &dyn Fn(AudioEvent)) {
    const SCRIPT: [&str; 3] =
        ["CQ CQ DE W1AW W1AW K", "N0CALL DE W1AW UR RST 579 579 K", "N0CALL DE W1AW TU 73"];
    const PART: Duration = Duration::from_millis(40);
    emit(AudioEvent::Listening("Simulated radio".into()));
    let rate = RATE as f32;
    let mut ear = Ear::new(rate, controls, emit);
    let mut noise = Noise(11);
    for text in SCRIPT.into_iter().cycle() {
        while controls.muted.load(Relaxed) && !controls.stopped.load(Relaxed) {
            ear.push(&[]);
            std::thread::sleep(PART);
        }
        let mut audio = vec![0.0; (rate * 3.0) as usize];
        audio.extend(tone(text, 20.0, controls.pitch.load(Relaxed) as f32, rate));
        // Room for the decoder to notice the end.
        audio.extend(vec![0.0; (rate * 3.0) as usize]);
        for part in audio.chunks((rate * PART.as_secs_f32()) as usize) {
            if controls.stopped.load(Relaxed) {
                return;
            }
            let noisy: Vec<f32> = part.iter().map(|s| s + 0.03 * noise.sample()).collect();
            ear.push(&noisy);
            if controls.muted.load(Relaxed) {
                break;
            }
            std::thread::sleep(PART);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_channels_and_lowers_the_rate() {
        let mut d = Downsampler::new(48_000, 2);
        let mut out = d.push([1.0, 0.0].into_iter().cycle().take(6));
        out.extend(d.push([1.0, 0.0].into_iter().cycle().take(12)));
        assert_eq!(out, [0.5, 0.5]);
    }
}
