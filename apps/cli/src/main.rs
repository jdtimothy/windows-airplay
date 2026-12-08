//! windows-airplay CLI — the scaffold's runnable front-end.
//!
//! Today it proves the workspace builds and exercises the engine's
//! state machine. `discover` is where the `mdns-sd` browse lands in
//! milestone 1 (see README, "Next 3 build steps").

use engine::Engine;
use std::process::ExitCode;

const HELP: &str = "\
windows-airplay — system audio to AirPlay speakers (scaffold)

USAGE:
    windows-airplay <command>

COMMANDS:
    discover    List AirPlay receivers on the LAN (milestone 1: not wired yet)
    status      Print engine state
    version     Print version
    help        This text
";

fn main() -> ExitCode {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "help".into());
    match arg.as_str() {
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
        "discover" => {
            println!(
                "discovery is milestone 1: mdns-sd browse of _airplay._tcp.local \
                 feeding airplay-core's TXT parser (which already handles \
                 HomePod OS 27 records). Nothing on your LAN was queried."
            );
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("unknown command: {other}\n\n{HELP}");
            ExitCode::FAILURE
        }
    }
}
