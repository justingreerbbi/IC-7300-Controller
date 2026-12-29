#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ic7300_controller::audio::{self, AudioEvent, Listener};
use ic7300_controller::bands::{BANDS, band_at};
use ic7300_controller::morse::{self, Heard, Reception};
use ic7300_controller::radio::{self, MAX_HZ, MIN_HZ, Meters, Mode, Param, PortEntry};
use ic7300_controller::scope::{History, SPANS, Sweep};
use ic7300_controller::store::{self, Config, Preset, Store};
use ic7300_controller::worker::{self, Command, Event, SendState, Snapshot};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

slint::include_modules!();

const NOTICE_TIME: Duration = Duration::from_secs(8);
/// Older Morse lines are dropped to keep the window quick.
const MAX_LINES: usize = 300;

/// Everything the window's callbacks share. Lives on the UI thread.
struct Desk {
    window: slint::Weak<MainWindow>,
    radio: Sender<Command>,
    store: Store,
    config: Config,
    presets: Vec<Preset>,
    deleted: Option<Preset>,
    ports: Vec<PortEntry>,
    state: Snapshot,
    params: Rc<VecModel<i32>>,
    notice_timer: Timer,
    history: History,
    morse: MorseDesk,
}

/// The Morse window and what it shows. The lines outlive the window being closed.
#[derive(Default)]
struct MorseDesk {
    window: Option<MorseWindow>,
    listener: Option<Listener>,
    lines: Rc<VecModel<MorseLine>>,
    inputs: Vec<String>,
    /// The message on its way out.
    sending: Option<i32>,
    last_id: i32,
}

type Shared = Rc<RefCell<Desk>>;

thread_local! {
    /// Lets the radio thread reach the desk through the UI event loop.
    static DESK: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn main() -> Result<(), slint::PlatformError> {
    let window = MainWindow::new()?;
    let store = Store::open();
    let config = store.config();
    let (presets, problem) = store.presets();

    let (radio, radio_thread) = worker::spawn(|event| {
        let _ = slint::invoke_from_event_loop(move || {
            DESK.with_borrow(|desk| {
                if let Some(desk) = desk {
                    desk.borrow_mut().on_event(event);
                }
            });
        });
    });

    let params = Rc::new(VecModel::from(vec![-1; Param::COUNT]));
    let app = window.global::<App>();
    app.set_params(ModelRc::from(params.clone()));
    app.set_bands(labels(BANDS.iter().map(|b| b.label)));
    app.set_spans(ModelRc::new(SPANS.iter().map(|&hz| span_label(hz)).collect::<VecModel<_>>()));
    app.set_modes(labels(Mode::ALL.iter().map(|m| m.label())));

    let mut desk = Desk {
        window: window.as_weak(),
        radio,
        store,
        config,
        presets,
        deleted: None,
        ports: Vec::new(),
        state: Snapshot::default(),
        params,
        notice_timer: Timer::default(),
        history: History::default(),
        morse: MorseDesk::default(),
    };
    desk.list_ports();
    desk.show_presets(None);
    if let Some(problem) = problem {
        desk.notify(problem, false);
    }
    desk.connect();

    let desk = Rc::new(RefCell::new(desk));
    connect_callbacks(&app, &desk);
    DESK.set(Some(desk.clone()));

    app.set_utc(utc_now().into());
    let clock = Timer::default();
    let weak = window.as_weak();
    clock.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(window) = weak.upgrade() {
            window.global::<App>().set_utc(utc_now().into());
        }
    });

    // The Morse window must not keep the app running on its own.
    window.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    let result = window.run();
    let morse_window = desk.borrow_mut().morse.window.take();
    drop(morse_window);
    desk.borrow_mut().morse.listener = None;
    DESK.take();
    // Dropping the real sender ends the radio thread, which first tidies up on the radio.
    desk.borrow_mut().radio = std::sync::mpsc::channel().0;
    let _ = radio_thread.join();
    result
}

