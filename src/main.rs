#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ic7300_controller::bands::{BANDS, band_at};
use ic7300_controller::radio::{self, MAX_HZ, MIN_HZ, Meters, Mode, Param, PortEntry};
use ic7300_controller::scope::{History, SPANS, Sweep};
use ic7300_controller::store::{self, Config, Preset, Store};
use ic7300_controller::worker::{self, Command, Event, Snapshot};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

slint::include_modules!();

const NOTICE_TIME: Duration = Duration::from_secs(8);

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

    let result = window.run();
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

impl Desk {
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
            Event::State(state) => self.show_state(state),
        }
    }

    fn show_link(&self, link: Link, text: String, hint: &str) {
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
