//! Talks to an IC-7300 over its USB serial port.
//!
//! `send_cw` is the only thing here that can key the transmitter. There is no PTT or tuner-start
//! command, and the serial control lines are held low because the radio can be set to transmit on
//! DTR or RTS.

use crate::civ::{self, Decoder, Frame};
use crate::scope::{Assembler, Sweep};
use crate::simulator;
use serde::{Deserialize, Serialize};
use serialport::{SerialPort, SerialPortInfo, SerialPortType};
use std::fmt;
use std::time::{Duration, Instant};

/// Receive coverage of the IC-7300.
pub const MIN_HZ: u64 = 30_000;
pub const MAX_HZ: u64 = 74_800_000;

pub const BAUD_RATES: [u32; 6] = [115_200, 57_600, 38_400, 19_200, 9_600, 4_800];

#[derive(Debug)]
pub enum Error {
    /// The serial port failed, usually because the cable was pulled.
    Port(String),
    /// The radio did not answer.
    Timeout,
    /// The radio refused the command.
    Rejected,
    /// The radio answered with something unexpected.
    BadReply,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Port(e) => write!(f, "{e}"),
            Error::Timeout => write!(f, "The radio did not answer"),
            Error::Rejected => write!(f, "The radio refused that setting"),
            Error::BadReply => write!(f, "The radio sent an unexpected reply"),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Lsb,
    Usb,
    Cw,
    CwR,
    Rtty,
    RttyR,
    Am,
    Fm,
}

impl Mode {
    /// In the order the window shows them.
    pub const ALL: [Mode; 8] =
        [Mode::Lsb, Mode::Usb, Mode::Cw, Mode::CwR, Mode::Rtty, Mode::RttyR, Mode::Am, Mode::Fm];

    fn code(self) -> u8 {
        match self {
            Mode::Lsb => 0x00,
            Mode::Usb => 0x01,
            Mode::Am => 0x02,
            Mode::Cw => 0x03,
            Mode::Rtty => 0x04,
            Mode::Fm => 0x05,
            Mode::CwR => 0x07,
            Mode::RttyR => 0x08,
        }
    }

    fn from_code(code: u8) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.code() == code)
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Lsb => "LSB",
            Mode::Usb => "USB",
            Mode::Cw => "CW",
            Mode::CwR => "CW-R",
            Mode::Rtty => "RTTY",
            Mode::RttyR => "RTTY-R",
            Mode::Am => "AM",
            Mode::Fm => "FM",
        }
    }

    pub fn is_cw(self) -> bool {
        matches!(self, Mode::Cw | Mode::CwR)
    }

    pub fn has_data(self) -> bool {
        matches!(self, Mode::Lsb | Mode::Usb | Mode::Am | Mode::Fm)
    }

    /// Highest filter width step, or `None` where the width is fixed.
    pub fn max_width(self) -> Option<u8> {
        match self {
            Mode::Fm => None,
            Mode::Am => Some(49),
            Mode::Rtty | Mode::RttyR => Some(31),
            _ => Some(40),
        }
    }

    /// Lowest and highest frequency the filter lets through, in hertz from the dial frequency.
    pub fn passband(self, filter: u8, step: Option<u8>) -> (i64, i64) {
        let width = match (self, step) {
            (Mode::Fm, _) | (_, None) => [15_000, 10_000, 7_000][usize::from(filter.clamp(1, 3)) - 1],
            (_, Some(step)) => i64::from(self.width_hz(step)),
        };
        let center = match self {
            Mode::Usb => 1_500,
            Mode::Lsb => -1_500,
            // Halfway between the two tones, 170 Hz apart.
            Mode::Rtty => -85,
            Mode::RttyR => 85,
            _ => 0,
        };
        (center - width / 2, center + width / 2)
    }

    /// The spacing that suits tuning by eye in this mode.
    pub fn tuning_step(self) -> u64 {
        match self {
            Mode::Cw | Mode::CwR | Mode::Rtty | Mode::RttyR => 10,
            Mode::Lsb | Mode::Usb => 100,
            Mode::Am | Mode::Fm => 1_000,
        }
    }

    pub fn width_hz(self, step: u8) -> u32 {
        let step = u32::from(step);
        match self {
            Mode::Am => 200 * (step + 1),
            _ if step < 10 => 50 * (step + 1),
            _ => 100 * (step - 4),
        }
    }
}