fn labels<'a>(items: impl Iterator<Item = &'a str>) -> ModelRc<SharedString> {
    ModelRc::new(items.map(SharedString::from).collect::<VecModel<_>>())
}

fn connect_callbacks(app: &App, desk: &Shared) {
    /// Clones the desk into a callback that borrows it for the length of the call.
    macro_rules! on {
        ($setter:ident, |$d:ident $(, $arg:ident)*| $body:expr) => {{
            let desk = desk.clone();
            app.$setter(move |$($arg),*| {
                #[allow(unused_mut)]
                let mut $d = desk.borrow_mut();
                $body
            });
        }};
    }

    on!(on_tune, |d, hz| d.send(Command::Tune(hz.into())));
    on!(on_go_to, |d, text| d.go_to(&text));
    on!(on_set_mode, |d, i| if let Some(m) = Mode::ALL.get(i as usize) {
        d.send(Command::Mode(*m));
    });
    on!(on_set_data, |d, on| d.send(Command::Data(on)));
    on!(on_set_filter, |d, f| d.send(Command::Filter(f as u8)));
    on!(on_set_width, |d, step| d.send(Command::Width(step as u8)));
    on!(on_set_param, |d, i, value| if let Some(p) = Param::from_index(i as usize) {
        d.send(Command::Set(p, value as u16));
    });
    on!(on_set_band, |d, i| d.send(Command::Band(i as usize)));
    on!(on_select_vfo, |d, b| d.send(Command::Vfo(b)));
    on!(on_set_span, |d, i| if let Some(&hz) = SPANS.get(i as usize) {
        d.send(Command::Span(hz));
    });
    on!(on_set_scope_fixed, |d, fixed| d.send(Command::ScopeFixed(fixed)));
    on!(on_tune_at, |d, at| if let Some(hz) = d.frequency_at(at) {
        d.send(Command::Frequency(hz.clamp(MIN_HZ, MAX_HZ)));
    });
    on!(on_tune_steps, |d, n| d.send(Command::Tune(i64::from(n) * d.tuning_step() as i64)));
    // The window asks for this while drawing, so it must not insist on the borrow.
    let shared = desk.clone();
    app.on_scope_frequency(move |at| {
        shared.try_borrow().ok().and_then(|d| d.frequency_at(at)).map(format_mhz).unwrap_or_default().into()
    });
    on!(on_copy_vfo, |d| d.send(Command::CopyVfo));
    app.on_width_text(|mode, step| width_text(mode, step).into());

    on!(on_recall, |d, i| d.recall(i as usize));
    on!(on_save_preset, |d, name| d.save_preset(&name));
    on!(on_update_preset, |d, i| d.update_preset(i as usize));
    on!(on_rename_preset, |d, i, name| d.rename_preset(i as usize, &name));
    on!(on_delete_preset, |d, i| d.delete_preset(i as usize));
    on!(on_undo_delete, |d| d.undo_delete());

    let shared = desk.clone();
    app.on_open_morse(move || open_morse(&shared));

    on!(on_refresh_ports, |d| d.list_ports());
    on!(on_find_radio, |d| {
        d.config.port = None;
        d.list_ports();
        d.connect();
    });
    on!(on_choose_port, |d, i| {
        d.config.port = (i as usize).checked_sub(1).and_then(|i| d.ports.get(i)).map(|p| p.path.clone());
        d.connect();
    });
}

fn open_morse(desk: &Shared) {
    if desk.borrow().morse.window.is_none() {
        let window = match MorseWindow::new() {
            Ok(window) => window,
            Err(e) => {
                return desk.borrow_mut().notify(format!("Could not open the Morse window: {e}"), false);
            }
        };
        connect_morse_callbacks(&window, desk);
        desk.borrow_mut().morse.window = Some(window);
    }
    let mut d = desk.borrow_mut();
    if d.morse.listener.is_none() {
        d.list_inputs();
        d.listen();
    }
    d.show_morse();
    let window = d.morse.window.as_ref().map(|w| w.clone_strong());
    drop(d);
    if let Some(window) = window {
        let _ = window.show();
        window.invoke_focus_text();
    }
}

