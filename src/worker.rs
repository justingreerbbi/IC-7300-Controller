//! Owns the radio on its own thread, so a slow serial line never stalls the window.

use crate::bands::{BANDS, SIXTY_METERS};
use crate::morse;
use crate::radio::{self, Error, Found, MAX_HZ, MIN_HZ, Meters, Mode, ModeSet, Param, Radio, Result};
use crate::scope::Sweep;
use crate::store::Preset;
use std::collections::VecDeque;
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
    /// Transmits text as Morse. It must already be cleaned.
    SendMorse {
        id: u32,
        text: String,
    },
    StopMorse,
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
    /// How a message handed over with `SendMorse` is getting on.
    Morse(u32, SendState),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SendState {
    Sending,
    Sent,
    Stopped,
    Failed(String),
}

/// A Morse message on its way out.
struct Sending {
    id: u32,
    pieces: VecDeque<String>,
    wpm: f32,
    /// When the radio should be done with what it already has.
    ready_at: Instant,
    /// Whether the radio has been seen transmitting.
    on_air: bool,
    started: Instant,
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
    sending: Option<Sending>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Nothing to do if the radio is already gone.
        if self.sending.is_some() {
            let _ = self.radio.stop_cw();
        }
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
            sending: None,
        }
    }

    /// Runs what the user asked for, then one round of polling.
    fn step(&mut self, queue: Vec<Command>, emit: &dyn Fn(Event)) -> Result<()> {
        let before = self.state.clone();
        for command in queue {
            match command {
                Command::SendMorse { id, text } => {
                    self.start_morse(id, &text, emit)?;
                    continue;
                }
                Command::StopMorse => {
                    self.stop_morse(emit)?;
                    continue;
                }
                // A message must not carry on somewhere the operator did not mean it to go.
                Command::Frequency(_)
                | Command::Tune(_)
                | Command::Mode(_)
                | Command::Data(_)
                | Command::Band(_)
                | Command::Vfo(_)
                | Command::CopyVfo
                | Command::Recall(_)
                | Command::Set(Param::Split | Param::BreakIn, _) => self.stop_morse(emit)?,
                _ => {}
            }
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
        self.continue_morse(emit)?;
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
            Command::Connect { .. } | Command::SendMorse { .. } | Command::StopMorse => {}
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

    fn start_morse(&mut self, id: u32, text: &str, emit: &dyn Fn(Event)) -> Result<()> {
        let mut check = || -> Result<Option<&str>> {
            // Ask the radio itself, because the last poll may be a second or two old.
            if self.sending.is_some() {
                return Ok(Some("Another message is still being sent"));
            }
            if !self.radio.mode()?.mode.is_cw() {
                return Ok(Some("The radio is not in CW"));
            }
            if self.radio.param(Param::BreakIn)? == 0 {
                return Ok(Some("Break-in is off"));
            }
            Ok(None)
        };
        match check() {
            Ok(None) => {}
            Ok(Some(reason)) => {
                emit(Event::Morse(id, SendState::Failed(reason.into())));
                return Ok(());
            }
            Err(Error::Port(e)) => return Err(Error::Port(e)),
            Err(e) => {
                emit(Event::Morse(id, SendState::Failed(e.to_string())));
                return Ok(());
            }
        }
        let level = known(self.radio.param(Param::KeySpeed))?.unwrap_or(0);
        self.sending = Some(Sending {
            id,
            pieces: morse::chunks(text),
            wpm: radio::key_speed_wpm(level),
            ready_at: Instant::now(),
            on_air: false,
            started: Instant::now(),
        });
        emit(Event::Morse(id, SendState::Sending));
        self.continue_morse(emit)
    }

    /// Hands over the next piece when the radio is about done with the last one.
    fn continue_morse(&mut self, emit: &dyn Fn(Event)) -> Result<()> {
        let Some(sending) = &mut self.sending else { return Ok(()) };
        sending.on_air |= self.state.meters.transmitting;
        let now = Instant::now();
        if now < sending.ready_at {
            return Ok(());
        }
        let Some(piece) = sending.pieces.front() else {
            // Break-in holds the transmitter for a moment after the last letter.
            if self.state.meters.transmitting && now < sending.ready_at + Duration::from_secs(3) {
                return Ok(());
            }
            // A single short letter can slip between two polls.
            let brief = now - sending.started < Duration::from_secs(1);
            let (id, on_air) = (sending.id, sending.on_air || brief);
            self.sending = None;
            let state =
                if on_air { SendState::Sent } else { SendState::Failed("The radio did not transmit".into()) };
            emit(Event::Morse(id, state));
            return Ok(());
        };
        match self.radio.send_cw(piece) {
            Ok(()) => {
                sending.ready_at = now + Duration::from_secs_f32(morse::seconds(piece, sending.wpm));
                sending.pieces.pop_front();
                Ok(())
            }
            // Still busy with the last piece. Give up if that goes on for too long.
            Err(Error::Rejected) if sending.on_air && now < sending.ready_at + Duration::from_secs(10) => {
                Ok(())
            }
            Err(Error::Port(e)) => Err(Error::Port(e)),
            Err(e) => {
                let id = sending.id;
                self.sending = None;
                let _ = self.radio.stop_cw();
                emit(Event::Morse(id, SendState::Failed(e.to_string())));
                Ok(())
            }
        }
    }

    fn stop_morse(&mut self, emit: &dyn Fn(Event)) -> Result<()> {
        let Some(sending) = &self.sending else { return Ok(()) };
        let id = sending.id;
        self.radio.stop_cw()?;
        self.sending = None;
        emit(Event::Morse(id, SendState::Stopped));
        Ok(())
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

    /// Runs commands against the simulated radio and returns what became of the messages.
    fn converse(commands: Vec<(u64, Command)>, until_ms: u64) -> Vec<(u32, SendState)> {
        let mut session = Session::new(crate::simulator::connect().radio);
        let log = std::cell::RefCell::new(Vec::new());
        let emit = |e| {
            if let Event::Morse(id, state) = e {
                log.borrow_mut().push((id, state));
            }
        };
        let start = Instant::now();
        let mut commands = commands.into_iter().peekable();
        while start.elapsed() < Duration::from_millis(until_ms) {
            let due = |(at, _): &(u64, Command)| start.elapsed() >= Duration::from_millis(*at);
            let mut queue = Vec::new();
            while let Some((_, c)) = commands.next_if(due) {
                queue.push(c);
            }
            session.step(queue, &emit).unwrap();
        }
        drop(session);
        log.into_inner()
    }

    fn morse(id: u32, text: &str) -> Command {
        Command::SendMorse { id, text: text.into() }
    }

    fn ready() -> Vec<(u64, Command)> {
        vec![
            (0, Command::Mode(Mode::Cw)),
            (0, Command::Set(Param::BreakIn, 1)),
            (0, Command::Set(Param::KeySpeed, 255)),
        ]
    }

    #[test]
    fn sends_a_long_message_in_pieces() {
        let mut commands = ready();
        // 36 characters, so two pieces.
        commands.push((0, morse(1, "EEEE EEEE EEEE EEEE EEEE EEEE EEEE E")));
        assert_eq!(converse(commands, 5_000), [(1, SendState::Sending), (1, SendState::Sent)]);
    }

    #[test]
    fn refuses_to_send_without_cw_and_break_in() {
        let failed = |id, why: &str| (id, SendState::Failed(why.into()));
        let commands = vec![(0, morse(1, "K")), (0, Command::Mode(Mode::Cw)), (0, morse(2, "K"))];
        assert_eq!(
            converse(commands, 200),
            [failed(1, "The radio is not in CW"), failed(2, "Break-in is off")]
        );
    }

    #[test]
    fn stopping_or_tuning_cuts_a_message_short() {
        for interruption in [Command::StopMorse, Command::Tune(100)] {
            let mut commands = ready();
            commands.push((0, morse(1, "CQ CQ CQ CQ CQ DE W1AW W1AW W1AW K")));
            commands.push((400, interruption));
            assert_eq!(converse(commands, 800), [(1, SendState::Sending), (1, SendState::Stopped)]);
        }
    }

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