/// Mode, data flag and IF filter always travel together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeSet {
    pub mode: Mode,
    pub data: bool,
    /// 1 to 3, for FIL1 to FIL3.
    pub filter: u8,
}

/// Every numeric setting the app reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(usize)]
pub enum Param {
    Volume,
    RfGain,
    Squelch,
    NrLevel,
    NbLevel,
    Power,
    Preamp,
    Attenuator,
    Agc,
    Nb,
    Nr,
    AutoNotch,
    Split,
    KeySpeed,
    CwPitch,
    BreakIn,
}

impl Param {
    pub const COUNT: usize = 16;
    pub const ALL: [Param; Param::COUNT] = [
        Param::Volume,
        Param::RfGain,
        Param::Squelch,
        Param::NrLevel,
        Param::NbLevel,
        Param::Power,
        Param::Preamp,
        Param::Attenuator,
        Param::Agc,
        Param::Nb,
        Param::Nr,
        Param::AutoNotch,
        Param::Split,
        Param::KeySpeed,
        Param::CwPitch,
        Param::BreakIn,
    ];

    pub fn from_index(i: usize) -> Option<Param> {
        Param::ALL.get(i).copied()
    }

    pub fn label(self) -> &'static str {
        match self {
            Param::Volume => "volume",
            Param::RfGain => "RF gain",
            Param::Squelch => "squelch",
            Param::NrLevel => "noise reduction level",
            Param::NbLevel => "noise blanker level",
            Param::Power => "power",
            Param::Preamp => "preamp",
            Param::Attenuator => "attenuator",
            Param::Agc => "AGC",
            Param::Nb => "noise blanker",
            Param::Nr => "noise reduction",
            Param::AutoNotch => "auto notch",
            Param::Split => "split",
            Param::KeySpeed => "key speed",
            Param::CwPitch => "CW pitch",
            Param::BreakIn => "break-in",
        }
    }

    fn command(self) -> &'static [u8] {
        match self {
            Param::Volume => &[0x14, 0x01],
            Param::RfGain => &[0x14, 0x02],
            Param::Squelch => &[0x14, 0x03],
            Param::NrLevel => &[0x14, 0x06],
            Param::Power => &[0x14, 0x0A],
            Param::NbLevel => &[0x14, 0x12],
            Param::Preamp => &[0x16, 0x02],
            Param::Agc => &[0x16, 0x12],
            Param::Nb => &[0x16, 0x22],
            Param::Nr => &[0x16, 0x40],
            Param::AutoNotch => &[0x16, 0x41],
            Param::Attenuator => &[0x11],
            Param::Split => &[0x0F],
            Param::KeySpeed => &[0x14, 0x0C],
            Param::CwPitch => &[0x14, 0x09],
            Param::BreakIn => &[0x16, 0x47],
        }
    }

    fn is_level(self) -> bool {
        self.command()[0] == 0x14
    }

    pub fn max(self) -> u16 {
        match self {
            p if p.is_level() => 255,
            Param::Preamp | Param::BreakIn => 2,
            Param::Agc => 3,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Meters {
    pub signal: u16,
    pub transmitting: bool,
    pub power: u16,
    pub swr: u16,
    pub alc: u16,
}

/// Lets tests stand in for the serial port.
pub trait Link: Send {
    fn send(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    /// Returns 0 when nothing arrived within a short wait.
    fn receive(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;
}

impl Link for Box<dyn SerialPort> {
    fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.write_all(bytes)
    }

    fn receive(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.read(buf) {
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Ok(0),
            // A pseudo-successful empty read means the device is gone on Unix.
            Ok(0) if cfg!(unix) => Err(std::io::ErrorKind::UnexpectedEof.into()),
            r => r,
        }
    }
}

pub struct Radio {
    link: Box<dyn Link>,
    decoder: Decoder,
    address: u8,
    timeout: Duration,
    assembler: Assembler,
    sweeps: Vec<Sweep>,
    /// The scope switches as they were before the app turned them on.
    scope_before: Option<[u8; 2]>,
}

impl Radio {
    pub fn open(path: &str, baud: u32) -> Result<Radio> {
        let mut port = serialport::new(path, baud)
            .timeout(Duration::from_millis(10))
            .dtr_on_open(false)
            .open()
            .map_err(|e| Error::Port(describe_open_error(path, &e)))?;
        // Best effort: some adapters lack these lines, and then they cannot key anything either.
        let _ = port.write_request_to_send(false);
        let _ = port.write_data_terminal_ready(false);
        let _ = port.clear(serialport::ClearBuffer::All);
        Ok(Radio::with_link(Box::new(port)))
    }

    pub fn with_link(link: Box<dyn Link>) -> Radio {
        Radio {
            link,
            decoder: Decoder::default(),
            address: civ::IC7300,
            timeout: Duration::from_millis(200),
            assembler: Assembler::default(),
            sweeps: Vec::new(),
            scope_before: None,
        }
    }

    /// Confirms an IC-7300 is listening at `address`. Address 0 reaches a radio whose address
    /// was changed in its menu, and the reply tells us the real one.
    pub fn identify(&mut self, address: u8) -> Result<()> {
        self.address = address;
        match self.request(&[0x19, 0x00], &[])? {
            (from, id) if id == [civ::IC7300] => {
                self.address = from;
                Ok(())
            }
            _ => Err(Error::BadReply),
        }
    }

    /// Sends a command and returns the sender and the data after the echoed command bytes.
    /// An acknowledgement gives empty data.
    fn request(&mut self, command: &[u8], data: &[u8]) -> Result<(u8, Vec<u8>)> {
        let mut body = command.to_vec();
        body.extend_from_slice(data);
        let sent = civ::encode(self.address, &body);
        self.link.send(&sent).map_err(port_error)?;

        let deadline = Instant::now() + self.timeout;
        let mut buf = [0u8; 1024];
        loop {
            while let Some(frame) = self.decoder.next_frame() {
                if self.keep_scope_data(&frame) {
                    continue;
                }
                if let Some(result) = self.match_reply(frame, command, !data.is_empty()) {
                    return result;
                }
            }
            if Instant::now() >= deadline {
                // Whatever is half received belongs to this failed exchange.
                self.decoder.clear();
                return Err(Error::Timeout);
            }
            let n = self.link.receive(&mut buf).map_err(port_error)?;
            self.decoder.push(&buf[..n]);
        }
    }

    fn keep_scope_data(&mut self, frame: &Frame) -> bool {
        match frame.body.as_slice() {
            [0x27, 0x00, data @ ..] if frame.from != civ::CONTROLLER => {
                self.sweeps.extend(self.assembler.push(data));
                true
            }
            _ => false,
        }
    }

    /// Collects scope data for a while, instead of sleeping between polls.
    pub fn listen(&mut self, time: Duration) -> Result<()> {
        let deadline = Instant::now() + time;
        let mut buf = [0u8; 1024];
        while Instant::now() < deadline {
            let n = self.link.receive(&mut buf).map_err(port_error)?;
            self.decoder.push(&buf[..n]);
            while let Some(frame) = self.decoder.next_frame() {
                self.keep_scope_data(&frame);
            }
        }
        Ok(())
    }

    pub fn take_sweeps(&mut self) -> Vec<Sweep> {
        std::mem::take(&mut self.sweeps)
    }

    /// Asks the radio to stream its scope. It refuses unless its USB port runs at 115200 baud
    /// and is unlinked from the REMOTE jack.
    pub fn start_scope(&mut self) -> Result<()> {
        let mut before = [0; 2];
        for (command, was) in [0x10, 0x11].into_iter().zip(&mut before) {
            *was = self.read(&[0x27, command])?.first().copied().ok_or(Error::BadReply)?;
        }
        self.scope_before = Some(before);
        self.write(&[0x27, 0x10], &[1])?;
        self.write(&[0x27, 0x11], &[1])
    }

    /// Puts the scope switches back as they were.
    pub fn stop_scope(&mut self) -> Result<()> {
        if let Some([scope, output]) = self.scope_before.take() {
            self.write(&[0x27, 0x11], &[output])?;
            self.write(&[0x27, 0x10], &[scope])?;
        }
        Ok(())
    }

    pub fn set_scope_fixed(&mut self, fixed: bool) -> Result<()> {
        self.write(&[0x27, 0x14], &[0, fixed.into()])
    }

    /// Sets the half-width shown in center mode.
    pub fn set_span(&mut self, hz: u32) -> Result<()> {
        self.write(&[0x27, 0x15], &[&[0][..], &civ::encode_freq(hz.into())].concat())
    }

    /// Ignores our own echo, transceive broadcasts and replies to earlier requests.
    fn match_reply(&self, frame: Frame, command: &[u8], writing: bool) -> Option<Result<(u8, Vec<u8>)>> {
        let from_radio = self.address == 0 || frame.from == self.address;
        if frame.to != civ::CONTROLLER || frame.from == civ::CONTROLLER || !from_radio {
            return None;
        }
        match frame.body.as_slice() {
            [civ::NG] => Some(Err(Error::Rejected)),
            [civ::OK] if writing => Some(Ok((frame.from, Vec::new()))),
            body if !writing => {
                let data = body.strip_prefix(command)?;
                Some(Ok((frame.from, data.to_vec())))
            }
            _ => None,
        }
    }

    pub fn read(&mut self, command: &[u8]) -> Result<Vec<u8>> {
        // One retry covers a collision with a knob being turned on the radio.
        match self.request(command, &[]) {
            Err(Error::Timeout) => self.request(command, &[]),
            r => r,
        }
        .map(|(_, data)| data)
    }

    fn write(&mut self, command: &[u8], data: &[u8]) -> Result<()> {
        match self.request(command, data) {
            Err(Error::Timeout) => self.request(command, data),
            r => r,
        }
        .map(|_| ())
    }

    pub fn frequency(&mut self) -> Result<u64> {
        civ::decode_freq(&self.read(&[0x03])?).ok_or(Error::BadReply)
    }

    pub fn set_frequency(&mut self, hz: u64) -> Result<()> {
        if !(MIN_HZ..=MAX_HZ).contains(&hz) {
            return Err(Error::Rejected);
        }
        self.write(&[0x05], &civ::encode_freq(hz))
    }

    pub fn mode(&mut self) -> Result<ModeSet> {
        match self.read(&[0x26, 0x00])?.as_slice() {
            [mode, data, filter @ 1..=3] => Ok(ModeSet {
                mode: Mode::from_code(*mode).ok_or(Error::BadReply)?,
                data: *data != 0,
                filter: *filter,
            }),
            _ => Err(Error::BadReply),
        }
    }

    pub fn set_mode(&mut self, m: ModeSet) -> Result<()> {
        let data = m.data && m.mode.has_data();
        self.write(&[0x26, 0x00], &[m.mode.code(), data.into(), m.filter.clamp(1, 3)])
    }

    pub fn width(&mut self) -> Result<u8> {
        match self.read(&[0x1A, 0x03])?.as_slice() {
            [b] => civ::decode_byte(*b).ok_or(Error::BadReply),
            _ => Err(Error::BadReply),
        }
    }

    pub fn set_width(&mut self, step: u8) -> Result<()> {
        self.write(&[0x1A, 0x03], &[civ::encode_byte(step)])
    }

    pub fn param(&mut self, p: Param) -> Result<u16> {
        let data = self.read(p.command())?;
        if p.is_level() {
            return civ::decode_level(&data).ok_or(Error::BadReply);
        }
        match (p, data.as_slice()) {
            (Param::Attenuator, [b]) => Ok((*b != 0).into()),
            (_, [b]) => Ok((*b).into()),
            _ => Err(Error::BadReply),
        }
    }

    pub fn set_param(&mut self, p: Param, value: u16) -> Result<()> {
        let value = value.min(p.max());
        if p.is_level() {
            return self.write(p.command(), &civ::encode_level(value));
        }
        let byte = match p {
            Param::Attenuator if value != 0 => 0x20,
            _ => value as u8,
        };
        self.write(p.command(), &[byte])
    }

    pub fn meters(&mut self) -> Result<Meters> {
        let transmitting = self.read(&[0x1C, 0x00])? == [1];
        let mut m = Meters { transmitting, ..Meters::default() };
        if transmitting {
            m.power = self.meter(0x11)?;
            m.swr = self.meter(0x12)?;
            m.alc = self.meter(0x13)?;
        } else {
            m.signal = self.meter(0x02)?;
        }
        Ok(m)
    }

    fn meter(&mut self, which: u8) -> Result<u16> {
        civ::decode_level(&self.read(&[0x15, which])?).ok_or(Error::BadReply)
    }

    /// Transmits up to 30 characters as Morse, if the radio is in CW with break-in on.
    pub fn send_cw(&mut self, text: &str) -> Result<()> {
        // Never repeated on a timeout, because the radio may already be sending it.
        self.request(&[0x17], text.as_bytes()).map(|_| ())
    }

    /// Cuts off the message being sent.
    pub fn stop_cw(&mut self) -> Result<()> {
        self.write(&[0x17], &[0xFF])
    }

    pub fn select_vfo(&mut self, b: bool) -> Result<()> {
        self.write(&[0x07], &[b.into()])
    }

    pub fn equalize_vfos(&mut self) -> Result<()> {
        self.write(&[0x07], &[0xA0])
    }

    /// The frequency and mode the radio last used on one of its bands.
    pub fn band_memory(&mut self, band: u8) -> Result<(u64, ModeSet)> {
        let data = self.read(&[0x1A, 0x01, civ::encode_byte(band), 0x01])?;
        if data.len() < 8 {
            return Err(Error::BadReply);
        }
        let hz = civ::decode_freq(&data[..5]).ok_or(Error::BadReply)?;
        let mode = ModeSet {
            mode: Mode::from_code(data[5]).ok_or(Error::BadReply)?,
            data: data[7] >> 4 != 0,
            filter: data[6].clamp(1, 3),
        };
        Ok((hz, mode))
    }
}

fn port_error(e: std::io::Error) -> Error {
    Error::Port(format!("Lost the connection to the radio ({e})"))
}

fn describe_open_error(path: &str, e: &serialport::Error) -> String {
    match e.kind() {
        serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied) if cfg!(target_os = "linux") => {
            format!("No permission to use {path}. Add your user to the dialout group.")
        }
        serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied) => {
            format!("{path} is in use by another program")
        }
        // Windows reports a busy port as a missing device, so check whether it is really there.
        serialport::ErrorKind::NoDevice if cfg!(windows) && list_ports().iter().any(|p| p.path == path) => {
            format!("{path} is in use by another program")
        }
        _ => format!("Could not open {path}: {e}"),
    }
}

/// The radio's key speed setting covers 6 to 48 words per minute.
pub fn key_speed_wpm(level: u16) -> f32 {
    6.0 + f32::from(level) * 42.0 / 255.0
}

pub fn key_speed_level(wpm: u16) -> u16 {
    ((f32::from(wpm.clamp(6, 48)) - 6.0) * 255.0 / 42.0).round() as u16
}

/// The radio's CW pitch setting covers 300 to 900 Hz.
pub fn cw_pitch_hz(level: u16) -> u32 {
    300 + u32::from(level) * 600 / 255
}

/// A serial port as the settings page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortEntry {
    pub path: String,
    pub label: String,
    likelihood: u8,
}