fn connect_morse_callbacks(window: &MorseWindow, desk: &Shared) {
    let morse = window.global::<Morse>();
    morse.set_lines(ModelRc::from(desk.borrow().morse.lines.clone()));
    macro_rules! on {
        ($setter:ident, |$d:ident $(, $arg:ident)*| $body:expr) => {{
            let desk = desk.clone();
            morse.$setter(move |$($arg),*| {
                #[allow(unused_mut)]
                let mut $d = desk.borrow_mut();
                $body
            });
        }};
    }
    on!(on_send, |d, text| d.send_morse(&text));
    on!(on_stop, |d| d.send(Command::StopMorse));
    on!(on_clear, |d| d.morse.lines.clear());
    on!(on_fix_hurdle, |d| match d.morse_hurdle() {
        Some(Hurdle::NotCw) => d.send(Command::Mode(Mode::Cw)),
        Some(Hurdle::NoBreakIn) => d.send(Command::Set(Param::BreakIn, 1)),
        _ => {}
    });
    on!(on_set_speed, |d, v| d.send(Command::Set(Param::KeySpeed, v as u16)));
    on!(on_set_power, |d, v| d.send(Command::Set(Param::Power, v as u16)));
    on!(on_set_break_in, |d, on| d.send(Command::Set(Param::BreakIn, on.into())));
    on!(on_choose_input, |d, i| {
        d.config.audio = (i as usize).checked_sub(1).and_then(|i| d.morse.inputs.get(i)).cloned();
        d.save_config();
        d.listen();
    });

    let desk = desk.clone();
    window.window().on_close_requested(move || {
        let mut d = desk.borrow_mut();
        d.send(Command::StopMorse);
        d.morse.listener = None;
        d.end_live_line();
        slint::CloseRequestResponse::HideWindow
    });
}

/// What keeps the radio from sending Morse.
enum Hurdle {
    Offline,
    NotCw,
    NoBreakIn,
}

impl Desk {
    fn with_morse(&self, f: impl FnOnce(Morse)) {
        if let Some(window) = &self.morse.window {
            f(window.global::<Morse>());
        }
    }

    fn list_inputs(&mut self) {
        self.morse.inputs = audio::inputs();
        // Keep a chosen input in the list while it is unplugged.
        if let Some(name) = &self.config.audio
            && !self.morse.inputs.contains(name)
        {
            self.morse.inputs.push(name.clone());
        }
        let names = std::iter::once("Radio (USB)").chain(self.morse.inputs.iter().map(String::as_str));
        let selected = self.morse.inputs.iter().position(|n| Some(n) == self.config.audio.as_ref());
        self.with_morse(|m| {
            m.set_inputs(labels(names));
            m.set_input_index(selected.map_or(0, |i| i as i32 + 1));
        });
    }

    fn listen(&mut self) {
        self.end_live_line();
        self.with_morse(|m| {
            m.set_audio_problem("".into());
            m.set_reception("".into());
        });
        self.morse.listener = Some(audio::listen(self.config.audio.clone(), |event| {
            let _ = slint::invoke_from_event_loop(move || {
                DESK.with_borrow(|desk| {
                    if let Some(desk) = desk {
                        desk.borrow_mut().on_audio(event);
                    }
                });
            });
        }));
        self.guide_listener();
    }

    /// Tells the listener where to listen, and when what it hears is not a received signal.
    fn guide_listener(&self) {
        let Some(listener) = &self.morse.listener else { return };
        if let Some(level) = self.state.params[Param::CwPitch as usize] {
            listener.controls.pitch.store(radio::cw_pitch_hz(level), Relaxed);
        }
        let cw = self.state.mode.is_some_and(|m| m.mode.is_cw());
        let muted = !cw || self.state.meters.transmitting || self.morse.sending.is_some();
        listener.controls.muted.store(muted, Relaxed);
        if !cw {
            self.with_morse(|m| m.set_reception("Listens when the radio is in CW".into()));
        }
    }

