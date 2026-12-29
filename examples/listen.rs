//! Prints the Morse heard on the radio's sound input. It never opens the radio's serial port.
//!
//! `cargo run --example listen -- 20` listens for 20 seconds.

use ic7300_controller::audio::{self, AudioEvent};
use std::time::Duration;

fn main() {
    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(20);
    println!("Sound inputs: {:?}", audio::inputs());
    let _listener = audio::listen(None, |event| match event {
        AudioEvent::Reception(_) => {}
        event => println!("{event:?}"),
    });
    std::thread::sleep(Duration::from_secs(seconds));
}
