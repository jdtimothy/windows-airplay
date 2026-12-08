# apps/tray — Tauri 2 tray app (skeleton, Windows-only)

The product's actual UI: a system-tray icon whose click opens a small
popup by the taskbar with the speaker list, Connect/Disconnect, and the
volume slider. Spec: `docs/DESIGN.md`.

**Status: skeleton.** The popup markup and the Rust tray wiring show the
intended shape and the exact Tauri APIs used, but this app has **not been
built yet** — it needs Windows (WebView2), Node, and the Tauri dependency
tree, and it is deliberately excluded from the root Cargo workspace so it
can never break the engine crates' zero-dependency build.

Build it on Windows:

```powershell
npm install
npm run tauri dev     # dev popup + tray icon
npm run tauri build   # installer: src-tauri\target\release\bundle
```

How it will connect: `src-tauri` will depend on the workspace's `engine`
crate by path and expose its calls (`start_discovery`, `select`,
`connect`, `disconnect`, `set_volume`, state subscription) as Tauri
commands for the popup. No protocol or WASAPI code lives in the UI layer.