    fn on_audio(&mut self, event: AudioEvent) {
        // An event can still be on its way when the window closes.
        if self.morse.listener.is_none() {
            return;
        }
        match event {
            AudioEvent::Listening(_) => self.with_morse(|m| m.set_audio_problem("".into())),
            AudioEvent::Problem(text) => {
                self.end_live_line();
                self.with_morse(|m| m.set_audio_problem(text.into()));
            }
            AudioEvent::Reception(r) => self.with_morse(|m| m.set_reception(describe_reception(&r).into())),
            AudioEvent::Heard(Heard::Partial(text)) => self.hear(&text, true),
            AudioEvent::Heard(Heard::Done(text)) => self.hear(&text, false),
        }
    }

    fn live_line(&self) -> Option<(usize, MorseLine)> {
        let lines = &self.morse.lines;
        (0..lines.row_count()).rev().find_map(|i| lines.row_data(i).filter(|l| l.live).map(|l| (i, l)))
    }

    fn end_live_line(&self) {
        if let Some((i, line)) = self.live_line() {
            self.morse.lines.set_row_data(i, MorseLine { live: false, status: "".into(), ..line });
        }
    }

    fn hear(&mut self, text: &str, live: bool) {
        let status = if live { "Receiving…" } else { "" };
        match self.live_line() {
            Some((i, line)) => {
                let line = MorseLine { text: text.into(), live, status: status.into(), ..line };
                self.morse.lines.set_row_data(i, line);
            }
            None => {
                self.add_line(MorseLine {
                    text: text.into(),
                    live,
                    status: status.into(),
                    ..Default::default()
                });
            }
        }
    }

    fn add_line(&mut self, line: MorseLine) -> i32 {
        self.morse.last_id += 1;
        let id = self.morse.last_id;
        self.morse.lines.push(MorseLine { id, time: utc_now()[..5].into(), ..line });
        if self.morse.lines.row_count() > MAX_LINES {
            self.morse.lines.remove(0);
        }
        id
    }

    fn morse_notice(&self, text: &str) {
        self.with_morse(|m| m.set_notice(text.into()));
    }

    /// Returns whether the message was taken, so that the text box can be emptied.
    fn send_morse(&mut self, text: &str) -> bool {
        let text = match morse::clean(text) {
            Ok(text) if text.is_empty() => return false,
            Ok(text) => text,
            Err(unsupported) => {
                self.morse_notice(&format!("The radio cannot send these in Morse: {unsupported}"));
                return false;
            }
        };
        if self.morse.sending.is_some() || self.morse_hurdle().is_some() {
            return false;
        }
        self.morse_notice("");
        let line = MorseLine {
            text: text.as_str().into(),
            sent: true,
            status: "Sending…".into(),
            ..Default::default()
        };
        let id = self.add_line(line);
        self.morse.sending = Some(id);
        self.send(Command::SendMorse { id: id as u32, text });
        self.show_morse();
        true
    }

    fn on_send_state(&mut self, id: i32, state: SendState) {
        let (status, failed) = match &state {
            SendState::Sending => ("Sending…".to_string(), false),
            SendState::Sent => (String::new(), false),
            SendState::Stopped => ("Stopped before the end".to_string(), true),
            SendState::Failed(reason) => (format!("Not sent. {reason}."), true),
        };
        let lines = &self.morse.lines;
        let found =
            (0..lines.row_count()).rev().find_map(|i| Some((i, lines.row_data(i).filter(|l| l.id == id)?)));
        if let Some((i, line)) = found {
            lines.set_row_data(i, MorseLine { status: status.into(), failed, ..line });
        }
        if state != SendState::Sending && self.morse.sending == Some(id) {
            self.morse.sending = None;
        }
        self.show_morse();
    }

