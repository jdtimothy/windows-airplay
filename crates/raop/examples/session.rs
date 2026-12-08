//! Diagnostic: connect to a receiver and run ANNOUNCE/SETUP/RECORD.
//!
//! ```text
//! cargo run -p raop --example session -- 192.168.5.122
//! ```
//!
//! Prints each RTSP step with timing so a stalled handshake is obvious.

use std::time::{Duration, Instant};

fn main() {
    let addr = std::env::args().nth(1).unwrap_or_else(|| "192.168.5.122".into());
    let t0 = Instant::now();
    let receivers = raop::browse::browse(Duration::from_secs(4)).expect("browse");
    println!("browse: {} receiver(s) in {:?}", receivers.len(), t0.elapsed());
    for r in &receivers {
        println!("  {:<14} {:>15}:{} cn={:?} et={:?}", r.name, r.addr, r.port, r.codecs, r.encryption);
    }

    let target = receivers
        .iter()
        .find(|r| r.addr == addr || r.name.eq_ignore_ascii_case(&addr));
    let Some(target) = target else {
        println!("no receiver matching {addr}");
        return;
    };

    let t1 = Instant::now();
    match raop::Session::open(target) {
        Ok(mut s) => {
            println!("session open for {} in {:?}", target.name, t1.elapsed());
            println!("  destination {}", s.destination());
            // 1 s of a soft 440 Hz tone, then silence, so a receiver that is
            // audible will be recognisable.
            let mut sent = 0u64;
            for block in 0..3 {
                let mut samples = Vec::with_capacity(352 * 2);
                for i in 0..352 {
                    let phase = (sent + i as u64) as f32;
                    let v = if block < 2 {
                        (2.0 * std::f32::consts::PI * 440.0 * phase / 44_100.0).sin() * 0.15
                    } else {
                        0.0
                    };
                    samples.push(v);
                    samples.push(v);
                }
                s.send_pcm(&samples).expect("send");
                sent += 352;
                std::thread::sleep(Duration::from_millis(8));
            }
            println!("sent {} frames", sent);
            std::thread::sleep(Duration::from_millis(500));
            s.close();
            println!("closed");
        }
        Err(e) => println!("open failed after {:?}: {e}", t1.elapsed()),
    }
}
