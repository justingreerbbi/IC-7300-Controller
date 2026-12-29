//! Owns the radio on its own thread, so a slow serial line never stalls the window.

use crate::bands::{BANDS, SIXTY_METERS};
use crate::radio::{self, Error, Found, MAX_HZ, MIN_HZ, Meters, Mode, ModeSet, Param, Radio, Result};
use crate::scope::Sweep;
use crate::store::Preset;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(3);
/// The only speed at which the radio streams its scope.
const SCOPE_BAUD: u32 = 115_200;
/// Consecutive silent polls before the radio counts as gone.
const MAX_SILENCE: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `port: None` finds the radio.
    Connect {
        port: Option<String>,
        baud: Option<u32>,
    },
    Frequency(u64),
    /// Moves by a number of hertz.
    Tune(i64),
    Mode(Mode),
    Data(bool),
    Filter(u8),
    Width(u8),
    Set(Param, u16),
    Band(usize),
    Vfo(bool),
    CopyVfo,
    Recall(Box<Preset>),
    /// Half-width of the scope in hertz.
    Span(u32),
    ScopeFixed(bool),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub frequency: u64,
    pub mode: Option<ModeSet>,
    pub width: Option<u8>,
    pub params: [Option<u16>; Param::COUNT],
    pub meters: Meters,
}

#[derive(Debug, Clone)]
pub enum Event {
    Searching,
    Connected {
        path: String,
        baud: u32,
    },
    Offline(String),
    State(Snapshot),
    Notice(String),
    /// Whether the radio will stream its scope at its current settings.
    ScopeAvailable(bool),
    Sweeps(Vec<Sweep>),
}

/// The thread ends, and puts the radio's scope switches back, when the sender is dropped.
pub fn spawn(on_event: impl Fn(Event) + Send + 'static) -> (Sender<Command>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("radio".into())
        .spawn(move || run(&rx, &on_event))
        .expect("the system can start a thread");
    (tx, thread)
}