    fn morse_hurdle(&self) -> Option<Hurdle> {
        match self.state.mode {
            None => Some(Hurdle::Offline),
            Some(m) if !m.mode.is_cw() => Some(Hurdle::NotCw),
            _ if self.state.params[Param::BreakIn as usize].unwrap_or(0) == 0 => Some(Hurdle::NoBreakIn),
            _ => None,
        }
    }

    fn show_morse(&self) {
        self.guide_listener();
        let hurdle = self.morse_hurdle();
        let level = |p: Param| self.state.params[p as usize].map_or(-1, i32::from);
        let (text, fix) = match hurdle {
            Some(Hurdle::Offline) => ("The radio is not connected.".to_string(), ""),
            Some(Hurdle::NotCw) => {
                let mode = self.state.mode.map_or("", |m| m.mode.label());
                (format!("The radio is in {mode}. Morse needs CW."), "Switch to CW")
            }
            Some(Hurdle::NoBreakIn) => (
                "Break-in is off, so the radio will not transmit your messages.".to_string(),
                "Turn on break-in",
            ),
            None => (String::new(), ""),
        };
        self.with_morse(|m| {
            m.set_tuned_to(match hurdle {
                Some(Hurdle::Offline) => "No radio".into(),
                _ => describe(self.state.frequency, &self.state).into(),
            });
            m.set_transmitting(self.state.meters.transmitting);
            m.set_sending(self.morse.sending.is_some());
            m.set_can_send(hurdle.is_none());
            m.set_hurdle(text.into());
            m.set_hurdle_fix(fix.into());
            m.set_speed(level(Param::KeySpeed));
            m.set_power(level(Param::Power));
            m.set_break_in(level(Param::BreakIn));
        });
    }

    fn with_app(&self, f: impl FnOnce(App)) {
        if let Some(window) = self.window.upgrade() {
            f(window.global::<App>());
        }
    }

    fn send(&self, command: Command) {
        let _ = self.radio.send(command);
    }

    fn connect(&mut self) {
        self.send(Command::Connect { port: self.config.port.clone(), baud: self.config.baud });
        self.save_config();
    }

    fn save_config(&mut self) {
        if let Err(e) = self.store.save_config(&self.config) {
            self.notify(format!("Could not save settings: {e}"), false);
        }
    }

    fn list_ports(&mut self) {
        self.ports = radio::list_ports();
        // Keep a chosen port in the list while it is unplugged.
        if let Some(path) = &self.config.port
            && !self.ports.iter().any(|p| &p.path == path)
        {
            self.ports.push(PortEntry::missing(path));
        }
        let names = std::iter::once("Find automatically").chain(self.ports.iter().map(|p| p.label.as_str()));
        let selected = self.ports.iter().position(|p| Some(&p.path) == self.config.port.as_ref());
        self.with_app(|app| {
            app.set_ports(labels(names));
            app.set_port_index(selected.map_or(0, |i| i as i32 + 1));
        });
    }

