//! Changes each setting on a connected radio, reads it back, and restores the original.
//! Never transmits. Stops before touching anything if the radio is in use.
//!
//! Close the app first, then: cargo run --example hardware_check -- --write

use ic7300_controller::radio::{self, Mode, ModeSet, Param, Radio};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
struct Reading {
    frequency: u64,
    mode: ModeSet,
    width: Option<u8>,
    params: Vec<u16>,
}

fn read(r: &mut Radio) -> radio::Result<Reading> {
    let mode = r.mode()?;
    Ok(Reading {
        frequency: r.frequency()?,
        mode,
        width: mode.mode.max_width().map(|_| r.width()).transpose()?,
        params: Param::ALL.into_iter().map(|p| r.param(p)).collect::<radio::Result<_>>()?,
    })
}

fn check(
    name: &str,
    wanted: impl std::fmt::Debug + PartialEq,
    got: impl std::fmt::Debug + PartialEq,
) -> bool {
    let (wanted, got) = (format!("{wanted:?}"), format!("{got:?}"));
    let ok = wanted == got;
    println!(
        "{} {name}: {got}{}",
        if ok { "ok  " } else { "FAIL" },
        if ok { String::new() } else { format!(", wanted {wanted}") }
    );
    ok
}

fn exercise(r: &mut Radio, was: &Reading) -> radio::Result<bool> {
    let mut ok = true;

    let moved = was.frequency + 1_230;
    r.set_frequency(moved)?;
    ok &= check("frequency", moved, r.frequency()?);
    r.set_frequency(was.frequency)?;

    for p in Param::ALL {
        let old = was.params[p as usize];
        let new = match p.max() {
            255 if old > 127 => old - 20,
            255 => old + 20,
            max if old == max => max - 1,
            _ => old + 1,
        };
        r.set_param(p, new)?;
        let got = r.param(p)?;
        // Put it back before judging, so a failure never leaves a setting behind.
        r.set_param(p, old)?;
        // The radio rounds some levels, such as noise reduction, to its own coarser steps.
        let near = p.max() == 255 && got.abs_diff(new) <= 8;
        ok &= near && got != old || check(p.label(), new, got);
        ok &= r.param(p)? == old || check(&format!("{} restored", p.label()), old, r.param(p)?);
    }

    for mode in Mode::ALL {
        let set = ModeSet { mode, data: false, filter: was.mode.filter };
        r.set_mode(set)?;
        ok &= check("mode", set, r.mode()?);
        if let Some(max) = mode.max_width() {
            // Width is remembered per mode and filter, so restore it before moving on.
            let old = r.width()?;
            let new = if old == max { max - 1 } else { old + 1 };
            r.set_width(new)?;
            let got = r.width()?;
            r.set_width(old)?;
            ok &= check(&format!("{} width", mode.label()), mode.width_hz(new), mode.width_hz(got));
        }
        if mode.has_data() {
            let set = ModeSet { data: true, ..set };
            r.set_mode(set)?;
            ok &= check("data mode", set, r.mode()?);
        }
    }
    Ok(ok)
}

/// Switches VFO, copies one to the other, and puts both back.
fn exercise_vfos(r: &mut Radio) -> radio::Result<bool> {
    let bcd = |d: Vec<u8>| ic7300_controller::civ::decode_freq(&d);
    let (here, here_mode) = (r.frequency()?, r.mode()?);
    let other = bcd(r.read(&[0x25, 0x01])?);
    if other == Some(here) {
        println!("skip VFO: both are on the same frequency, so A and B cannot be told apart");
        return Ok(true);
    }
    r.select_vfo(true)?;
    let started_on_a = r.frequency()? != here;
    r.select_vfo(started_on_a)?;
    let mut ok = check("other VFO", other, Some(r.frequency()?));
    let (other, other_mode) = (r.frequency()?, r.mode()?);

    r.select_vfo(!started_on_a)?;
    ok &= check("back to first VFO", here, r.frequency()?);
    r.equalize_vfos()?;
    ok &= check("A = B", Some(here), bcd(r.read(&[0x25, 0x01])?));

    r.select_vfo(started_on_a)?;
    r.set_frequency(other)?;
    r.set_mode(other_mode)?;
    ok &= check("other VFO restored", (other, other_mode), (r.frequency()?, r.mode()?));
    r.select_vfo(!started_on_a)?;
    ok &= check("first VFO kept", (here, here_mode), (r.frequency()?, r.mode()?));
    Ok(ok)
}

/// Streams the scope for a few seconds, where the radio's USB speed allows it.
fn exercise_scope(r: &mut Radio, baud: u32) -> radio::Result<bool> {
    if baud != 115_200 {
        println!("skip scope: it needs 115200 baud, and the radio is at {baud}");
        return Ok(true);
    }
    let here = r.frequency()?;
    r.start_scope()?;
    r.listen(Duration::from_secs(3))?;
    let sweeps = r.take_sweeps();
    // The controls must still work while sweeps are arriving.
    let steady = (0..20).all(|_| matches!(r.frequency(), Ok(f) if f == here));
    r.stop_scope()?;
    if let Some(s) = sweeps.last() {
        println!(
            "     {} sweeps in 3 s, {} to {} Hz, peak {:?}",
            sweeps.len(),
            s.low,
            s.high,
            s.levels.iter().max()
        );
    }
    Ok(check("scope sweeps arrive", true, sweeps.len() >= 3) & check("control while streaming", true, steady))
}

fn restore(r: &mut Radio, was: &Reading) -> radio::Result<()> {
    r.set_frequency(was.frequency)?;
    r.set_mode(was.mode)?;
    if let Some(w) = was.width {
        r.set_width(w)?;
    }
    for p in Param::ALL {
        r.set_param(p, was.params[p as usize])?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut found = radio::find(None).map_err(|e| e.to_string())?;
    let r = &mut found.radio;
    let was = read(r).map_err(|e| e.to_string())?;
    println!("found on {} at {}\nbefore {was:?}", found.path, found.baud);
    std::thread::sleep(Duration::from_secs(5));
    if read(r).map_err(|e| e.to_string())? != was || r.meters().map_err(|e| e.to_string())?.transmitting {
        return Err("someone is using the radio, so nothing was changed".into());
    }
    if !std::env::args().any(|a| a == "--write") {
        println!("Nothing changed. Add --write to test every setting.");
        return Ok(());
    }

    let result = exercise(r, &was).and_then(|ok| Ok(exercise_vfos(r)? & exercise_scope(r, found.baud)? & ok));
    // One more try covers a radio that was busy the first time.
    if restore(r, &was).is_err() {
        restore(r, &was).map_err(|e| format!("could not restore the radio ({e}); it was {was:?}"))?;
    }
    let ok =
        result.map_err(|e| e.to_string())? & check("restored", &was, read(r).map_err(|e| e.to_string())?);
    if ok { Ok(()) } else { Err("some checks failed".into()) }
}
