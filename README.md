# windows-airplay

Send **all of a Windows PC's system audio** to AirPlay speakers (HomePods first)
— a from-scratch replacement for Airfoil for Windows (retired by Rogue Amoeba
on Dec 23, 2019) and TuneBlade (AirPlay 1 era, dated Windows support).

Status: **it works — system audio plays on a HomePod (v0.1.0)**.
`windows-airplay discover` lists the receivers on the LAN and
`windows-airplay capture` taps the system mix through WASAPI loopback and
prints real levels. `windows-airplay pair --to <speaker>` completes HAP transient pair-setup
and derives the AirPlay 2 control keys. `windows-airplay play --to <speaker>` speaks RAOP
(AirPlay 1) to legacy receivers, but HomePod OS 27 refuses AirPlay 1 —
verified — so sending audio to a HomePod still needs the AirPlay 2 session:
HAP transient pairing, encrypted RTSP, SETUP with PTP timing, then ALAC or
AAC-ELD in encrypted RTP.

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
| AirPlay 2 protocol | **`airplay2-rs` family of crates, evaluated first** (discovery / client / timing / audio), falling back to a sans-io core such as `cidermill-airplay` if the first path stalls | See `docs/RESEARCH.md`. We do **not** write HAP/SRP/ChaCha/PTP from scratch if a usable crate exists. |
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
  RAOP (AirPlay 1) audio is no longer rendered. The RAOP claim is now
  verified, not anecdotal (2026-12-08, Kitchen, `AudioAccessory5,1`,
  tvOS 27.2.1): the receiver answers `ANNOUNCE` with `200 OK`, then never
  answers a UDP `SETUP` (20 s stall, two transport variants) and returns
  `456 Header Field Not Valid` for `RTP/AVP/TCP;interleaved`. pyatv can
  still play to the same speaker, and its log shows why — it selects
  `AirPlayMajorVersion.AirPlayV2` and uses the HAP-encrypted stream, so
  AirPlay 2 is the only working transport on this firmware. Budget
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
crates/airplay-core/   Receiver model + mDNS TXT parsing, group/pair marking (pure Rust, tested)
crates/audio-capture/  Capture trait, WASAPI loopback (Windows), 48k→44.1k re-chunker (tested)
crates/discovery/      mDNS browse of _airplay._tcp.local via `mdns-sd` → Receiver list
crates/hap/            HAP transient pair-setup: TLV8, SRP-6a (3072/SHA-512), stream keys
crates/raop/           AirPlay 1 sender: RAOP browse, RTSP, L16 PCM over RTP (legacy receivers)
crates/engine/         Stream state machine + speaker selection + volume (tested)
apps/cli/              `windows-airplay` CLI — discover / capture / status
apps/tray/             Tauri 2 tray app: speaker list, connect/disconnect, volume
docs/RESEARCH.md       Stack research and sources
docs/DESIGN.md         Tray-popup UX spec and engine/UI contract
```

## Build & run

Prereqs on Windows: Rust stable (MSVC) via rustup. Dependencies are pulled
by cargo (`mdns-sd` for discovery; `cpal` on Windows only, for WASAPI
loopback); `airplay-core` and `engine` stay dependency-free.

```powershell
cargo build
cargo test
cargo run -p windows-airplay-cli -- discover --timeout 5   # receivers on the LAN
cargo run -p windows-airplay-cli -- capture --seconds 5    # WASAPI loopback levels
cargo run -p windows-airplay-cli -- status
```

Verified 2026-12-08 on Windows 11 ARM64 (Rust 1.100.1, Snapdragon X2 Elite):
`cargo test` — 22 unit tests pass; `discover` listed 7 receivers (5 HomePods
incl. one stereo pair, 2 Apple TVs) on the LAN; `capture` pulled 498 chunks
(3.97 s of 44.1 kHz stereo) from the Aqstic speakers in a 4 s window with a
real level during playback and digital silence when idle. The AirPlay 2
session itself is still unimplemented, so nothing is sent to a receiver yet.

## Tray app

`apps/tray` is wired to the same crates the CLI uses: `speakers()` browses and
fills the engine's list, `connect(name)` pairs, runs the encrypted SETUP and
starts a background thread that streams the system mix, `disconnect()` stops
it, and `set_volume(pct)` reaches the live session (the receiver refuses volume
changes without one). The popup polls `status()` once a second.

```powershell
cd apps	ray
npm install
npm run tauri dev            # tray icon + popup, debug build
npx tauri build --no-bundle  # release binary only (no installer)
```

The tray icon is generated (a blue speaker glyph) under `src-tauri/icons`.

## Next 3 build steps, in order

1. ~~**Discovery**~~ — **done** (2026-12-08): `crates/discovery` browses
   `_airplay._tcp.local`, the TXT parser handles HomePod OS 27's compound
   `gid` (`uuid+0+uuid`), and pair membership is derived from a shared
   `gid` rather than `pi`/`psi` (which every receiver advertises). Exit
   test met: HomePods listed with model, `srcvers`, `osvers`, features.
   Two things to know: HomePods answer mDNS lazily, so a 4 s window can
   miss a receiver that a 6–10 s window finds; and a pair is only marked
   when *both* halves answer in the same window (a long-lived browser in
   the tray app will normally see both).
2. **Pairing** — HAP transient pair-setup **works** (2026-12-08, Kitchen,
   `AudioAccessory5,1`, tvOS 27.2.1): `windows-airplay pair --to Kitchen`
   completes M1→M4 in ~0.8 s and derives the 32-byte control read/write
   keys. `crates/hap` implements TLV8, keep-alive HTTP on :7000, and SRP-6a
   on the RFC 5054 3072-bit group with SHA-512.
   The **encrypted control channel also works** (same check): the socket is
   upgraded in place to HAP framing (ChaCha20-Poly1305, 1024-byte frames,
   4-zero-byte + 8-byte-LE-counter nonce, AAD = frame length) and
   `GET /info` over it returns `200` + a 1995-byte binary plist from the
   receiver.
   **RTSP `SETUP` also works** (new `crates/airplay2`): the base plist, the
   `streams` plist with `audioFormat 0x800`, `ct: 1` (raw PCM), `spf 352`,
   `sr 44100` and a random `shk`, then `RECORD` + `/flush`. The reply's
   `dataPort` is where audio goes.
   Audio path: 352-frame PCM packets (16-bit little-endian) in RTP
   (`0xE0` first, then `0x60`) with ChaCha20-Poly1305 over each payload,
   AAD = the header's timestamp+ssrc, the 8-byte nonce appended, plus RTCP
   sync packets once a second on the receiver's control port and
   retransmission replies from a 512-packet backlog.
   Verified on hardware: SETUP returns a data port, packets stream at
   125/s with real levels, and the HomePod *does* play them — the first
   audible test produced **loud static, not a tone**, which is the classic
   wrong-sample-format symptom. Cause and fix: AirPlay's PCM is
   **big-endian L16** (pyatv's `_to_audio_samples` byteswaps on
   little-endian hosts for exactly this reason); we were sending native
   little-endian. Big-endian is now the default, with `WA_PCM_LE=1` kept for
   debugging.
   The event channel is opt-in (`WA_EVENT=1`): on this firmware the second
   pair-setup stalls ~15 s before AUDIO SETUP, which is unusable, and we do
   not consume events yet. A `/feedback` keep-alive runs every 2 s.
   *(Probed 2026-12-08: `GET /info` on port 7000 answers 200 +
   `application/x-apple-binary-plist` when the request carries a
   `User-Agent: AirPlay/<srcvers>` and `X-Apple-Device-ID`; it 403s
   without them, and `OPTIONS /` also 403s unpaired. AirPlay 1 is not an
   escape hatch: `SETUP` is refused, see the OS 27 caveat above.)*
3. **Audio capture / stream** — WASAPI loopback capture landed
   (2026-12-08, `--seconds` readout above); what is left is ALAC encoding
   + encrypted RTP to the paired speaker, then wiring the tray popup's
   connect + volume controls. Exit test: desktop audio audible on a
   HomePod, volume slider works, disconnect is clean.