impl PortEntry {
    pub fn missing(path: &str) -> PortEntry {
        PortEntry { path: path.into(), label: format!("{path} (not connected)"), likelihood: 0 }
    }
}

/// Lists serial ports, the likeliest IC-7300 first.
pub fn list_ports() -> Vec<PortEntry> {
    let mut ports: Vec<PortEntry> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        // macOS lists every device twice; the tty.* twin blocks waiting for carrier.
        .filter(|p| !(cfg!(target_os = "macos") && p.port_name.contains("/tty.")))
        .map(describe_port)
        .collect();
    ports.sort_by(|a, b| b.likelihood.cmp(&a.likelihood).then(a.path.cmp(&b.path)));
    ports
}

fn describe_port(info: SerialPortInfo) -> PortEntry {
    let (likelihood, name) = match &info.port_type {
        SerialPortType::UsbPort(usb) => {
            let serial = usb.serial_number.as_deref().unwrap_or_default();
            // Icom programs the radio's USB chip with "IC-7300 " and the serial number.
            if serial.to_ascii_uppercase().starts_with("IC-7300") {
                (2, Some("IC-7300".to_string()))
            } else if (usb.vid, usb.pid) == (0x10C4, 0xEA60) {
                (1, Some("USB serial adapter".to_string()))
            } else {
                (0, usb.product.clone())
            }
        }
        _ => (0, None),
    };
    let label = match name {
        Some(name) => format!("{} ({name})", info.port_name),
        None => info.port_name.clone(),
    };
    PortEntry { path: info.port_name, label, likelihood }
}

