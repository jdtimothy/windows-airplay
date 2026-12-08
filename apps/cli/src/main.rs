//! windows-airplay CLI — the scaffold's runnable front-end.
//!
//! `discover` runs a real, bounded mDNS browse (milestone 1, see
//! README "Next 3 build steps") and lists the AirPlay receivers it
//! finds; `pair` drives the Step 2 pairing/session scaffold against
//! one receiver (reachability probe today — see `docs/PAIRING.md`);
//! the other commands exercise the engine's state machine.

use airplay_core::discovery::browse_receivers;
use airplay_core::session::{PairSession, PairingMode, SessionState, TcpProbeTransport};
use airplay_core::Receiver;
use engine::Engine;
use std::collections::HashMap;
use std::process::ExitCode;
use std::time::Duration;

const HELP: &str = "\
windows-airplay — system audio to AirPlay speakers (scaffold)

USAGE:
    windows-airplay <command> [options]

COMMANDS:
    discover    List AirPlay receivers on the LAN (mDNS browse)
    pair        Attempt a pairing session with one receiver (Step 2
                scaffold: reachability + session plan; HAP pair-setup
                is not wired yet — see docs/PAIRING.md)
    status      Print engine state
    version     Print version
    help        This text

DISCOVER OPTIONS:
    --timeout <seconds>   How long to browse (default 5, max 60)
                          May also be written --timeout=<seconds>

PAIR USAGE:
    pair [<name>] [--host <addr>] [--port <port>] [--timeout <seconds>]
                          With no --host, receivers are discovered
                          first; <name> selects one (case-insensitive,
                          substring ok). With no name, the receiver is
                          used only if exactly one is found.
                          --timeout bounds both the browse and the
                          connection probe (default 5, max 60).
";

/// Default browse length for `discover`.
const DEFAULT_TIMEOUT_SECS: u64 = 5;
const MAX_TIMEOUT_SECS: u64 = 60;

fn parse_timeout(args: &[String]) -> Result<Duration, String> {
    let mut secs = DEFAULT_TIMEOUT_SECS;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let value = if arg == "--timeout" {
            i += 1;
            Some(
                args.get(i)
                    .ok_or("--timeout needs a value in seconds")?
                    .clone(),
            )
        } else if let Some(v) = arg.strip_prefix("--timeout=") {
            Some(v.to_string())
        } else {
            None
        };
        if let Some(v) = value {
            secs = v
                .parse::<u64>()
                .map_err(|_| format!("invalid --timeout value: {v:?}"))?;
            if secs == 0 || secs > MAX_TIMEOUT_SECS {
                return Err(format!(
                    "--timeout must be between 1 and {MAX_TIMEOUT_SECS} seconds"
                ));
            }
        } else {
            return Err(format!("unknown discover option: {arg}"));
        }
        i += 1;
    }
    Ok(Duration::from_secs(secs))
}

/// One receiver as printed by `discover`: name, model, features and
/// address/port up front, versions and pair/group hints after.
fn format_receiver(r: &Receiver) -> String {
    let mut out = format!(
        "{} — {} at {}:{}",
        r.name,
        r.model.as_deref().unwrap_or("unknown model"),
        r.host,
        r.port
    );
    out.push_str(&format!("\n    features: {}", r.features));
    if let Some(v) = &r.source_version {
        out.push_str(&format!("\n    srcvers: {v}"));
    }
    if let Some(v) = &r.os_version {
        out.push_str(&format!("\n    osvers: {v}"));
    }
    if r.is_homepod() {
        out.push_str("\n    HomePod: yes");
    }
    if r.is_stereo_pair_member {
        out.push_str("\n    stereo pair member: yes");
    }
    out
}