fn run(rx: &Receiver<Command>, emit: &dyn Fn(Event)) {
    let mut target: Option<(Option<String>, Option<u32>)> = None;
    let mut session: Option<Session> = None;
    let mut offline = String::new();

    loop {
        let mut queue = Vec::new();
        if session.is_none() {
            let wait = if target.is_some() { RETRY } else { Duration::MAX };
            match rx.recv_timeout(wait) {
                Ok(c) => push(&mut queue, c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        loop {
            match rx.try_recv() {
                Ok(c) => push(&mut queue, c),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }

        if let Some(i) = queue.iter().rposition(|c| matches!(c, Command::Connect { .. }))
            && let Command::Connect { port, baud } = queue.drain(..=i).next_back().unwrap()
        {
            target = Some((port, baud));
            // Closes the port first, so it can be opened again.
            session = None;
            offline.clear();
            emit(Event::Searching);
        }

        if session.is_none() {
            let Some((port, baud)) = &mut target else { continue };
            let found = match port {
                Some(path) => radio::connect(path, *baud),
                None => radio::find(*baud),
            };
            match found {
                Ok(Found { radio, path, baud: speed }) => {
                    *baud = Some(speed);
                    offline.clear();
                    emit(Event::Connected { path, baud: speed });
                    let mut new = Session::new(radio);
                    // At slower speeds sweeps would crowd out everything else, and the radio refuses.
                    let scope = speed == SCOPE_BAUD && new.radio.start_scope().is_ok();
                    emit(Event::ScopeAvailable(scope));
                    session = Some(new);
                }
                Err(e) => {
                    let reason = e.to_string();
                    if reason != offline {
                        emit(Event::Offline(reason.clone()));
                        offline = reason;
                    }
                    continue;
                }
            }
        }

        let s = session.as_mut().expect("connected above");
        if let Err(e) = s.step(queue, emit) {
            session = None;
            offline = match e {
                Error::Timeout => "The radio stopped answering. Is it switched on?".into(),
                e => e.to_string(),
            };
            emit(Event::Offline(offline.clone()));
        }
    }
}

/// Merges a dragged slider or a spinning wheel into one command.
fn push(queue: &mut Vec<Command>, next: Command) {
    match (queue.last_mut(), &next) {
        (Some(Command::Tune(sum)), Command::Tune(step)) => *sum += step,
        (Some(Command::Set(a, value)), Command::Set(b, new)) if a == b => *value = *new,
        (Some(Command::Width(value)), Command::Width(new)) => *value = *new,
        (Some(Command::Frequency(value)), Command::Frequency(new)) => *value = *new,
        _ => queue.push(next),
    }
}

struct Session {
    radio: Radio,
    state: Snapshot,
    /// The slow poll reads one setting per round, because the line can be as slow as 4800 baud.
    round: usize,
    next_param: usize,
    primed: bool,
    silence: u32,
    last_poll: Instant,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Nothing to do if the radio is already gone.
        let _ = self.radio.stop_scope();
    }
}

impl Session {
    fn new(radio: Radio) -> Session {
        Session {
            radio,
            state: Snapshot::default(),
            round: 0,
            next_param: 0,
            primed: false,
            silence: 0,
            last_poll: Instant::now(),
        }
    }

    /// Runs what the user asked for, then one round of polling.
    fn step(&mut self, queue: Vec<Command>, emit: &dyn Fn(Event)) -> Result<()> {
        let before = self.state.clone();
        for command in queue {
            match self.run(&command) {
                Err(Error::Port(e)) => return Err(Error::Port(e)),
                Err(e) => emit(Event::Notice(e.to_string())),
                Ok(Some(notice)) => emit(Event::Notice(notice)),
                Ok(None) => {}
            }
            emit(Event::State(self.state.clone()));
        }

        match self.poll() {
            Ok(()) => self.silence = 0,
            Err(Error::Port(e)) => return Err(Error::Port(e)),
            Err(e) => {
                self.silence += 1;
                if self.silence >= MAX_SILENCE {
                    return Err(e);
                }
            }
        }
        if self.primed && self.state != before {
            emit(Event::State(self.state.clone()));
        }
        // On a fast link there is no point polling harder than the eye can follow.
        if let Some(rest) = Duration::from_millis(50).checked_sub(self.last_poll.elapsed()) {
            self.radio.listen(rest)?;
        }
        let sweeps = self.radio.take_sweeps();
        if !sweeps.is_empty() {
            emit(Event::Sweeps(sweeps));
        }
        self.last_poll = Instant::now();
        Ok(())
    }

    fn poll(&mut self) -> Result<()> {
        self.state.frequency = self.radio.frequency()?;
        self.state.meters = self.radio.meters()?;
        if self.primed {
            self.poll_slow()
        } else {
            self.refresh_mode()?;
            self.refresh_params()?;
            self.primed = true;
            Ok(())
        }
    }

    fn poll_slow(&mut self) -> Result<()> {
        // Every third round is for mode and width, the settings most often changed on the radio.
        if self.round.is_multiple_of(3) {
            self.refresh_mode()?;
        } else {
            let p = Param::ALL[self.next_param];
            self.state.params[p as usize] = known(self.radio.param(p))?;
            self.next_param = (self.next_param + 1) % Param::COUNT;
        }
        self.round = self.round.wrapping_add(1);
        Ok(())
    }

    fn refresh_mode(&mut self) -> Result<()> {
        let mode = self.radio.mode()?;
        self.state.mode = Some(mode);
        self.state.width = match mode.mode.max_width() {
            Some(_) => known(self.radio.width())?,
            None => None,
        };
        Ok(())
    }

    fn run(&mut self, command: &Command) -> Result<Option<String>> {
        match command {
            Command::Connect { .. } => {}
            Command::Frequency(hz) => self.tune_to(*hz)?,
            Command::Tune(delta) => {
                let hz = self.state.frequency.saturating_add_signed(*delta);
                self.tune_to(hz.clamp(MIN_HZ, MAX_HZ))?;
            }
            Command::Mode(mode) => {
                let m = self.current_mode()?;
                self.change_mode(ModeSet { mode: *mode, data: m.data && mode.has_data(), ..m })?;
            }
            Command::Data(data) => {
                let m = self.current_mode()?;
                self.change_mode(ModeSet { data: *data, ..m })?;
            }
            Command::Filter(filter) => {
                let m = self.current_mode()?;
                self.change_mode(ModeSet { filter: *filter, ..m })?;
            }
            Command::Width(step) => {
                self.radio.set_width(*step)?;
                self.state.width = Some(*step);
            }
            Command::Set(p, value) => {
                self.radio.set_param(*p, *value)?;
                self.state.params[*p as usize] = Some(*value);
            }
            Command::Band(i) => {
                let Some(band) = BANDS.get(*i) else { return Ok(None) };
                let (hz, mode) = match band.memory {
                    Some(n) => self.radio.band_memory(n)?,
                    None => SIXTY_METERS,
                };
                self.tune_to(hz)?;
                self.change_mode(mode)?;
                self.refresh_params()?;
            }
            Command::Vfo(b) => {
                self.radio.select_vfo(*b)?;
                self.state.frequency = self.radio.frequency()?;
                self.refresh_mode()?;
                self.refresh_params()?;
            }
            Command::Span(hz) => self.radio.set_span(*hz)?,
            Command::ScopeFixed(fixed) => self.radio.set_scope_fixed(*fixed)?,
            Command::CopyVfo => self.radio.equalize_vfos()?,
            Command::Recall(preset) => return self.recall(preset),
        }
        Ok(None)
    }

    fn tune_to(&mut self, hz: u64) -> Result<()> {
        self.radio.set_frequency(hz)?;
        self.state.frequency = hz;
        Ok(())
    }

    fn current_mode(&mut self) -> Result<ModeSet> {
        match self.state.mode {
            Some(m) => Ok(m),
            None => self.radio.mode(),
        }
    }

    fn change_mode(&mut self, mode: ModeSet) -> Result<()> {
        self.radio.set_mode(mode)?;
        self.refresh_mode()
    }

    fn refresh_params(&mut self) -> Result<()> {
        for p in Param::ALL {
            self.state.params[p as usize] = known(self.radio.param(p))?;
        }
        Ok(())
    }

    /// Frequency goes first and the rest after, because the radio swaps in its own
    /// per-band and per-mode settings when those change.
    fn recall(&mut self, preset: &Preset) -> Result<Option<String>> {
        // With split left on, transmitting would go out on an unrelated frequency.
        self.radio.set_param(Param::Split, 0)?;
        self.tune_to(preset.frequency)?;
        self.radio.set_mode(preset.mode)?;

        let mut refused = Vec::new();
        if let Some(step) = preset.width
            && known(self.radio.set_width(step))?.is_none()
        {
            refused.push("filter width");
        }
        for p in Preset::SETTINGS {
            if let Some(&value) = preset.settings.get(&p)
                && known(self.radio.set_param(p, value))?.is_none()
            {
                refused.push(p.label());
            }
        }
        self.refresh_mode()?;
        self.refresh_params()?;
        Ok((!refused.is_empty())
            .then(|| format!("The radio kept its own {} for {}", refused.join(", "), preset.name)))
    }
}

/// Some settings do not exist in some modes; a refusal then means "not available".
fn known<T>(r: Result<T>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Error::Rejected) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_only_neighbouring_repeats() {
        let mut q = Vec::new();
        for c in [
            Command::Tune(10),
            Command::Tune(-30),
            Command::Set(Param::Volume, 1),
            Command::Set(Param::Volume, 9),
            Command::Set(Param::Squelch, 2),
            Command::Tune(5),
        ] {
            push(&mut q, c);
        }
        assert_eq!(
            q,
            [
                Command::Tune(-20),
                Command::Set(Param::Volume, 9),
                Command::Set(Param::Squelch, 2),
                Command::Tune(5),
            ]
        );
    }
}
