//! windows-airplay tray shell — SKELETON.
//!
//! Shape of the real thing, per docs/DESIGN.md:
//!   * no visible window at launch; the app lives in the system tray
//!   * tray-icon click toggles the frameless "popup" window, positioned
//!     from the tray icon's rect so it sits by the taskbar
//!   * popup close = hide on focus loss, never quit
//!   * Quit only from the tray right-click menu
//!
//! Not yet done (next steps, in order):
//!   1. Add an icon under src-tauri/icons/ and reference it below and in
//!      tauri.conf.json's bundle.icon.
//!   2. Depend on the workspace `engine` crate by path and register its
//!      calls as #[tauri::command]s for the popup.
//!   3. Compute popup position from the tray rect on every show
//!      (multi-monitor / DPI is the known fiddly part — see README).
//!
//! This file is not compiled by the root workspace build.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager,
};

fn main() {
    tauri::Builder::default()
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
                            // TODO(step 3): position `popup` from `rect`
                            // (the tray icon's rect) before showing.
                            let _ = rect;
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
