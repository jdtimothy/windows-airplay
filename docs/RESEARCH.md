# Research — Windows → AirPlay 2, December 2026

Question: what stack gives a Windows 11 app the best chance of capturing
system audio and streaming it to a HomePod (gen 2) over AirPlay 2?

## The landscape

Airfoil for Windows was retired Dec 23, 2019 (Rogue Amoeba: no longer
developed or sold). TuneBlade is AirPlay 1, lists Windows support only
through Windows 10, and legacy RAOP audio is reportedly not rendered at all
by HomePod OS 27 — so a new tool must be a real AirPlay 2 sender:
HAP pairing, encrypted RTSP, PTP timing, ALAC over encrypted RTP.

## Working Windows senders (study the approach, not the code)

- **AirSend** (github.com/Pabldi08/AirSend, GPL-2.0, pre-alpha) — Rust +
  Tauri 2. WASAPI loopback capture, ALAC, encrypted RTP, HAP pairing with
  pair-setup. Tested by its author on HomePod gen 2 + Windows 11. Built on
  a fork of the `airplay2-rs` crates (discovery / client / timing / audio).
  Its public issue tracker is a goldmine of OS-27 breakage reports (below).
- **AirFlash** (github.com/Ding-Kyoma/AirFlash) — C# / .NET 10 / WPF for UI,
  tray, settings and discovery, **Rust for WASAPI capture, AirPlay 2
  sessions, HAP, PTP, RTP and transport**. Supports HomePod OS 27 and
  existing stereo pairs. This split is the strongest evidence in the whole
  survey: even the "C# app" is a Rust protocol engine with a C# shell.
- **HomePod Cast** (iakacer/windows-airplay-homepod, GPL-2.0) — Windows
  10/11 tray sender, WASAPI → AirPlay 2. Same shape, smaller project.
- **WinStream** (Bananz0/WinStream) — C# / WinUI 3 / .NET 8 tray app,
  WASAPI loopback, classic RAOP in production; its AirPlay 2 path is
  explicitly "experimental gate, media path not production-ready". Shows
  exactly where a pure-C# effort stalls: the AirPlay 2 half.

## Libraries

| Candidate | What it is | Verdict |
|---|---|---|
| `airplay2-rs` (several forks; lmcgartland / jburnhams line, plus the fork AirSend vendors) | Rust AirPlay 2 audio transmitter: mDNS discovery, RAOP/RTSP pairing, ALAC encoding, buffered + realtime streaming, PTP multi-room timing | **Evaluated 2026-12-07 — see `docs/PAIRING.md`.** The lmcgartland line is **GPL-3.0-or-later** (disqualified as a dependency); the jburnhams line is MIT OR Apache-2.0 and is the chosen integration target, pinned, when it lands. |
| `cidermill-airplay` 0.5.0 (crates.io, Dec 2026; 0.3.1 in the first survey) | Sans-io Rust AirPlay core: RTSP codec, HAP (SRP-6a, X25519, Ed25519), ChaCha20-Poly1305 framing, NTP timing, TLV8, AirPlay 2 packetisation, sender + receiver, fuzzed, written for a Windows app | Reference design only (sans-io = testable). **GPL-3.0** — cannot be vendored or depended on by this MIT repo; use as documentation of the wire format. |
| `shairplay` (Rust crate) | Pure-Rust AirPlay **receiver** (AP1 production, AP2 buffered audio) | Wrong direction (we send), useful for a local test receiver. |
| `philippe44/libraop` (C) | Cross-platform RAOP client/server, Windows x86 builds, NTP sync, ALAC | AirPlay 1/RAOP heart; OS 27 HomePods reportedly ignore RAOP audio. Not a base for an OS-27 sender. |
| pyatv 0.18 (Python, MIT, June 2026) | The reference AirPlay/RAOP implementation: discovery, HAP pairing, AirPlay 2 streaming; bridge projects stream to HomePod OS 27 with it daily | **Protocol reference + test oracle.** Not the product stack (Python runtime, file-oriented streaming, no Windows loopback story). |
| `@sonn-audio/node-airplay` (TypeScript, Apache-2.0, created Aug 2026) | Node AirPlay 1+2 sender/receiver, no native deps: HAP, SRP-6a, PTP grandmaster, ALAC, RTP retransmits; transient pairing | Interesting, too new/single-vendor to found a project on; also still needs a native WASAPI addon. Watch it. |
| NAudio 3 (.NET) | Excellent WASAPI (incl. loopback), Media Foundation, AOT-friendly core | Solves capture in C# trivially — and nothing else. No AirPlay 2 client. Capture was never the hard part. |
| `cpal` (Rust) | Cross-platform audio I/O; on Windows, building an *input* stream on a *render* endpoint gives WASAPI loopback | **Capture choice.** Well-trodden (multiple production Rust apps use exactly this for system audio). |
| `mdns-sd` (Rust) | Pure-Rust mDNS/DNS-SD browse/register | **Discovery choice.** No Bonjour service dependency. |

## Lessons from AirSend's OS 27 issue reports (Oct 2026)

Real breakage a working sender hit on HomePod OS 27, all worth designing for:

1. `gid` TXT record became compound (`uuid+uuid`) → naive UUID parse killed
   Connect before any network traffic. *Our scaffold's parser takes the
   first UUID before `+`, with a regression test.*
2. SETUP phase timing: the receiver stopped answering under NTP timing;
   switching the stream config to **PTP (master / BMCA-yield)** fixed it.
   Timing protocol must be negotiated from what the receiver *does*, and
   be switchable.
3. PTP slave clock-offset computation had an inverted sign and never
   converged; fixed by estimating offset from Sync/Follow_Up pairs and
   keeping the least-delayed sample in a window.
4. Small receiver buffers (< ~1 s) silently produced no audio on OS 27
   until the above were fixed; 100 ms latency was then achievable.

Takeaway: the protocol layer will need hardware-in-the-loop debugging
against Joshua's actual HomePods. Favour crates whose code we can patch,
and keep pyatv around as a known-good oracle for packet-level comparison.

## Decision

**Rust engine + Tauri 2 tray app**, `cpal` capture, `mdns-sd` discovery,
`airplay2-rs` evaluated first for the session layer. Rationale in the
README. The C# fallback, if ever needed, is UI-only — the engine crates
are deliberately UI-free so a WPF shell could replace `apps/tray` without
touching them.
