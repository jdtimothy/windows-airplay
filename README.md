# windows-airplay

Send **all of a Windows PC's system audio** to AirPlay speakers (HomePods first)
— a from-scratch replacement for Airfoil for Windows (retired by Rogue Amoeba
on Dec 23, 2019) and TuneBlade (AirPlay 1 era, dated Windows support).

Status: **repo + researched scaffold (v0.0.1), discovery implemented,
pairing scaffolded**. Nothing streams yet. The crates below compile
and are unit-tested; **Step 1 (Discovery) is code-complete** — the CLI
browses the LAN over mDNS and lists AirPlay receivers (see "Next 3
build steps"). Its hardware exit test (both desk HomePods showing up)
is still pending a run on Joshua's Windows PC on his LAN.
**Step 2 (Pairing) is scaffold-complete, hardware exit test pending**:
the client evaluation is done (`docs/PAIRING.md` — the licence-clean
`jburnhams/airplay2-rs` line is the integration target; the original
`airplay2-rs` line and `cidermill-airplay` are GPL and disqualified as
dependencies), and the pairing/session state machine plus the CLI
`pair` command are built and tested. No HAP pairing is performed yet.

## What v1 is

- **System-wide audio first.** WASAPI loopback captures the whole system mix —
  browser, Spotify app, games, system sounds — not per-app audio, and not
  music-only playback from one app.
- **Target hardware:** Windows 11 + HomePod (gen 2) / HomePod mini, on the
  same LAN. HomePod OS 27 behaviour is in scope (see Caveats).
- **Scope, and only this scope, for v1:**
  system audio capture → AirPlay speaker selection → volume control,
  all from the tray popup (below).

Out of scope for v1: per-app capture, multi-room grouping, video sync,
receivers (playing *to* the PC), screen mirroring, Apple TV video.

## UX spec — a tray app, not a window app

The app lives in the **Windows system tray / taskbar**. There is no main
window to manage.

- Clicking the tray icon opens a **small popup / flyout anchored by the
  taskbar**, next to the tray.
- The popup holds exactly the v1 controls:
  - **Speaker list** — every AirPlay receiver found on the LAN, with the
    selected speaker(s) marked. V1 sends to the selected speaker; a stereo
    pair set up in the Home app appears and is treated as one speaker.
  - **Connect / Disconnect** (the play/pause action for a live stream —
    system audio has no track to pause, so this starts/stops sending).
  - **Volume slider** for the selected speaker.
- Closing the popup (click away / Esc) returns the app to the tray; streaming
  continues in the background. Quit lives in the tray right-click menu.
- Settings, if any ever appear, go in the popup — not a separate window.

### Tray tradeoff: Tauri popup vs native WinUI/WPF flyout

Tauri 2 has a first-class tray API, so the whole app — engine *and* tray —
stays in one language (Rust). The popup is a small frameless, always-on-top
Tauri window that we position at the tray icon ourselves.

What that gives up versus a native WinUI 3 / WPF tray app:

- No true OS flyout semantics: light-dismiss, taskbar-edge anchoring, and
  DPI/multi-monitor corner cases are ours to handle in code, and they are a
  known fiddly area on Windows.
- The popup renders in WebView2 (present on Windows 11), not native XAML
  controls, so it will look *close to* native, not identical.

What it avoids: the pattern every working C# sender ends up in — a C#/WPF
shell embedding a Rust engine over FFI for HAP pairing, PTP timing and ALAC
(that is literally AirFlash's architecture). One language, one build, a
~few-MB binary. If the popup anchoring proves unacceptable on real hardware,
the engine crates do not change — only `apps/tray` would be replaced by a
WPF shell. That is why the engine is kept UI-free.

## Chosen stack

| Layer | Choice | Why |
|---|---|---|
| Language / engine | **Rust** (stable, MSVC toolchain on Windows) | Every currently-working Windows AirPlay 2 sender puts the protocol in Rust (see Research). Memory-safe, no runtime to ship. |
| UI / tray | **Tauri 2** (`tray-icon` feature) + plain HTML/TS popup | Native tray API, WebView2 is built into Windows 11, tiny binary, same language as the engine. |
| Audio capture | **WASAPI loopback via `cpal`** (later: raw WASAPI if `cpal` limits bite) | `cpal` opens a render endpoint as an input stream on Windows — the standard, driver-free way to tap the system mix. No virtual audio cable, no kernel driver. |
| Discovery | **`mdns-sd`** crate (`_airplay._tcp.local` / `_raop._tcp.local`) | Pure-Rust mDNS/DNS-SD; avoids depending on Apple's Bonjour service being installed. |
| AirPlay 2 protocol | **The `jburnhams/airplay2-rs` line** (package `airplay2`, MIT OR Apache-2.0, git-pinned when it lands in its own `airplay-session` crate) | Evaluated 2026-12-07 in `docs/PAIRING.md`: the original `lmcgartland/airplay2-rs` line and `cidermill-airplay` are both **GPL** and cannot be dependencies of this MIT repo. The chosen line is HomePod-unverified and needs a small feature fix to compile, so it is not a dependency yet. We do **not** write HAP/SRP/ChaCha/PTP from scratch if a usable crate exists. |
| Audio format | PCM 44.1 kHz / 16-bit / stereo → **ALAC**, encrypted RTP (realtime stream, type 96) | What HomePods expect for live system audio; buffered AAC (type 103) is for files, not a live mix. |
| Async | `tokio` (added when the protocol work starts) | The AirPlay client crates are tokio-based. |

### Alternatives considered (full notes in `docs/RESEARCH.md`)

- **C# / .NET + NAudio:** NAudio makes WASAPI loopback a few lines, and WPF
  gives a truly native tray flyout. But there is no mature managed AirPlay 2
  client library — WinStream (C#) ships classic RAOP with AirPlay 2 still
  experimental/gated, and AirFlash (C# UI) still writes its AirPlay 2, HAP,
  PTP and WASAPI layers in Rust. C# would add an FFI boundary without
  removing Rust. Rejected as the *primary* stack; kept as the fallback UI.
- **Python + pyatv:** pyatv (MIT, actively maintained, v0.18 in June 2026) is
  the best-documented AirPlay implementation there is, and its AirPlay 2
  streaming works against HomePod OS 27 in bridge projects. It is a
  file/stream source library, though — not a Windows system-audio product:
  shipping a Python runtime + a separate loopback capture process to get a
  tray app is the wrong shape. **Adopted as the protocol reference and test
  oracle** (pair with pyatv, compare our session against it), not the stack.
- **Node / TypeScript (`@sonn-audio/node-airplay`):** complete-looking
  AirPlay 2 sender (HAP, PTP, ALAC) with no native deps, but created in
  2026, single-vendor, unproven at scale — and still needs a native WASAPI
  capture addon. Not the foundation; worth watching.
- **Writing the protocol from scratch:** explicitly not the plan. AirPlay 2
  is undocumented and moves with HomePod OS releases (see the OS 27 breakage
  in Caveats). Standing on a maintained crate + pyatv's protocol docs is the
  only realistic route for a side project.

## AirPlay 2 caveats — read before promising anything

- **Pairing is the hard part.** HomePods require HAP pairing (SRP-6a,
  X25519/Ed25519, ChaCha20-Poly1305 encrypted control channel). *Transient*
  pairing (no PIN, no stored credentials) is what modern senders use for
  audio-only; persistent PIN pairing stores credentials and is only needed
  for features like MediaRemote/now-playing. V1 targets transient pairing.
- **Apple changes the rules under you.** HomePod OS 27 broke existing
  senders: the `gid` mDNS TXT value became compound (`uuid+uuid`), the
  timing protocol negotiation changed (PTP vs NTP at SETUP), and legacy
  RAOP (AirPlay 1) audio is reportedly no longer rendered at all. Budget
  for per-OS-version fixes; the scaffold's TXT parser already handles the
  compound-`gid` case.
- **Latency is seconds, not milliseconds.** AirPlay buffers aggressively.
  TuneBlade-era tools ran ~2–3 s behind; newer Rust senders report getting
  HomePod playback down to ~100 ms–1 s with careful PTP work, but treat
  anything under a second as a stretch goal. Fine for music and desktop
  audio; **not** suitable for gaming or lip-synced video in v1.
- **Stereo pairs:** a pair created in the Home app is one logical receiver —
  v1 sends to it as a single speaker. Creating pairs, or syncing two
  *separate* HomePods ourselves, is not in v1.
- **Multi-room sync** (several independent speakers in sample sync) needs
  full PTP grandmaster work per receiver. Out of v1 scope.
- **No FairPlay, no video.** URL playback / mirroring to Apple receivers
  needs FairPlay sender authentication, which open implementations do not
  have. Audio-only realtime streaming does not.
- **Unsigned binaries** trigger Windows SmartScreen warnings. Code signing
  is a release-time problem, noted so it is not a surprise.
- **Licences of prior art:** AirSend is GPL-2.0 and `cidermill-airplay` is
  GPL-3.0. This repo is MIT. We study their *approach* and public issue
  reports; we do not copy their code. Check the licence of any AirPlay
  crate before vendoring it, not after.

## Repo layout

```
crates/airplay-core/   Receiver model + mDNS TXT parsing (pure Rust, tested)
crates/audio-capture/  Capture trait, system-mix source, PCM chunk queue (tested)
crates/engine/         Stream state machine + speaker selection + volume (tested)
apps/cli/              `windows-airplay` CLI — today's runnable scaffold
apps/tray/             Tauri 2 tray app skeleton (Windows-only build, see its README)
docs/RESEARCH.md       Stack research and sources
docs/DESIGN.md         Tray-popup UX spec and engine/UI contract
```

## Build & run (today's scaffold)

Prereqs on Windows: Rust stable (MSVC) via rustup. Nothing else — the
scaffold crates have **zero external dependencies** so the first build
cannot fail on a dependency download.

```powershell
cargo build
cargo test
cargo run -p windows-airplay-cli -- --help
cargo run -p windows-airplay-cli -- status
cargo run -p windows-airplay-cli -- discover              # 5 s mDNS browse
cargo run -p windows-airplay-cli -- discover --timeout 10  # longer browse
cargo run -p windows-airplay-cli -- pair "Desk Right"     # Step 2 probe
cargo run -p windows-airplay-cli -- pair --host <homepod-ip>
```

Verified 2026-12-07 on Linux (Rust 1.100.1): `cargo test` — 30 unit tests
pass; the CLI builds and runs. `discover` ran its bounded 5 s browse and
exited cleanly with "No AirPlay receivers found" on the build machine's
network — expected there (it is not Joshua's home LAN, and no HomePods
were claimed). `pair` was verified against loopback only: an unreachable
port fails cleanly as `Unreachable`, and a reachable port walks the
session machine to PairSetup, where it stops with an explicit
not-wired error. **No pairing with a real receiver has happened.**
WASAPI and the tray app are Windows-only and are *not* exercised by
that build.

## Next 3 build steps, in order

1. **Discovery — code done, hardware exit test pending.** `mdns-sd`
   browsing for `_airplay._tcp.local` (plus `_raop._tcp.local`, merged
   so each physical receiver lists once, `_airplay` entry winning) is
   wired into `airplay-core` behind its `discovery` feature; real TXT
   records feed through the scaffold's parser, and the CLI `discover`
   command lists receivers with name, model, features and address:port.
   `mdns-sd` is Apache-2.0 OR MIT (licence checked before adding; its
   transitive deps are all MIT/Apache-2.0/BSD-3-Clause). Exit test —
   both desk HomePods show up with model + features — can only run on
   Joshua's Windows PC on his LAN, and is **pending his run**:
   `cargo run -p windows-airplay-cli -- discover`.
2. **Pairing — evaluation + scaffold done, hardware exit test
   pending.** The evaluation (`docs/PAIRING.md`, 2026-12-07) chose the
   licence-clean `jburnhams/airplay2-rs` line as the integration
   target (the original `airplay2-rs` line and `cidermill-airplay`
   are GPL — reference only), to land pinned in its own
   `airplay-session` crate; pyatv remains the oracle when (not if) it
   stalls. Built now, with no new dependencies: the pairing/session
   state machine, step plan, RTSP volume parser and TCP reachability
   transport in `airplay-core::session`, and the CLI `pair` command
   (`pair "<name>"` after discovery, or `pair --host <ip>`). Exit
   test — a paired, idle session that survives 60 s and reports the
   receiver's volume — **cannot be run without a HomePod on the LAN
   and is pending Joshua's hardware run**; `pair` today proves
   reachability and stops explicitly at HAP pair-setup.
3. **Audio capture / stream** — `cpal` WASAPI loopback (system mix) →
   44.1 kHz/16-bit/stereo frames of 352 samples → ALAC → encrypted RTP to
   the paired speaker, with the engine's volume mapping applied. Then wire
   the tray popup's connect + volume controls to it. Exit test: desktop
   audio audible on a HomePod, volume slider works, disconnect is clean.