    fn notify(&mut self, text: String, can_undo: bool) {
        self.with_app(|app| {
            app.set_notice(text.into());
            app.set_can_undo(can_undo);
        });
        let window = self.window.clone();
        self.notice_timer.start(slint::TimerMode::SingleShot, NOTICE_TIME, move || {
            if let Some(window) = window.upgrade() {
                window.global::<App>().set_notice("".into());
            }
        });
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Searching => self.show_link(Link::Searching, "Looking for your IC-7300…".into(), ""),
            Event::Connected { path, baud } => {
                let hint = if baud < 115_200 {
                    "To make the app respond faster, open MENU > SET > Connectors > CI-V on the radio \
                     and set CI-V USB Baud Rate to 115200. The app will adjust by itself."
                } else {
                    ""
                };
                self.show_link(Link::Connected, format!("IC-7300 on {path} at {baud} baud"), hint);
                self.config.baud = Some(baud);
                self.save_config();
            }
            Event::Offline(reason) => self.show_link(Link::Offline, reason, ""),
            Event::ScopeAvailable(available) => {
                self.history.clear();
                self.with_app(|app| app.set_scope_available(available));
            }
            Event::Sweeps(sweeps) => self.show_sweeps(sweeps),
            Event::Notice(text) => self.notify(text, false),
            Event::Morse(id, state) => self.on_send_state(id as i32, state),
            Event::State(state) => self.show_state(state),
        }
    }

    fn show_link(&mut self, link: Link, text: String, hint: &str) {
        if link != Link::Connected {
            if let Some(id) = self.morse.sending {
                self.on_send_state(id, SendState::Failed("The connection to the radio was lost".into()));
            }
            self.state = Snapshot::default();
            self.show_morse();
        }
        self.with_app(|app| {
            app.set_link(link);
            app.set_link_text(text.into());
            app.set_speed_hint(hint.into());
            // Controls wake up with the first complete reading.
            app.set_ready(false);
        });
    }

    fn show_state(&mut self, state: Snapshot) {
        for (i, value) in state.params.iter().enumerate() {
            let value = value.map_or(-1, i32::from);
            if self.params.row_data(i) != Some(value) {
                self.params.set_row_data(i, value);
            }
        }
        self.with_app(|app| {
            app.set_frequency(state.frequency as i32);
            app.set_band(band_at(state.frequency).map_or(-1, |i| i as i32));
            if let Some(m) = state.mode {
                app.set_mode(Mode::ALL.iter().position(|x| *x == m.mode).map_or(-1, |i| i as i32));
                app.set_data(m.data);
                app.set_has_data(m.mode.has_data());
                app.set_filter(m.filter.into());
                app.set_width_max(m.mode.max_width().unwrap_or(40).into());
                app.set_suggested_name(describe(state.frequency, &state).into());
            }
            app.set_width_step(state.width.map_or(-1, i32::from));
            app.set_transmitting(state.meters.transmitting);
            let (level, text) = read_meter(&state.meters);
            app.set_meter(level);
            app.set_meter_text(text.into());
            app.set_ready(state.mode.is_some());
        });
        self.state = state;
        self.show_passband();
        self.show_morse();
    }

    fn show_sweeps(&mut self, sweeps: Vec<Sweep>) {
        let before = self.history.latest().map(|s| (s.low, s.high, s.fixed));
        for sweep in sweeps {
            self.history.push(sweep);
        }
        let Some(view) = self.history.latest().map(|s| (s.low, s.high, s.fixed)) else { return };
        self.with_app(|app| {
            app.set_trace(slint::Image::from_rgba8(self.history.trace()));
            app.set_waterfall(slint::Image::from_rgba8(self.history.waterfall()));
            if before != Some(view) {
                let (low, high, fixed) = view;
                app.set_scope_fixed(fixed);
                if let (false, Some(i)) = (fixed, SPANS.iter().position(|&s| u64::from(s) * 2 == high - low))
                {
                    app.set_span_index(i as i32);
                }
                let labels = (0..5).map(|i| format_tick(low + (high - low) * i / 4).into());
                app.set_scope_labels(ModelRc::new(labels.collect::<VecModel<SharedString>>()));
            }
        });
        self.show_passband();
    }

    fn show_passband(&self) {
        let (Some(view), Some(m)) = (self.history.latest(), self.state.mode) else { return };
        let span = (view.high - view.low) as f32;
        let dial = self.state.frequency as i64 - view.low as i64;
        let (low, high) = m.mode.passband(m.filter, self.state.width);
        self.with_app(|app| {
            app.set_dial(dial as f32 / span);
            app.set_passband_start((dial + low) as f32 / span);
            app.set_passband_width((high - low) as f32 / span);
        });
    }

    fn tuning_step(&self) -> u64 {
        self.state.mode.map_or(100, |m| m.mode.tuning_step())
    }

    /// The frequency at a place across the scope, rounded to what suits the mode.
    fn frequency_at(&self, at: f32) -> Option<u64> {
        let view = self.history.latest()?;
        let hz = view.low + ((view.high - view.low) as f64 * f64::from(at.clamp(0.0, 1.0))) as u64;
        let step = self.tuning_step();
        Some((hz + step / 2) / step * step)
    }

    fn go_to(&mut self, text: &str) -> bool {
        match parse_mhz(text) {
            Some(hz) => {
                self.send(Command::Frequency(hz));
                true
            }
            None => {
                self.notify("Enter a frequency from 0.030 to 74.800 MHz".into(), false);
                false
            }
        }
    }

    fn show_presets(&self, active: Option<usize>) {
        let rows: VecModel<PresetRow> = self
            .presets
            .iter()
            .map(|p| PresetRow {
                name: p.name.as_str().into(),
                detail: format!(
                    "{}  {}{}",
                    format_mhz(p.frequency),
                    p.mode.mode.label(),
                    if p.mode.data { "-D" } else { "" }
                )
                .into(),
            })
            .collect();
        self.with_app(|app| {
            app.set_presets(ModelRc::new(rows));
            app.set_active_preset(active.map_or(-1, |i| i as i32));
        });
    }

    fn presets_changed(&mut self, active: Option<&Preset>) {
        store::sort(&mut self.presets);
        let active = active.and_then(|a| self.presets.iter().position(|p| p == a));
        self.show_presets(active);
        if let Err(e) = self.store.save_presets(&self.presets) {
            self.notify(format!("Could not save presets: {e}"), false);
        }
    }

    fn current_as_preset(&self, name: String) -> Option<Preset> {
        Some(Preset {
            name,
            frequency: self.state.frequency,
            mode: self.state.mode?,
            width: self.state.width,
            settings: Preset::SETTINGS
                .into_iter()
                .filter_map(|p| Some((p, self.state.params[p as usize]?)))
                .collect(),
        })
    }

    fn recall(&mut self, i: usize) {
        let Some(preset) = self.presets.get(i).cloned() else { return };
        let mut ready = false;
        self.with_app(|app| {
            app.set_active_preset(i as i32);
            ready = app.get_ready();
        });
        if ready {
            self.send(Command::Recall(Box::new(preset)));
        } else {
            self.notify("Connect the radio to use a preset".into(), false);
        }
    }

    fn save_preset(&mut self, name: &str) {
        let name = match name.trim() {
            "" => describe(self.state.frequency, &self.state),
            name => name.to_string(),
        };
        if let Some(preset) = self.current_as_preset(name) {
            self.presets.push(preset.clone());
            self.presets_changed(Some(&preset));
        }
    }

    fn update_preset(&mut self, i: usize) {
        let Some(name) = self.presets.get(i).map(|p| p.name.clone()) else { return };
        if let Some(preset) = self.current_as_preset(name) {
            self.presets[i] = preset.clone();
            self.presets_changed(Some(&preset));
            self.notify(format!("Updated {} to the radio's current settings", preset.name), false);
        }
    }

    fn rename_preset(&mut self, i: usize, name: &str) {
        let name = name.trim();
        if let (Some(preset), false) = (self.presets.get_mut(i), name.is_empty()) {
            preset.name = name.to_string();
            let preset = preset.clone();
            self.presets_changed(Some(&preset));
        }
    }

    fn delete_preset(&mut self, i: usize) {
        if i < self.presets.len() {
            let preset = self.presets.remove(i);
            self.presets_changed(None);
            self.notify(format!("Deleted {}", preset.name), true);
            self.deleted = Some(preset);
        }
    }

    fn undo_delete(&mut self) {
        if let Some(preset) = self.deleted.take() {
            self.presets.push(preset.clone());
            self.presets_changed(Some(&preset));
            self.with_app(|app| app.set_notice("".into()));
        }
    }
}

