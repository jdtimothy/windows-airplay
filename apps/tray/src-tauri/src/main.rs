//! windows-airplay tray app.
//!
//! The app lives in the tray, per `docs/DESIGN.md`: no visible window at
//! launch, tray click toggles a frameless popup by the taskbar, focus loss
//! hides it, Quit lives in the tray menu.
//!
//! The popup talks to five commands:
//!
//! * `speakers()` — mDNS browse, refresh the engine's list, return rows.
//! * `connect(name)` — HAP pair-setup, encrypted SETUP, then a background
//!   thread streams the system mix until stopped.
//! * `disconnect()` — stop that thread and tear the session down.
//! * `set_volume(pct)` / `status()` — apply the slider through the live
//!   session (the receiver refuses volume changes without one) and report
//!   engine state for the popup.
//!
//! All protocol work lives in the workspace crates; this file is only UI
//! plumbing and thread lifecycle.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use engine::Engine;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, State,
};

const BROWSE_TIMEOUT: Duration = Duration::from_secs(6);

/// Shared runtime handed to every command and to the streaming thread.
#[derive(Clone, Default)]
struct Runtime {
    engine: Arc<Mutex<Engine>>,
    control: Arc<Mutex<Option<StreamControl>>>,
}

struct StreamControl {
    stop: Arc<AtomicBool>,
    /// Latest slider position requested by the UI, applied by the stream thread.
    volume_pct: Arc<Mutex<Option<f32>>>,
    handle: Option<thread::JoinHandle<()>>,
}

#[derive(serde::Serialize, Clone)]
struct Speaker {
    name: String,
    host: String,
    model: Option<String>,
    homepod: bool,
    stereo_pair: bool,
}

#[derive(serde::Serialize, Clone)]
struct Status {
    state: String,
    selected: Option<String>,
    volume_pct: f32,
    error: Option<String>,
}

fn status_of(engine: &Engine) -> Status {
    Status {
        state: format!("{:?}", engine.state()),
        selected: engine.selected_receiver().map(|r| r.name.clone()),
        volume_pct: engine.volume() * 100.0,
        error: engine.last_error().map(str::to_string),
    }
}

#[tauri::command]
fn speakers(runtime: State<'_, Runtime>) -> Result<Vec<Speaker>, String> {
    let found = discovery::browse(BROWSE_TIMEOUT).map_err(|e| e.to_string())?;
    let mut engine = runtime.engine.lock().map_err(|_| "state poisoned")?;
    engine.start_discovery();
    engine.set_receivers(found.clone());
    Ok(found
        .iter()
        .map(|r| Speaker {
            name: r.name.clone(),
            host: r.host.clone(),
            model: r.model.clone(),
            homepod: r.is_homepod(),
            stereo_pair: r.is_stereo_pair_member,
        })
        .collect())
}

#[tauri::command]
fn status(runtime: State<'_, Runtime>) -> Result<Status, String> {
    let engine = runtime.engine.lock().map_err(|_| "state poisoned")?;
    Ok(status_of(&engine))
}

