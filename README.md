# IC-7300 Controller

A native desktop app for controlling an Icom IC-7300 over its USB cable. One Rust codebase for
Windows, macOS and Linux, with no web view.

- Finds the radio by its USB name and works out the serial speed on its own.
- Tunes by scrolling over or selecting a digit, by typing a frequency, or by band button.
- Controls mode, data mode, filter and width, volume, RF gain, squelch, preamp, attenuator, AGC,
  noise blanker, noise reduction, auto notch, transmit power, VFO A/B and split.
- Follows changes made on the radio, and shows the S-meter, or power and SWR while transmitting.
- Presets save a frequency with its settings and bring them back in one click.

The app has no transmit button and never keys the radio. It also holds the serial control lines
low, because the radio can be set to transmit on them.

## Radio setup

Connect the USB cable and turn the radio on. On Windows, install Icom's USB driver first if the
radio does not appear. On Linux, your user must be in the `dialout` group.

The default CI-V settings work. For a quicker response, set
`MENU > SET > Connectors > CI-V > CI-V USB Baud Rate` to 115200.

On macOS and Linux the system briefly raises the serial control lines whenever a port is opened.
Leave `USB SEND` and `USB Keying` off on the radio unless another program needs them.

## Presets

A preset stores frequency, mode, data mode, filter, filter width, attenuator, preamp, AGC, noise
blanker, noise reduction, auto notch, RF gain, squelch and transmit power. Volume is left alone.
Recalling a preset turns split off, so a transmission cannot go out on an unrelated frequency.

Presets live in `presets.json` in the app's config folder:

| System  | Folder |
|---------|--------|
| Windows | `%APPDATA%\IC-7300 Controller\config` |
| macOS   | `~/Library/Application Support/IC-7300-Controller` |
| Linux   | `~/.config/ic-7300controller` |

## Build

Install Rust from <https://rustup.rs>, then:

    cargo build --release

The program is `target/release/ic7300-controller`. Linux also needs
`libudev-dev libxkbcommon-dev libfontconfig1-dev pkg-config`.

For a macOS app bundle, run `cargo install cargo-bundle` and then `cargo bundle --release`.

## Test

    cargo test
    cargo run --example probe                       # read a connected radio, change nothing
    cargo run --example hardware_check -- --write   # change every setting, check it, restore it

## Credits

The interface uses [Slint](https://slint.dev) under its royalty-free license.
