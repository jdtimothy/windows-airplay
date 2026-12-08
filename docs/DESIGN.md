# Design — v1

## Product shape

A Windows **system-tray app**. No main window. The user journey is:
play something on the PC → click tray icon → pick a speaker → Connect →
sound comes out of the HomePod → adjust volume in the same popup.

## The tray popup (flyout)

Anchored by the taskbar, next to the tray icon. Small, single column:

```
┌──────────────────────────────┐
│  windows-airplay        ●    │   ● = streaming state dot
│──────────────────────────────│
│  SPEAKERS                    │
│  ○ Desk Left                 │
│  ● Desk Right      (selected)│
│  ○ Kitchen                   │
│        [  Connect  ]         │   toggles to Disconnect
│  Volume  ────────●────  70%  │
└──────────────────────────────┘
```

- Speaker list comes from `engine::Engine::receivers()`; selecting a row
  calls `engine.select(id)`. A Home-app stereo pair is one row.
- Connect/Disconnect maps to `engine.connect()` / `engine.disconnect()`.
  There is deliberately **no play/pause button**: system audio is live —
  pausing a live mix means disconnecting.
- Volume slider is linear 0–100 % in the UI; `engine` converts to the
  AirPlay dB scale (-30 dB … 0 dB, -144 dB = mute) — see
  `crates/engine/src/lib.rs::slider_to_db`.
- Popup closes on focus loss / Esc. Streaming continues; the tray icon
  shows the streaming state.

Implementation: Tauri 2 frameless window (`decorations: false`,
`always_on_top: true`, `skip_taskbar: true`), shown/hidden from the tray
icon click, positioned from the tray icon's rect. See `apps/tray/`.

Known risk (accepted, see README tradeoff): manual popup positioning and
light-dismiss across DPI scalings and multi-monitor setups. Mitigation:
store nothing about position; compute from the tray rect every show.

## Engine ↔ UI contract

The UI never touches sockets, WASAPI, or protocol types. It calls:

| UI action | Engine call |
|---|---|
| popup opens | `start_discovery()` (idempotent) |
| speaker row click | `select(receiver_id)` |
| Connect | `connect()` → state `Connecting → Streaming` |
| Disconnect | `disconnect()` → state `Ready` |
| volume slider | `set_volume(slider: f32)` (0.0–1.0) |
| state display | subscribe to `EngineState` changes |

## Audio path (v1)

```
system mix ──WASAPI loopback (cpal)──▶ capture queue (352-frame chunks,
44.1 kHz f32 stereo) ──▶ resample/convert to i16 ──▶ ALAC encode ──▶
encrypted RTP (type 96 realtime) ──▶ HomePod, PTP-timed
```

- Capture is **system-wide only** in v1 (`CaptureSource::SystemMix` is the
  only variant the UI can choose; per-app process loopback is a later
  Windows API and a later version).
- If nothing is playing, WASAPI loopback delivers silence — the stream
  stays up; we do not disconnect on silence in v1.
- The render endpoint the user hears locally keeps playing unless they
  mute it; v1 does not auto-mute local output (noted as a v1.x nicety).

## Non-goals for v1

Per-app capture, multi-room, creating stereo pairs, video/lip-sync,
now-playing metadata/artwork (system audio has none), auto-update,
code signing, a settings window.
