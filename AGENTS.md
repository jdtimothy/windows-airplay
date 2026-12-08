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

Workspace crates (the only external dependency so far is `mdns-sd`,
behind `airplay-core`'s `discovery` feature, enabled by the CLI;
`airplay-core` without that feature stays dependency-free):

```powershell
cargo build          # workspace: airplay-core, audio-capture, engine, cli
cargo test           # unit tests, all crates
cargo run -p windows-airplay-cli -- --help
cargo run -p windows-airplay-cli -- discover   # bounded (5 s) mDNS browse
```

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