fn describe_reception(r: &Reception) -> String {
    match r.wpm {
        Some(wpm) => format!("Hearing Morse at {wpm:.0} WPM, {:.0} Hz", r.pitch),
        None if r.tone => format!("Hearing a tone at {:.0} Hz", r.pitch),
        None => "Listening".into(),
    }
}

fn width_text(mode: i32, step: i32) -> String {
    let (Some(mode), Ok(step)) = (Mode::ALL.get(mode as usize), u8::try_from(step)) else {
        return String::new();
    };
    let hz = mode.width_hz(step);
    if hz < 1000 { format!("{hz} Hz") } else { format!("{:.1} kHz", f64::from(hz) / 1000.0) }
}

fn span_label(hz: u32) -> SharedString {
    format!("± {} kHz", f64::from(hz) / 1000.0).into()
}

fn format_tick(hz: u64) -> String {
    format!("{}.{:04}", hz / 1_000_000, hz % 1_000_000 / 100)
}

/// Hams keep their logs in UTC.
fn utc_now() -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("{:02}:{:02}:{:02} UTC", seconds / 3600 % 24, seconds / 60 % 60, seconds % 60)
}

fn describe(hz: u64, state: &Snapshot) -> String {
    let mode = state.mode.map_or("", |m| m.mode.label());
    format!("{} {mode}", format_mhz(hz))
}

