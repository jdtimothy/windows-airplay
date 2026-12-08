# Pairing evaluation — Step 2 (Pairing), December 2026

Question: which Rust AirPlay 2 client path should carry v1's transient
HAP pairing, pair-verify, encrypted RTSP session and SETUP (PTP), and
how far can it be trusted today?

All licence / activity checks below were done **2026-12-07** against
crates.io, the GitHub API, and the crates' own manifests. Licence is
checked *before* any dependency is added (repo rule, see `AGENTS.md`):
this repo is MIT, so only MIT / Apache-2.0 / BSD deps qualify.

## Candidates

| Candidate | Licence (checked 2026-12-07) | Status / activity | Pairing + session API | Verdict |
|---|---|---|---|---|
| `lmcgartland/airplay2-rs` (the original `airplay2-rs` line; the fork AirSend vendors) | **GPL-3.0-or-later** — its workspace `Cargo.toml` sets `license = "GPL-3.0-or-later"` for every crate (`airplay-client`, `airplay-pairing`, `airplay-rtsp`, `airplay-timing`, `airplay-audio`, …) | Active (pushed 2026-11-15, ~123 stars) | Full surface on paper: HAP pair-setup, encrypted RTSP, PTP timing, ALAC; proven against HomePods only via GPL apps (AirSend) | **Disqualified as a dependency.** GPL-3.0 code cannot be linked into this MIT repo. Approach reference only, like AirSend itself. This corrects the Dec 2026 research note, which had not yet checked this line's licence. |
| `jburnhams/airplay2-rs` (package `airplay2` 0.1.0) | **MIT OR Apache-2.0** (manifest + `LICENSE-MIT`/`LICENSE-APACHE`) | Active (HEAD `32e0ef0e`, 2026-12-02; ~4 stars). **Not published on crates.io** — crates.io has no `airplay2` crate; git dependency only | `AirPlayClient::connect(&AirPlayDevice)`, `UnifiedAirPlayClient::connect`, `protocol::pairing::{PairSetup (transient mode), TransientPairing, pair-verify}`, encrypted RTSP, PTP (`protocol::ptp`), SETUP, `volume()` / `set_volume()` via GET/SET_PARAMETER | **Chosen path — with conditions, see below.** Only licence-clean sender implementation found. Not yet a dependency of this repo (see "Why not a dependency yet"). |
| `cidermill-airplay` (crates.io, now **0.5.0**, 2026-12-07; was 0.3.1 in the first survey) | **GPL-3.0-or-later** (crates.io) | Active | Best-shaped API of all: sans-io `PairSetup` (PIN + transient), `PairVerify`, `SessionKeys`/`EncryptedTransport`, `SenderSession` state machine | **Reference only.** GPL — cannot be vendored or depended on. Still the best public documentation of the wire format and of what a testable pairing state machine looks like; our `session` module's step order mirrors the *protocol*, not its code. |
| `shairplay` 0.13.0 (crates.io) | LGPL-3.0-or-later | Active | Is a **receiver** (server) library; AP2 pairing code is the accessory side | Wrong direction and licence-encumbered. Not a sender base. |
| pyatv 0.18 (Python) | MIT | Active | Complete, best-documented HAP pairing + AirPlay 2 streaming; streams to HomePod OS 27 in bridge projects | **Oracle only** (unchanged from RESEARCH.md): pair / probe with pyatv on the same LAN to prove a receiver accepts transient pairing before blaming our code. Not the product stack. |

## Compile probe of the chosen path (2026-12-07, this machine)

A throwaway crate depending on `jburnhams/airplay2-rs` at git HEAD
(`32e0ef0e80b2621b475bd5f51e0d38a72718b8ed`) was built with the current
stable toolchain:

1. **As-is, it does not compile.** Its `raop` feature pulls
   `rsa 0.10.0-rc.19` without the `pkcs1v15` feature, but its own code
   imports `rsa::pkcs1v15::{SigningKey, Pkcs1v15Encrypt}` → 3 × E0432.
2. **With a one-line feature-unification workaround** in the *consuming*
   crate (`rsa = { version = "0.10.0-rc.19", features = ["pkcs1v15"] }`)
   the library compiles clean in ~2 min. So the fix is trivial — but it
   is *our* workaround until upstream fixes its feature declaration,
   and it proves the crate is not currently consumable off the shelf.
3. Its own README (2026-12-01) says **"Not usable yet"**: first
   real-hardware audio verified only on an AirPort Express gen 2
   (`AirPort10,115`) — transient SRP pairing, encrypted RTSP, PTP
   master, realtime type-96 audio, volume control. **HomePod is
   explicitly not yet verified**, and the author notes much of the code
   is machine-generated and being audited.
4. Non-optional dependencies include `fdk-aac 0.8` (crate licence field:
   MIT) and `alac-encoder 0.3` — the whole tree builds, but the tree is
   large (~100 crates) and would end this repo's "scaffold builds
   anywhere in seconds" property the moment it lands in the CLI.

## Decision

**Adopt the `jburnhams/airplay2-rs` line as the Step 2/3 integration
target, pinned to a git revision, but do not add it as a dependency
yet.** Conditions, in order, before it lands:

1. Joshua's hardware run (below) — there is no point wiring a
   HomePod-unverified client before we know what his receivers do
   under our own discovery + reachability probe.
2. When it lands, it lands in its own crate (working name
   `crates/airplay-session`), behind a cargo feature, with the
   `rsa`/`pkcs1v15` workaround recorded in that crate's manifest —
   never in `airplay-core` or `engine`, which stay pure and
   dependency-light.
3. pyatv stays the oracle: if the Rust client stalls on his HomePods,
   the same receiver gets paired with pyatv first, so we know whether
   the failure is ours or the receiver's.

What Step 2 ships *now* (this repo, no new deps): the pure pairing /
session state machine, the pairing plan, the RTSP volume parser, and a
TCP reachability transport in `airplay-core::session`, plus the CLI
`pair` command that drives them. That is everything that can be built
and unit-tested honestly without a receiver on the LAN.

## What is NOT done — the hardware exit test

The README exit test — *a paired, idle session that survives 60 s and
reports the receiver's volume* — **cannot be run in the build
sandbox**: there is no HomePod on its LAN, and no pairing success is
claimed. It is pending Joshua's run on his Windows PC:

```powershell
cargo run -p windows-airplay-cli -- discover          # find the receiver name
cargo run -p windows-airplay-cli -- pair "Desk Right" # reachability + session plan
# …or, bypassing discovery:
cargo run -p windows-airplay-cli -- pair --host <homepod-ip>
```

Today `pair` proves the receiver is reachable on its AirPlay port and
walks the session machine to the HAP pair-setup step, where it stops
with an explicit "protocol not wired yet" error — that stop is the
honest boundary of this step, not a failure of the probe. The 60 s
paired-idle + volume part of the exit test stays open until the
`airplay-session` crate lands and is run against a real HomePod.
