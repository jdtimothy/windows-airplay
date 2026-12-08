//! windows-airplay CLI — the scaffold's runnable front-end.
//!
//! `discover` runs a real, bounded mDNS browse (milestone 1, see
//! README "Next 3 build steps") and lists the AirPlay receivers it
//! finds; the other commands exercise the engine's state machine.

use airplay_core::discovery::browse_receivers;
use airplay_core::Receiver;
use engine::Engine;
use std::process::ExitCode;
use std::time::Duration;

const HELP: &str = "\
windows-airplay — system audio to AirPlay speakers (scaffold)

USAGE:
    windows-airplay <command> [options]

COMMANDS:
    discover    List AirPlay receivers on the LAN (mDNS browse)
    status      Print engine state
    version     Print version
    help        This text

DISCOVER OPTIONS:
    --timeout <seconds>   How long to browse (default 5, max 60)
                          May also be written --timeout=<seconds>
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