pub struct Found {
    pub radio: Radio,
    pub path: String,
    pub baud: u32,
}

/// Opens one port and works out its speed, starting with `hint` when there is one.
pub fn connect(path: &str, hint: Option<u32>) -> Result<Found> {
    let mut last = Error::Timeout;
    for address in [civ::IC7300, 0x00] {
        for baud in hint.into_iter().chain(BAUD_RATES) {
            let mut radio = Radio::open(path, baud)?;
            match radio.identify(address) {
                Ok(()) => return Ok(Found { radio, path: path.to_string(), baud }),
                Err(Error::Port(e)) => return Err(Error::Port(e)),
                Err(e) => last = e,
            }
        }
    }
    Err(last)
}

/// Finds the radio. Only ports with the radio's USB chip are probed, so other serial
/// devices never receive stray bytes.
pub fn find(hint: Option<u32>) -> Result<Found> {
    if simulator::enabled() {
        return Ok(simulator::connect());
    }
    let mut last = Error::Port("No IC-7300 found. Check the USB cable and that the radio is on.".into());
    for port in list_ports().into_iter().filter(|p| p.likelihood > 0) {
        match connect(&port.path, hint) {
            Ok(found) => return Ok(found),
            Err(Error::Port(e)) => last = Error::Port(e),
            Err(_) => {
                last = Error::Port(format!(
                    "{} is connected but the radio is not answering. Is it switched on?",
                    port.label
                ));
            }
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Replies with canned bytes after echoing what was sent, like the radio's USB echo.
    struct Script {
        replies: VecDeque<Vec<u8>>,
        pending: Vec<u8>,
    }

    impl Link for Script {
        fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            self.pending.extend_from_slice(bytes);
            self.pending.extend(self.replies.pop_front().unwrap_or_default());
            Ok(())
        }
        fn receive(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.pending.len().min(buf.len());
            buf[..n].copy_from_slice(&self.pending[..n]);
            self.pending.drain(..n);
            Ok(n)
        }
    }

    fn radio(replies: &[&[u8]]) -> Radio {
        let mut r = Radio::with_link(Box::new(Script {
            replies: replies.iter().map(|r| r.to_vec()).collect(),
            pending: Vec::new(),
        }));
        r.timeout = Duration::from_millis(5);
        r
    }

    #[test]
    fn skips_echo_and_broadcasts() {
        let mut r = radio(&[&[
            0xFE, 0xFE, 0x00, 0x94, 0x00, 0x00, 0x00, 0x07, 0x14, 0x00, 0xFD, // broadcast
            0xFE, 0xFE, 0xE0, 0x94, 0x03, 0x00, 0x40, 0x07, 0x14, 0x00, 0xFD,
        ]]);
        assert_eq!(r.frequency().unwrap(), 14_074_000);
    }

    #[test]
    fn learns_a_changed_address() {
        let mut r = radio(&[&[], &[0xFE, 0xFE, 0xE0, 0x70, 0x19, 0x00, 0x94, 0xFD]]);
        assert!(r.identify(civ::IC7300).is_err());
        r.identify(0).unwrap();
        assert_eq!(r.address, 0x70);
    }

    #[test]
    fn reports_rejection_and_silence() {
        let mut r = radio(&[&[0xFE, 0xFE, 0xE0, 0x94, 0xFA, 0xFD]]);
        assert!(matches!(r.set_param(Param::Nb, 1), Err(Error::Rejected)));
        assert!(matches!(r.frequency(), Err(Error::Timeout)));
        assert!(matches!(r.set_frequency(80_000_000), Err(Error::Rejected)));
    }

    #[test]
    fn filter_widths() {
        assert_eq!(Mode::Usb.width_hz(0), 50);
        assert_eq!(Mode::Usb.width_hz(9), 500);
        assert_eq!(Mode::Usb.width_hz(10), 600);
        assert_eq!(Mode::Usb.width_hz(40), 3600);
        assert_eq!(Mode::Rtty.width_hz(31), 2700);
        assert_eq!(Mode::Am.width_hz(49), 10_000);
        assert_eq!(Mode::Lsb.passband(1, Some(34)), (-3_000, 0));
        assert_eq!(Mode::Fm.passband(2, None), (-5_000, 5_000));
    }

    #[test]
    fn param_table_matches_indices() {
        for (i, p) in Param::ALL.into_iter().enumerate() {
            assert_eq!(p as usize, i);
        }
    }
}
