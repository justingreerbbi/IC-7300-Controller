//! Finds the radio and prints its settings. Only reads, never writes.
use ic7300_controller::radio::{self, Param};

fn main() {
    for p in radio::list_ports() {
        println!("port: {}", p.label);
    }
    let mut f = match radio::find(None) {
        Ok(f) => f,
        Err(e) => return eprintln!("{e}"),
    };
    println!("found {} at {}", f.path, f.baud);
    let r = &mut f.radio;
    println!("frequency {:?}\nmode {:?}\nwidth {:?}", r.frequency(), r.mode(), r.width());
    for p in Param::ALL {
        println!("{p:?} {:?}", r.param(p));
    }
    println!("{:?}", r.meters());
    for band in 1..=11 {
        println!(
            "band {band}: {:?} raw {:02X?}",
            r.band_memory(band),
            r.read(&[0x1A, 0x01, radio_bcd(band), 1])
        );
    }
    // Which control line, if any, keys the transmitter / CW / RTTY; CI-V transceive; echo.
    for item in [0x78u8, 0x79, 0x80, 0x71, 0x74, 0x75] {
        println!("menu 00{item:02X}: {:02X?}", r.read(&[0x1A, 0x05, 0x00, item]));
    }
    let t = std::time::Instant::now();
    for _ in 0..20 {
        let _ = r.meters();
    }
    println!("20 meter reads: {:?}", t.elapsed());
}

fn radio_bcd(n: u8) -> u8 {
    ((n / 10) << 4) | (n % 10)
}
