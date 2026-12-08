//! windows-airplay CLI — the runnable front-end for the engine.
//!
//! Working today, on real hardware:
//!
//! * `discover` — mDNS browse of `_airplay._tcp.local.` through
//!   `airplay-core`'s TXT parser, listing the receivers on the LAN.
//! * `capture` — WASAPI loopback of the default render endpoint,
//!   re-chunked to 44.1 kHz / 352 frames, with per-window level readout.
//!
//! Not here yet: the AirPlay 2 session itself (HAP pairing → SETUP → ALAC
//! over encrypted RTP). See README "Next 3 build steps", step 2.

use airplay_core::Receiver;
use engine::Engine;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const HELP: &str = "\
windows-airplay — system audio to AirPlay speakers

USAGE:
    windows-airplay <command> [options]

COMMANDS:
    discover [--timeout SECS] [--json]
                        List AirPlay receivers on the LAN (mDNS)
    capture  [--seconds SECS]
                        Tap the system mix via WASAPI loopback and show
                        level per 0.5 s window (proves capture works)
    play --to NAME [--seconds SECS]
                        Send the system mix to an AirPlay 1 speaker (RAOP,
                        plain L16 over RTP — no pairing needed)
    pair --to NAME      Run HAP transient pair-setup and derive the
                        AirPlay 2 control-channel keys (milestone 2)
    stream --to NAME [--seconds SECS] [--volume PCT]
                        Full AirPlay 2 path: pair, encrypted SETUP, then
                        send the system mix as PCM over encrypted RTP
    volume --to NAME --pct 0-100
                        Set the speaker's volume (opens a short session;
                        the receiver rejects volume changes without one)
    status              Print engine state
    version             Print version
    help                This text
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };

    match cmd {
        "--help" | "-h" | "help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        "--version" | "-V" | "version" => {
            println!("windows-airplay {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "status" => {
            let e = Engine::new();
            println!("state:  {:?}", e.state());
            println!(
                "volume: {:.0}% ({:.1} dB as sent to a receiver)",
                e.volume() * 100.0,
                e.volume_db()
            );
            println!(
                "capture: system mix, {:?}",
                audio_capture::AudioFormat::AIRPLAY_REALTIME
            );
            println!(
                "chunk:   {} frames ({} samples interleaved)",
                audio_capture::FRAMES_PER_CHUNK,
                audio_capture::FRAMES_PER_CHUNK * 2
            );
            ExitCode::SUCCESS
        }
        "discover" => cmd_discover(rest),
        "capture" => cmd_capture(rest),
        "play" => cmd_play(rest),
        "pair" => cmd_pair(rest),
        "stream" => cmd_stream(rest),
        "volume" => cmd_volume(rest),
        other => {
            eprintln!("unknown command: {other}\n\n{HELP}");
            ExitCode::FAILURE
        }
    }
}

