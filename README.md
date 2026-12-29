<p align="center">
  <img src="assets/icon.png" width="96" alt="">
</p>

<h1 align="center">IC-7300 Controller</h1>

<p align="center">
  A native desktop app for controlling the Icom IC-7300 over its USB cable.
</p>

![The main window with the 20 m FT8 preset active](docs/images/main-dark.png)

Plug in the radio, open the app, and it finds the IC-7300 and connects. Watch the band on a live
waterfall, click a signal to tune to it, change modes and filters, and save the frequencies you use as presets that bring back all their settings in one click.

It is written in Rust with [Slint](https://slint.dev) and compiles to a single program with no web
view. The code is shared between Windows, macOS and Linux.

**Contents:** [Features](#features) · [Supported systems](#supported-systems) ·
[Get started](#get-started) · [Using the app](#using-the-app) · [Presets](#presets) ·
[Transmit safety](#transmit-safety) · [Troubleshooting](#troubleshooting) ·
[Development](#development) · [License](#license)

## Features

| Area | What you can do |
|------|-----------------|
| Connection | Find the radio and its serial speed automatically, or pick a port yourself. The app reconnects after the cable is unplugged or the radio is turned off. |
| Waterfall | See the radio's own spectrum scope live, with your filter's passband marked. Click a signal to tune to it. Needs [one radio setting](#turn-on-the-waterfall). |
| Tuning | Scroll over a digit, step with the arrow keys or buttons, or type a frequency. Covers the radio's full 0.030 to 74.800 MHz receive range. |
| Bands | One button each for 160 to 6 meters. Each returns to where the radio was last tuned on that band. |
| Modes | LSB, USB, CW, CW-R, RTTY, RTTY-R, AM and FM, with data mode where the radio offers it. |
| Filters | FIL1, FIL2 and FIL3, with adjustable width. |
| Receive | Volume, RF gain, squelch, preamp, attenuator, AGC, noise blanker, noise reduction and auto notch. |
| VFO | Switch between A and B, copy one to the other, and turn split on or off. |
| Morse | Type a message and the radio sends it in Morse. What the radio hears comes back as text, in a [messenger window](#send-and-receive-morse). |
| Transmit power | Set the power level. The app only transmits [when you send a Morse message](#transmit-safety). |
| Meters | S-meter on receive. Power, SWR and ALC while the radio transmits. |
| Clock | UTC time for your log. |
| Presets | Save a frequency with its settings and recall everything in one click. |

Changes made on the radio's own knobs and buttons show up in the app. It also follows your system's
light or dark theme.

![The main window in the light theme](docs/images/main-light.png)

## Supported systems

| System | Status |
|--------|--------|
| Windows 11 | Tested with an IC-7300. Sending Morse has only been tested with the simulated radio so far. |
| macOS | Not tested yet |
| Linux | Not tested yet |

Only the IC-7300 is supported. Other Icom radios use a different identity code, so the app does not
connect to them.

## Get started

1. **Connect the radio** to the computer with a USB cable and turn it on.
2. **Check the driver.** On Windows, install Icom's USB driver if the radio does not appear. On
   Linux, add your user to the `dialout` group, then sign out and back in.
3. **Build the app.** Install [Rust](https://rustup.rs), then run:

   ```sh
   git clone https://github.com/justingreerbbi/IC-7300-Controller.git
   cd IC-7300-Controller
   cargo build --release
   ```

4. **Open it.** The program is `target/release/ic7300-controller` (`.exe` on Windows).

On Linux, install the build packages first. On Debian or Ubuntu:

```sh
sudo apt install libudev-dev libasound2-dev libxkbcommon-dev libfontconfig1-dev pkg-config
```

For a macOS app bundle:

```sh
cargo install cargo-bundle
cargo bundle --release
```

### Turn on the waterfall

The radio only sends its scope over USB at its fastest setting. On the radio, open
`MENU > SET > Connectors > CI-V` and set:

1. `CI-V USB Port` to `Unlink from [REMOTE]`
2. `CI-V USB Baud Rate` to `115200`

The app reconnects by itself. Everything except the waterfall also works at slower speeds, but the app
responds more slowly.

### Try it without a radio

Set the `IC7300_SIMULATE` environment variable to `1` before you open the app, and it runs with a
simulated radio and made-up signals.

## Using the app

### Connect

The app looks for the radio each time it opens. To search again or choose a port by hand, select
**Connection**.

![The connection page](docs/images/connection.png)

### Waterfall

The top of the scope shows signals now, and the waterfall below shows the last few seconds. The orange
line is your frequency and the shaded area is what the filter lets through.

- **Click** a signal to tune to it. The frequency is rounded to suit the mode: 10 Hz for CW and RTTY,
  100 Hz for SSB, and 1 kHz for AM and FM.
- **Scroll** over it to tune in the same steps.
- **Center** keeps your frequency in the middle, with a span from ± 2.5 to ± 500 kHz.
- **Fixed** shows the band edges set on the radio.

Signals stay lined up in the waterfall as you tune. Center, Fixed and span also change the scope on the
radio's screen.

### Tune

- Scroll over any digit to change it.
- Select a digit, then use the up and down arrow keys to change it, and left and right to move to the
  next one.
- Use **−** and **+** to step the underlined digit.
- Type a frequency in **Go to MHz** and press Enter. `14.074`, `14,074` and `14.074.000` all work.

### Send and receive Morse

Select **Morse** at the top of the main window. It opens a second window that works like a messenger:
what the radio hears is on the left, what you send is on the right, and each transmission is its own
line with its UTC time.

![The Morse window during a contact](docs/images/morse.png)

To send:

1. Put the radio in CW. If it is in another mode, the window offers a **Switch to CW** button.
2. Turn on **Break-in**. The radio only transmits typed messages while it is on.
3. Set the speed and power, type your message and press Enter.

**Stop** or the Esc key cuts a message short. So does changing the frequency, band, mode or VFO in the
app, or closing the window. You can send letters, numbers and `/ ? . , - : ' ( ) = + " @`.

To receive, tune until the signal sounds like your usual CW pitch. The app listens within 200 Hz of it,
from about 5 to 60 words per minute, and starts a new line after two seconds of silence. A `_` stands
for a letter it could not make out. Clear signals with steady timing read well. Weak, crowded or
unevenly keyed ones come out patchy, as with any decoder.

The radio keys the Morse itself, but it cannot decode it. The app does that from the radio's sound,
which comes over the same USB cable. If nothing appears, check the list at the top of the window. The
sound does not depend on the radio's volume knob.

### 60 meters

The 60 m button goes to 5.3305 MHz USB, the first US channel, because the radio has no memory for that
band. Band limits follow the US band plan and only decide which button is highlighted.

## Presets

<img src="docs/images/presets.png" width="260" align="right" alt="The preset list while saving a new preset">

Set the radio the way you want it, select **Save current as preset**, and give it a name. Click a
preset to bring everything back.

The selected preset has three more buttons:

- **Update** replaces it with the radio's current settings.
- **Rename** changes its name.
- **Delete** removes it, with a short time to undo.

A preset stores:

- frequency, mode, data mode, filter and filter width
- preamp, attenuator and AGC
- noise blanker, noise reduction and their levels
- auto notch, RF gain and squelch
- transmit power

Volume is left where you have it. Recalling a preset turns split off, so you cannot transmit on an
unrelated frequency by mistake.

<br clear="right">

Presets are kept in `presets.json`, a readable file you can back up or copy to another computer:

| System  | Folder |
|---------|--------|
| Windows | `%APPDATA%\IC-7300 Controller\config` |
| macOS   | `~/Library/Application Support/IC-7300-Controller` |
| Linux   | `~/.config/ic-7300controller` |

To use another folder, set the `IC7300_DATA_DIR` environment variable.

## Transmit safety

The app transmits in one case only: when you send a message in the Morse window, with the radio in CW
and break-in on. It has no other transmit button and never starts the tuner. Check your antenna, power
and frequency before you send.

The IC-7300 can also be set to transmit when a program raises one of the USB port's control lines. The
app keeps those lines low. On macOS and Linux, the system itself raises them for a moment whenever a
port is opened, so leave `USB SEND` and `USB Keying` off on the radio unless another program needs
them.

You are responsible for operating within your license.

## Troubleshooting

| What you see | What to do |
|--------------|------------|
| No IC-7300 found | Check the cable, that the radio is on, and on Windows that Icom's USB driver is installed. |
| The port is in use by another program | Close other radio software, such as a logger or WSJT-X. Only one program can use the port at a time. The app connects when the port is free. |
| The radio is connected but not answering | Turn the radio on. If it is on, check that `USB Serial Function` in its Connectors menu is set to `CI-V`. |
| No permission to use the port (Linux) | Add your user to the `dialout` group, then sign out and back in. |
| The Morse window shows no text | Check that the radio is in CW and the signal is at your CW pitch. On the radio, `ACC/USB Output Select` in the Connectors menu should be `AF`. |
| A Morse message says the radio did not transmit | Check that break-in is on and that the frequency is one the radio can transmit on. |
| There is no waterfall | [Change the two USB settings](#turn-on-the-waterfall) on the radio. |
| The app is slow to follow the radio | Raise the [CI-V speed](#turn-on-the-waterfall). |

## Development

| Path | Contents |
|------|----------|
| `src/civ.rs` | Icom CI-V message format |
| `src/radio.rs` | Finding the radio and every command the app sends |
| `src/scope.rs` | Decoding and drawing the spectrum and waterfall |
| `src/morse.rs` | Morse code and the decoder |
| `src/audio.rs` | Listening to the radio's sound input |
| `src/simulator.rs` | The simulated radio |
| `src/worker.rs` | The thread that talks to the radio, so a slow link never freezes the window |
| `src/store.rs` | Presets and settings on disk |
| `src/main.rs` | Connects the window to the radio |
| `ui/` | The interface, in Slint |

Run the tests, which need no radio:

```sh
cargo test
```

With a radio connected and the app closed:

```sh
cargo run --example probe                       # reads the radio, changes nothing
cargo run --example listen                      # prints the Morse the radio hears
cargo run --example hardware_check -- --write   # changes each setting, checks it, restores it
```

`hardware_check` stops without changing anything if someone is using the radio. It never transmits.

## License

Copyright 2026 Justin Greer.

Licensed under the [Apache License 2.0](LICENSE). You may use, change, share and sell this software,
including in closed-source products. If you distribute it, or anything based on it, you must include
the license and keep the credit to Justin Greer in the [NOTICE](NOTICE) file.

If you use this project in your own work, a visible credit such as "Based on IC-7300 Controller by
Justin Greer" is appreciated.

## Credits

<a href="https://slint.dev"><img src="docs/images/made-with-slint.svg" width="140" alt="Made with Slint"></a>

The interface uses Slint under its
[royalty-free license](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md).
If you distribute your own version, keep the Slint badge in the app or on your download page, as that
license asks.

Screenshots were taken with a simulated radio.

This is an independent project and is not affiliated with Icom. Icom and IC-7300 are names belonging
to Icom Inc.