#[tauri::command]
fn connect(runtime: State<'_, Runtime>, name: String) -> Result<Status, String> {
    if runtime
        .control
        .lock()
        .map_err(|_| "state poisoned")?
        .is_some()
    {
        return Err("already streaming — disconnect first".into());
    }

    let receiver = {
        let mut engine = runtime.engine.lock().map_err(|_| "state poisoned")?;
        engine.select(&name).map_err(|e| e.to_string())?;
        engine.connect().map_err(|e| e.to_string())?;
        let r = engine
            .selected_receiver()
            .cloned()
            .ok_or_else(|| "no speaker selected".to_string())?;
        drop(engine);
        r
    };

    let paired = hap::pair_and_verify(&receiver.host, receiver.port)
        .map_err(|e| format!("pairing failed: {e}"))?;
    let mut session = airplay2::Session::open(paired, &receiver.host)
        .map_err(|e| format!("SETUP failed: {e}"))?;

    let requested = {
        let engine = runtime.engine.lock().map_err(|_| "state poisoned")?;
        engine.volume() * 100.0
    };
    let _ = session.set_volume_percent(requested);

    let stop = Arc::new(AtomicBool::new(false));
    let volume_pct = Arc::new(Mutex::new(Some(requested)));
    let engine_for_thread = Arc::clone(&runtime.engine);
    let stop_for_thread = Arc::clone(&stop);
    let volume_for_thread = Arc::clone(&volume_pct);
    // The capture must be created on the thread that streams: cpal's WASAPI
    // stream is !Send (it owns a COM apartment), so `Box<dyn Capture>` cannot
    // cross threads. Report readiness back so `connect` can still fail fast.
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

    let handle = thread::spawn(move || {
        let (tx, rx) = mpsc::channel();
        let capture = match audio_capture::start_system_mix(tx) {
            Ok(capture) => capture,
            Err(e) => {
                let message = format!("system audio capture unavailable: {e}");
                let _ = ready_tx.send(Err(message.clone()));
                if let Ok(mut engine) = engine_for_thread.lock() {
                    engine.fail(message);
                }
                session.close();
                return;
            }
        };
        let device = capture.description();
        let _capture = capture; // keep the WASAPI stream alive for the session
        let silence = audio_capture::PcmChunk::silence(audio_capture::AudioFormat::AIRPLAY_REALTIME);
        let mut applied: Option<f32> = Some(requested);
        let mut failure: Option<String> = None;

        if let Ok(mut engine) = engine_for_thread.lock() {
            engine.mark_streaming();
        }
        eprintln!("streaming to {} via {}", receiver.name, device);
        let _ = ready_tx.send(Ok(()));

        while !stop_for_thread.load(Ordering::Relaxed) {
            let wanted = volume_for_thread.lock().ok().and_then(|v| *v);
            if wanted != applied {
                if let Some(pct) = wanted {
                    if session.set_volume_percent(pct).is_ok() {
                        applied = Some(pct);
                    }
                }
            }

            let result = match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(chunk) => session.send_pcm(&chunk.samples),
                Err(mpsc::RecvTimeoutError::Timeout) => session.send_pcm(&silence.samples),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if let Err(e) = result {
                failure = Some(format!("stream stopped: {e}"));
                break;
            }
        }

        session.close();
        if let Ok(mut engine) = engine_for_thread.lock() {
            match failure {
                Some(message) => engine.fail(message),
                None => engine.disconnect(),
            }
        }
    });

    // Wait for the thread to either have a live capture or a reason why not.
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => {}
        Ok(Err(message)) => {
            let _ = handle.join();
            return Err(message);
        }
        Err(_) => {
            stop.store(true, Ordering::Relaxed);
            let _ = handle.join();
            return Err("timed out starting system audio capture".into());
        }
    }

    if let Ok(mut control) = runtime.control.lock() {
        *control = Some(StreamControl {
            stop,
            volume_pct,
            handle: Some(handle),
        });
    }

    let engine = runtime.engine.lock().map_err(|_| "state poisoned")?;
    Ok(status_of(&engine))
}

#[tauri::command]
fn disconnect(runtime: State<'_, Runtime>) -> Result<Status, String> {
    let control = runtime
        .control
        .lock()
        .map_err(|_| "state poisoned")?
        .take();
    if let Some(mut control) = control {
        control.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = control.handle.take() {
            let _ = handle.join();
        }
    }
    let mut engine = runtime.engine.lock().map_err(|_| "state poisoned")?;
    engine.disconnect();
    Ok(status_of(&engine))
}

#[tauri::command]
fn set_volume(runtime: State<'_, Runtime>, pct: f32) -> Result<Status, String> {
    let pct = pct.clamp(0.0, 100.0);
    {
        let mut engine = runtime.engine.lock().map_err(|_| "state poisoned")?;
        engine.set_volume(pct / 100.0);
    }
    // If a stream is live, the audio thread picks this up on its next packet.
    if let Ok(control) = runtime.control.lock() {
        if let Some(control) = control.as_ref() {
            if let Ok(mut slot) = control.volume_pct.lock() {
                *slot = Some(pct);
            }
        }
    }
    status(runtime)
}

fn main() {
    tauri::Builder::default()
        .manage(Runtime::default())
        .invoke_handler(tauri::generate_handler![
            speakers, status, connect, disconnect, set_volume
        ])
        .setup(|app| {
            let quit = MenuItem::with_id(app, "quit", "Quit windows-airplay", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&quit])?;

            TrayIconBuilder::new()
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    if event.id.as_ref() == "quit" {
                        app.exit(0);
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        rect,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(popup) = app.get_webview_window("popup") {
                            let _ = rect; // TODO: anchor to the tray rect (multi-DPI)
                            if popup.is_visible().unwrap_or(false) {
                                let _ = popup.hide();
                            } else {
                                let _ = popup.show();
                                let _ = popup.set_focus();
                            }
                        }
                    }
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Light-dismiss: losing focus hides the popup; it never closes.
            if window.label() == "popup" {
                if let tauri::WindowEvent::Focused(false) = event {
                    let _ = window.hide();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running windows-airplay tray app");
}