fn flag_value(args: &[String], name: &str, default: u64) -> u64 {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn flag_str(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// Stream the system mix to one AirPlay 1 speaker over RAOP.
fn cmd_play(args: &[String]) -> ExitCode {
    let seconds = flag_value(args, "--seconds", 10).clamp(1, 3600);
    let Some(target) = flag_str(args, "--to") else {
        eprintln!("play needs --to <speaker name>\n\n{HELP}");
        return ExitCode::FAILURE;
    };

    println!("looking for \"{target}\" on the LAN…");
    let receivers = match raop::browse::browse(Duration::from_secs(6)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("RAOP discovery failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    if receivers.is_empty() {
        eprintln!(
            "no AirPlay 1 (RAOP) receivers answered. HomePods advertise _raop._tcp; \
             try again with a longer window or check the speaker is awake."
        );
        return ExitCode::FAILURE;
    }
    let pick = receivers
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(&target))
        .or_else(|| {
            let needle = target.to_lowercase();
            receivers
                .iter()
                .find(|r| r.name.to_lowercase().contains(&needle))
        });
    let Some(receiver) = pick else {
        let names: Vec<&str> = receivers.iter().map(|r| r.name.as_str()).collect();
        eprintln!("no speaker matching \"{target}\". Found: {}", names.join(", "));
        return ExitCode::FAILURE;
    };

    println!(
        "{} at {}:{}  cn={:?} et={:?} {} Hz {} ch",
        receiver.name,
        receiver.addr,
        receiver.port,
        receiver.codecs,
        receiver.encryption,
        receiver.sample_rate,
        receiver.channels
    );

    let mut session = match raop::Session::open(receiver) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("could not open RAOP session: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "session open — RTP to {} for {}s (playing whatever this PC renders)",
        session.destination(),
        seconds
    );

    let (tx, rx) = mpsc::channel();
    let capture = match audio_capture::start_system_mix(tx) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("capture unavailable: {e}");
            session.close();
            return ExitCode::FAILURE;
        }
    };
    println!("source: {}", capture.description());

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let silence = audio_capture::PcmChunk::silence(audio_capture::AudioFormat::AIRPLAY_REALTIME);
    let mut frames_sent: u64 = 0;
    let mut peak = 0.0f32;
    let mut silence_packets = 0u32;

    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                peak = peak.max(chunk.peak());
                frames_sent += chunk.frames() as u64;
                if let Err(e) = session.send_pcm(&chunk.samples) {
                    eprintln!("send failed: {e}");
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Keep RTP time moving even if the mix stalls.
                silence_packets += 1;
                frames_sent += silence.frames() as u64;
                if let Err(e) = session.send_pcm(&silence.samples) {
                    eprintln!("send failed: {e}");
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    session.close();
    println!(
        "done — {:.1}s of audio sent, peak {:.3} ({} silence packets)",
        frames_sent as f32 / 44_100.0,
        peak,
        silence_packets
    );
    ExitCode::SUCCESS
}

/// HAP transient pair-setup against one receiver (milestone 2, step 1).
fn cmd_pair(args: &[String]) -> ExitCode {
    let Some(target) = flag_str(args, "--to") else {
        eprintln!("pair needs --to <speaker name>\n\n{HELP}");
        return ExitCode::FAILURE;
    };

    println!("looking for \"{target}\" on the LAN…");
    let receivers = match discovery::browse(Duration::from_secs(6)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("discovery failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let pick = receivers
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(&target))
        .or_else(|| {
            let needle = target.to_lowercase();
            receivers
                .iter()
                .find(|r| r.name.to_lowercase().contains(&needle))
        });
    let Some(receiver) = pick else {
        let names: Vec<&str> = receivers.iter().map(|r| r.name.as_str()).collect();
        eprintln!("no speaker matching \"{target}\". Found: {}", names.join(", "));
        return ExitCode::FAILURE;
    };

    println!(
        "pairing with {} ({}:{}, model {})…",
        receiver.name,
        receiver.host,
        receiver.port,
        receiver.model.as_deref().unwrap_or("-")
    );

    let start = Instant::now();
    match hap::pair_and_verify(&receiver.host, receiver.port) {
        Ok(paired) => {
            println!(
                "paired + encrypted in {:?} — HAP transient pair-setup and the",
                start.elapsed()
            );
            println!(
                "ChaCha20-Poly1305 control channel both work (keys {} + {} bytes, not printed)",
                paired.keys.write.len(),
                paired.keys.read.len()
            );
            let plist = paired.info_body.starts_with(b"bplist00");
            println!(
                "encrypted GET /info -> HTTP {} {} bytes{}",
                paired.info_status,
                paired.info_body.len(),
                if plist { " (binary plist)" } else { "" }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("pairing failed after {:?}: {e}", start.elapsed());
            ExitCode::FAILURE
        }
    }
}

/// Find one receiver by name (exact, then substring).
fn pick_receiver<'a>(
    receivers: &'a [airplay_core::Receiver],
    target: &str,
) -> Option<&'a airplay_core::Receiver> {
    receivers
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(target))
        .or_else(|| {
            let needle = target.to_lowercase();
            receivers
                .iter()
                .find(|r| r.name.to_lowercase().contains(&needle))
        })
}

/// Set a speaker's volume.
///
/// The receiver answers `455 Method Not Valid In This State` to
/// `SET_PARAMETER volume` unless a stream session exists, so this opens a
/// short session first (SETUP + RECORD) and tears it down afterwards.
fn cmd_volume(args: &[String]) -> ExitCode {
    let Some(target) = flag_str(args, "--to") else {
        eprintln!("volume needs --to <speaker name> and --pct <0-100>

{HELP}");
        return ExitCode::FAILURE;
    };
    let Some(pct) = flag_str(args, "--pct").and_then(|v| v.parse::<f32>().ok()) else {
        eprintln!(
            "volume needs --pct <0-100>. Reading the current level is not possible:              HomePods do not report volume in /info, only over the event channel."
        );
        return ExitCode::FAILURE;
    };
    if !(0.0..=100.0).contains(&pct) {
        eprintln!("--pct must be 0-100");
        return ExitCode::FAILURE;
    }

    let receivers = match discovery::browse(Duration::from_secs(8)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("discovery failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(receiver) = pick_receiver(&receivers, &target) else {
        let names: Vec<&str> = receivers.iter().map(|r| r.name.as_str()).collect();
        eprintln!("no speaker matching \"{target}\". Found: {}", names.join(", "));
        return ExitCode::FAILURE;
    };

    let paired = match hap::pair_and_verify(&receiver.host, receiver.port) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pairing failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut session = match airplay2::Session::open(paired, &receiver.host) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("SETUP failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = session.set_volume_percent(pct);
    session.close();
    match result {
        Ok(db) => {
            println!("{} volume set to {pct:.0}% ({db:.1} dBFS)", receiver.name);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("set failed: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Full AirPlay 2 path: pair, SETUP, then stream the system mix.
fn cmd_stream(args: &[String]) -> ExitCode {
    let seconds = flag_value(args, "--seconds", 10).clamp(1, 3600);
    let Some(target) = flag_str(args, "--to") else {
        eprintln!("stream needs --to <speaker name>\n\n{HELP}");
        return ExitCode::FAILURE;
    };

    let receivers = match discovery::browse(Duration::from_secs(6)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("discovery failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let pick = receivers
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(&target))
        .or_else(|| {
            let needle = target.to_lowercase();
            receivers
                .iter()
                .find(|r| r.name.to_lowercase().contains(&needle))
        });
    let Some(receiver) = pick else {
        let names: Vec<&str> = receivers.iter().map(|r| r.name.as_str()).collect();
        eprintln!("no speaker matching \"{target}\". Found: {}", names.join(", "));
        return ExitCode::FAILURE;
    };
    println!(
        "{} at {}:{} ({}), pairing…",
        receiver.name,
        receiver.host,
        receiver.port,
        receiver.model.as_deref().unwrap_or("-")
    );

    let start = Instant::now();
    let paired = match hap::pair_and_verify(&receiver.host, receiver.port) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pairing failed after {:?}: {e}", start.elapsed());
            return ExitCode::FAILURE;
        }
    };
    println!("paired + encrypted in {:?}", start.elapsed());

    let mut session = match airplay2::Session::open(paired, &receiver.host) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("SETUP failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "SETUP ok — RTP/UDP to {}:{} (event port {}, stream up after {:?})",
        receiver.host,
        session.data_port(),
        session.event_port(),
        start.elapsed()
    );

    if let Some(pct) = flag_str(args, "--volume").and_then(|v| v.parse::<f32>().ok()) {
        match session.set_volume_percent(pct) {
            Ok(db) => println!("volume set to {pct:.0}% ({db:.1} dBFS)"),
            Err(e) => eprintln!("could not set volume: {e}"),
        }
    }

    let (tx, rx) = mpsc::channel();
    let capture = match audio_capture::start_system_mix(tx) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("capture unavailable: {e}");
            session.close();
            return ExitCode::FAILURE;
        }
    };
    println!("source: {}", capture.description());

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let silence = audio_capture::PcmChunk::silence(audio_capture::AudioFormat::AIRPLAY_REALTIME);
    let mut peak = 0.0f32;
    let mut silence_packets = 0u32;

    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(chunk) => {
                peak = peak.max(chunk.peak());
                if let Err(e) = session.send_pcm(&chunk.samples) {
                    eprintln!("send failed: {e}");
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                silence_packets += 1;
                if let Err(e) = session.send_pcm(&silence.samples) {
                    eprintln!("send failed: {e}");
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let packets = session.packets_sent();
    let drift_ms = session.drift_ms();
    session.close();
    println!(
        "done — {packets} RTP packets ({} frames, {:.1}s of audio), peak {peak:.3}, {silence_packets} silence blocks, pacing drift {:+.0} ms",
        packets * 352,
        (packets * 352) as f32 / 44_100.0,
        drift_ms
    );
    ExitCode::SUCCESS
}

fn cmd_discover(args: &[String]) -> ExitCode {
    let timeout = Duration::from_secs(flag_value(args, "--timeout", 6).clamp(1, 120));
    let json = args.iter().any(|a| a == "--json");

    if !json {
        println!(
            "browsing {} for {}s (mDNS, no Bonjour required)…",
            discovery::AIRPLAY_SERVICE,
            timeout.as_secs()
        );
    }

    let receivers = match discovery::browse(timeout) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("discovery failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Feed the engine exactly like the tray app will.
    let mut engine = Engine::new();
    engine.start_discovery();
    engine.set_receivers(receivers.clone());

    if json {
        println!("{}", receivers_json(&receivers));
        return ExitCode::SUCCESS;
    }

    if receivers.is_empty() {
        println!(
            "\nNo AirPlay receivers answered.\n\
             - HomePods on the same subnet? (mDNS does not cross VLANs)\n\
             - HomePods awake? they drop off mDNS when idle on some networks\n\
             - try again with a longer window: --timeout 10"
        );
    } else {
        println!(
            "\n{} receiver(s) — engine {:?}\n",
            receivers.len(),
            engine.state()
        );
        print_receivers(&receivers);
    }
    ExitCode::SUCCESS
}

fn print_receivers(receivers: &[Receiver]) {
    for (i, r) in receivers.iter().enumerate() {
        println!("{}. {} {}", i + 1, r.name, if r.is_homepod() { "[HomePod]" } else { "" });
        println!("   address  {}:{}", r.host, r.port);
        println!(
            "   model    {}   airplay srcvers {}   os {}",
            r.model.as_deref().unwrap_or("-"),
            r.source_version.as_deref().unwrap_or("-"),
            r.os_version.as_deref().unwrap_or("-"),
        );
        println!(
            "   group    {}{}{}",
            r.group_id.as_deref().unwrap_or("-"),
            match r.group_name.as_deref() {
                Some(n) => format!("  \"{n}\""),
                None => String::new(),
            },
            if r.is_stereo_pair_member {
                "  (stereo pair)"
            } else {
                ""
            }
        );
        if !r.features.words.is_empty() {
            let words: Vec<String> = r.features.words.iter().map(|w| format!("0x{w:X}")).collect();
            println!("   features {}", words.join(","));
        }
        println!();
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn opt_json(v: &Option<String>) -> String {
    match v {
        Some(s) => format!("\"{}\"", json_escape(s)),
        None => "null".to_string(),
    }
}

fn receivers_json(receivers: &[Receiver]) -> String {
    let items: Vec<String> = receivers
        .iter()
        .map(|r| {
            let features: Vec<String> = r.features.words.iter().map(|w| format!("\"0x{w:X}\"")).collect();
            format!(
                "{{\"name\":\"{}\",\"host\":\"{}\",\"port\":{},\"model\":{},\"srcvers\":{},\
                 \"osvers\":{},\"group_id\":{},\"homepod\":{},\"stereo_pair_member\":{},\
                 \"features\":[{}]}}",
                json_escape(&r.name),
                json_escape(&r.host),
                r.port,
                opt_json(&r.model),
                opt_json(&r.source_version),
                opt_json(&r.os_version),
                opt_json(&r.group_id),
                r.is_homepod(),
                r.is_stereo_pair_member,
                features.join(",")
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn cmd_capture(args: &[String]) -> ExitCode {
    let seconds = flag_value(args, "--seconds", 5).clamp(1, 3600);
    let (tx, rx) = mpsc::channel();

    let capture = match audio_capture::start_system_mix(tx) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("capture unavailable: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("source: {}", capture.description());
    println!(
        "output: {} Hz / {} ch, {} frames per chunk",
        capture.format().sample_rate,
        capture.format().channels,
        audio_capture::FRAMES_PER_CHUNK
    );
    println!("listening for {seconds}s — play something to see a level\n");

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut window_start = Instant::now();
    let mut chunks = 0usize;
    let mut frames = 0usize;
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f64;
    let mut samples = 0usize;
    let mut total_chunks = 0usize;

    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                chunks += 1;
                total_chunks += 1;
                frames += chunk.frames();
                peak = peak.max(chunk.peak());
                for s in &chunk.samples {
                    sum_sq += (*s as f64) * (*s as f64);
                }
                samples += chunk.samples.len();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if window_start.elapsed() >= Duration::from_millis(500) {
            let rms = if samples > 0 {
                (sum_sq / samples as f64).sqrt()
            } else {
                0.0
            };
            let db = if peak > 0.0 {
                20.0 * (peak as f64).log10()
            } else {
                f64::NEG_INFINITY
            };
            let bar = level_bar(peak);
            println!(
                "  {:>5.1}s  chunks {:>4}  frames {:>6}  peak {:>5.3} ({:>6.1} dB)  rms {:.4}  {bar}",
                total_chunks as f32 * audio_capture::FRAMES_PER_CHUNK as f32
                    / capture.format().sample_rate as f32,
                chunks,
                frames,
                peak,
                db,
                rms
            );
            window_start = Instant::now();
            chunks = 0;
            frames = 0;
            peak = 0.0;
            sum_sq = 0.0;
            samples = 0;
        }
    }

    println!(
        "\ncaptured {total_chunks} chunks ({:.2}s of 44.1 kHz stereo audio) via loopback",
        total_chunks as f32 * audio_capture::FRAMES_PER_CHUNK as f32 / 44_100.0
    );
    if total_chunks == 0 {
        println!(
            "note: the endpoint delivered no audio. On WASAPI loopback the mix is \
             only pushed while something is actually rendering."
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn level_bar(peak: f32) -> String {
    let n = ((peak.clamp(0.0, 1.0) * 24.0).round() as usize).min(24);
    format!("[{}{}]", "#".repeat(n), " ".repeat(24 - n))
}
