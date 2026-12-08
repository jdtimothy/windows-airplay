# AGENTS.md — working in this repo

## What this is

Windows system-audio → AirPlay 2 (HomePod) sender. Rust engine + Tauri 2
tray app. Read `README.md` for the product spec and `docs/RESEARCH.md`
before touching the protocol layer — the stack choices are deliberate.

## Hard rules

- **No copied code from GPL prior art.** AirSend (GPL-2.0) and
  `cidermill-airplay` (GPL-3.0) are approach references only. This repo is
  MIT. Check a crate's licence *before* adding it as a dependency.
- **Engine crates stay UI-free and Windows-free where possible.**
  `airplay-core` and `engine` are pure Rust with unit tests that run on any
  OS. Platform code goes behind `#[cfg(windows)]` in `audio-capture`.
- **No secrets, ever.** Pairing credentials (when they exist) live in the
  Windows Credential Manager / a per-user data file excluded by
  `.gitignore` — never in the repo.
- AirPlay is undocumented and changes with HomePod OS releases. Any
  protocol behaviour claim in code comments needs a source: a crate, pyatv's
  docs, or a hardware test note with date + receiver firmware.

## Build & test

Dependencies are deliberate and few:

- `crates/airplay-core`, `crates/engine` — **zero dependencies**, pure Rust.
- `crates/discovery` — `mdns-sd` only.
- `crates/audio-capture` — `cpal` on `cfg(windows)` only; the trait, the
  PCM contract and the re-chunker are dependency-free.

```powershell
cargo build
cargo test                            # unit tests, all crates
cargo run -p windows-airplay-cli -- discover --timeout 5
cargo run -p windows-airplay-cli -- capture --seconds 5
```

Don't grow the engine crates' dependency list: `airplay-core` and `engine`
must keep building and testing on Linux/macOS too.

On Windows, for the real app (later milestones):

```powershell
# prereqs: Rust MSVC toolchain, Node LTS, WebView2 (in Windows 11)
cd apps\tray
npm install
npm run tauri dev    # tray app in dev mode
npm run tauri build  # NSIS/MSI installer under src-tauri\target\release\bundle
```

`apps/tray` is **excluded from the root Cargo workspace** on purpose: the
Tauri dependency tree must not break the engine crates' zero-dep build.

## Conventions

- Commit identity: `Joshua Timothy <19790363+jdtimothy@users.noreply.github.com>`.
- Small commits, one concern each. Protocol experiments go on a branch
  named `exp/<topic>` and only merge with a hardware-test note in the PR
  description (receiver model + HomePod OS version + what was heard).
- Keep `cargo test` green on non-Windows machines too — that is the point
  of the pure-Rust core.