fn format_mhz(hz: u64) -> String {
    format!("{}.{:03}.{:03}", hz / 1_000_000, hz / 1000 % 1000, hz % 1000)
}

/// Accepts "14.074", "14,074" and the display's own "14.074.000".
fn parse_mhz(text: &str) -> Option<u64> {
    let text = text.trim().replace(',', ".");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let fraction = fraction.replace('.', "");
    if fraction.len() > 6 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: u64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let hz = whole.checked_mul(1_000_000)? + format!("{fraction:0<6}").parse::<u64>().ok()?;
    (MIN_HZ..=MAX_HZ).contains(&hz).then_some(hz)
}

/// Bar length from 0 to 1, and the reading in words.
fn read_meter(m: &Meters) -> (f32, String) {
    const FULL: f32 = 241.0;
    if m.transmitting {
        // The radio's scale: 143 is 50 %, 213 is 100 %.
        let p = f32::from(m.power);
        let percent = if p <= 143.0 { p / 143.0 * 50.0 } else { 50.0 + (p - 143.0) / 70.0 * 50.0 };
        return ((p / FULL).min(1.0), {
            let alc = (f32::from(m.alc) / 1.2).min(100.0);
            format!("TX {percent:.0}%  SWR {}  ALC {alc:.0}%", swr(m.swr))
        });
    }
    let s = f32::from(m.signal);
    let text = if s <= 120.0 {
        format!("S{:.0}", s / 120.0 * 9.0)
    } else {
        format!("S9+{:.0} dB", (s - 120.0) / 121.0 * 60.0)
    };
    ((s / FULL).min(1.0), text)
}

fn swr(raw: u16) -> String {
    const POINTS: [(f32, f32); 4] = [(0.0, 1.0), (48.0, 1.5), (80.0, 2.0), (120.0, 3.0)];
    let raw = f32::from(raw);
    for pair in POINTS.windows(2) {
        let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
        if raw <= x1 {
            return format!("{:.1}", y0 + (raw - x0) / (x1 - x0) * (y1 - y0));
        }
    }
    "over 3".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_typed_frequencies() {
        for (text, hz) in [
            ("14.074", 14_074_000),
            ("7,1", 7_100_000),
            ("14.074.123", 14_074_123),
            (" 50 ", 50_000_000),
            (".5", 500_000),
        ] {
            assert_eq!(parse_mhz(text), Some(hz), "{text}");
        }
        for text in ["", "abc", "14.x", "-7", "75", "0.01", "14.0740001"] {
            assert_eq!(parse_mhz(text), None, "{text}");
        }
        assert_eq!(format_mhz(14_074_005), "14.074.005");
    }

    #[test]
    fn meter_scales() {
        let rx = |signal| read_meter(&Meters { signal, ..Meters::default() }).1;
        assert_eq!(rx(120), "S9");
        assert_eq!(rx(241), "S9+60 dB");
        assert_eq!(swr(80), "2.0");
    }
}