fn discover(args: &[String]) -> ExitCode {
    let timeout = match parse_timeout(args) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("discover: {e}\n\n{HELP}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "Browsing _airplay._tcp.local. and _raop._tcp.local. for {}s…",
        timeout.as_secs()
    );
    match browse_receivers(timeout) {
        Ok(receivers) if receivers.is_empty() => {
            println!(
                "No AirPlay receivers found in {}s. Make sure this computer is on \
                 the same LAN as the speakers.",
                timeout.as_secs()
            );
            ExitCode::SUCCESS
        }
        Ok(receivers) => {
            println!("Found {} AirPlay receiver(s):", receivers.len());
            for (i, r) in receivers.iter().enumerate() {
                println!("{}. {}", i + 1, format_receiver(r));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PairArgs {
    target: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    timeout: Duration,
}

fn parse_pair_args(args: &[String]) -> Result<PairArgs, String> {
    let mut out = PairArgs {
        target: None,
        host: None,
        port: None,
        timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        // `--flag value` and `--flag=value` forms for the valued flags.
        let (flag, inline_value) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let take_value = |i: &mut usize| -> Result<String, String> {
            if let Some(v) = &inline_value {
                return Ok(v.clone());
            }
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--host" => out.host = Some(take_value(&mut i)?),
            "--port" => {
                let v = take_value(&mut i)?;
                out.port = Some(
                    v.parse::<u16>()
                        .map_err(|_| format!("invalid --port value: {v:?}"))?,
                );
            }
            "--timeout" => {
                let v = take_value(&mut i)?;
                let secs = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout value: {v:?}"))?;
                if secs == 0 || secs > MAX_TIMEOUT_SECS {
                    return Err(format!(
                        "--timeout must be between 1 and {MAX_TIMEOUT_SECS} seconds"
                    ));
                }
                out.timeout = Duration::from_secs(secs);
            }
            _ if flag.starts_with("--") => return Err(format!("unknown pair option: {arg}")),
            _ => {
                if out.target.is_some() {
                    return Err(format!("unexpected extra argument: {arg}"));
                }
                out.target = Some(arg.clone());
            }
        }
        i += 1;
    }
    Ok(out)
}

/// Pick the receiver a `pair` attempt targets: an explicit name
/// (case-insensitive, substring ok), or the only receiver found.
fn pick_receiver<'a>(receivers: &'a [Receiver], target: Option<&str>) -> Result<&'a Receiver, String> {
    match target {
        Some(name) => receivers
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .or_else(|| {
                receivers
                    .iter()
                    .find(|r| r.name.to_ascii_lowercase().contains(&name.to_ascii_lowercase()))
            })
            .ok_or_else(|| format!("no discovered receiver matches {name:?}")),
        None if receivers.len() == 1 => Ok(&receivers[0]),
        None => Err("more than one receiver found — name the one to pair with".to_string()),
    }
}

fn pair(args: &[String]) -> ExitCode {
    let opts = match parse_pair_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("pair: {e}\n\n{HELP}");
            return ExitCode::FAILURE;
        }
    };

    let receiver = if let Some(host) = &opts.host {
        Receiver::from_txt("custom target", host.clone(), opts.port.unwrap_or(7000), &HashMap::new())
    } else {
        println!("Discovering receivers for {}s…", opts.timeout.as_secs());
        let found = match browse_receivers(opts.timeout) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        };
        if found.is_empty() {
            println!(
                "No AirPlay receivers found in {}s — nothing to pair with. \
                 Make sure this computer is on the same LAN as the speakers.",
                opts.timeout.as_secs()
            );
            return ExitCode::FAILURE;
        }
        match pick_receiver(&found, opts.target.as_deref()) {
            Ok(r) => r.clone(),
            Err(e) => {
                eprintln!("pair: {e}");
                for r in &found {
                    eprintln!("  found: {}", format_receiver(r));
                }
                return ExitCode::FAILURE;
            }
        }
    };

    println!("Pairing (transient) with {}…", receiver.describe());
    if receiver.features.has_any() {
        println!(
            "    transient pairing hint from TXT features: {}",
            receiver.features.transient_pairing_hint()
        );
    }
    let mut session = PairSession::new(receiver, PairingMode::Transient);
    let mut transport = TcpProbeTransport::new(opts.timeout);
    loop {
        let step = match session.pending_step() {
            Some(s) => s,
            None => break,
        };
        match session.advance(&mut transport) {
            Ok(SessionState::PairedIdle) => {
                println!("  {step:?}: ok");
                break;
            }
            Ok(_) => println!("  {step:?}: ok"),
            Err(e) => {
                eprintln!("  {step:?}: FAILED — {e}");
                eprintln!(
                    "Pairing did not complete. This is the Step 2 scaffold boundary \
                     (see docs/PAIRING.md), not a paired session."
                );
                return ExitCode::FAILURE;
            }
        }
    }
    if let Some(db) = session.volume_db() {
        println!("Paired and idle. Receiver volume: {db:.1} dB");
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = args.first().map(String::as_str).unwrap_or("help");
    match arg {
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
            println!("capture: system mix, {:?}", audio_capture::AudioFormat::AIRPLAY_REALTIME);
            ExitCode::SUCCESS
        }
        "discover" => discover(&args[1..]),
        "pair" => pair(&args[1..]),
        other => {
            eprintln!("unknown command: {other}\n\n{HELP}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn timeout_defaults_and_parses() {
        assert_eq!(parse_timeout(&[]).unwrap(), Duration::from_secs(5));
        assert_eq!(
            parse_timeout(&["--timeout".into(), "10".into()]).unwrap(),
            Duration::from_secs(10)
        );
        assert_eq!(
            parse_timeout(&["--timeout=3".into()]).unwrap(),
            Duration::from_secs(3)
        );
        assert!(parse_timeout(&["--timeout".into()]).is_err());
        assert!(parse_timeout(&["--timeout".into(), "0".into()]).is_err());
        assert!(parse_timeout(&["--timeout".into(), "61".into()]).is_err());
        assert!(parse_timeout(&["--bogus".into()]).is_err());
    }

    #[test]
    fn pair_args_parse_target_host_port_timeout() {
        let p = parse_pair_args(&[]).unwrap();
        assert_eq!(p.target, None);
        assert_eq!(p.timeout, Duration::from_secs(5));

        let p = parse_pair_args(&[
            "Desk Right".into(),
            "--host".into(),
            "192.168.1.50".into(),
            "--port=7001".into(),
            "--timeout".into(),
            "9".into(),
        ])
        .unwrap();
        assert_eq!(p.target.as_deref(), Some("Desk Right"));
        assert_eq!(p.host.as_deref(), Some("192.168.1.50"));
        assert_eq!(p.port, Some(7001));
        assert_eq!(p.timeout, Duration::from_secs(9));

        assert!(parse_pair_args(&["--port".into(), "nope".into()]).is_err());
        assert!(parse_pair_args(&["--timeout".into(), "0".into()]).is_err());
        assert!(parse_pair_args(&["--bogus".into()]).is_err());
        assert!(parse_pair_args(&["a".into(), "b".into()]).is_err());
        assert!(parse_pair_args(&["--host".into()]).is_err());
    }

    #[test]
    fn pick_receiver_matches_name_or_single() {
        let a = Receiver::from_txt("Desk Right", "192.168.1.50", 7000, &HashMap::new());
        let b = Receiver::from_txt("Kitchen", "192.168.1.60", 7000, &HashMap::new());
        let both = vec![a.clone(), b];
        assert_eq!(pick_receiver(&both, Some("desk right")).unwrap().name, "Desk Right");
        assert_eq!(pick_receiver(&both, Some("kit")).unwrap().name, "Kitchen");
        assert!(pick_receiver(&both, Some("Nope")).is_err());
        assert!(pick_receiver(&both, None).is_err());
        assert_eq!(pick_receiver(&[a], None).unwrap().name, "Desk Right");
    }

    #[test]
    fn format_receiver_shows_name_model_features_address() {
        let mut txt = HashMap::new();
        txt.insert("model".to_string(), "AudioAccessory6,1".to_string());
        txt.insert(
            "features".to_string(),
            "0x4A7FDFD5,0xBC354BD0".to_string(),
        );
        let r = Receiver::from_txt("Desk Right", "192.168.1.50", 7000, &txt);
        let out = format_receiver(&r);
        assert!(out.contains("Desk Right"));
        assert!(out.contains("AudioAccessory6,1"));
        assert!(out.contains("0x4A7FDFD5,0xBC354BD0"));
        assert!(out.contains("192.168.1.50:7000"));
        assert!(out.contains("HomePod: yes"));
    }
}
