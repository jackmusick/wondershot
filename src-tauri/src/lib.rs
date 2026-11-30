mod commands;
mod hotkeys;
mod logging;
#[cfg(target_os = "macos")]
mod macos_picker;
mod media_server;
#[cfg(target_os = "macos")]
mod macos_check;
#[cfg(target_os = "macos")]
mod macos_permissions;
mod watcher;

use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use wondershot_core::cli::{parse_args, CliAction};
use wondershot_core::{ai, graph, share};

fn configure_camera_bubble_window(app: &tauri::AppHandle) {
    use tauri::Manager;

    let Some(window) = app.get_webview_window("bubble") else {
        logging::log("camera bubble: window not found during transparency setup");
        return;
    };
    if let Err(e) =
        window.set_background_color(Some(tauri::utils::config::Color(0, 0, 0, 0)))
    {
        logging::log(format!("camera bubble: transparent background failed: {e}"));
    }
    if let Err(e) = window.set_shadow(false) {
        logging::log(format!("camera bubble: disabling shadow failed: {e}"));
    }
}

/// Map a parsed CLI action to an app effect. Used both for the launch process
/// args (deferred until the webview signals `app://ready`) and for the args a
/// second invocation forwards via single-instance — so a global shortcut bound
/// to `wondershot --capture` triggers a capture in the running instance.
fn dispatch_cli(app: &tauri::AppHandle, action: CliAction) {
    use tauri::{Emitter, Manager};
    let focus_main = || {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.show();
            let _ = w.set_focus();
        }
    };
    match action {
        CliAction::Capture => {
            // Run CLI/global-shortcut captures in the backend. Routing this
            // through a webview event made Linux shortcuts dependent on the
            // main page's listener lifecycle and could degrade into merely
            // focusing the already-running app.
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let result = commands::show_capture_window(
                    app.clone(),
                    app.state::<watcher::LibWatch>(),
                )
                .await;
                if let Err(error) = result {
                    logging::log(format!("CLI capture failed: {error}"));
                    let _ = app.emit("capture://failed", error);
                }
            });
        }
        CliAction::Fullscreen => {
            let _ = app.emit("cli://fullscreen", ());
        }
        CliAction::Edit(p) => {
            focus_main();
            let _ = app.emit("cli://edit", p);
        }
        CliAction::Import(fs) => {
            focus_main();
            let _ = app.emit("cli://import", fs);
        }
        CliAction::Quit => app.exit(0),
        CliAction::InstallDesktop => {
            let _ = commands::install_desktop();
        }
        // OAuth callback deep link (wondershot://auth?code=…): hand it to the
        // awaiting interactive sign-in. Other URLs just focus (above).
        CliAction::OpenUrl(url) if url.starts_with("wondershot://auth") => {
            app.state::<commands::AuthRouter>().deliver(url);
        }
        // Version/SelfCheck/MediaCheck are handled before the GUI starts; URL/Launch just focus.
        CliAction::OpenUrl(_) | CliAction::Launch => focus_main(),
        CliAction::Version | CliAction::SelfCheck | CliAction::MediaCheck => {}
    }
}

/// `wondershot --media-check` — deterministic, GUI-free verification of the
/// exact code paths the camera bubble, Settings dropdowns, and recorder use.
/// Run it from the installed app (`wondershot --media-check`) and every stage
/// prints PASS/FAIL with the real error.
fn media_check() {
    use wondershot_core::record::recorder;
    use wondershot_core::settings::Settings;

    macro_rules! line {
        ($out:expr) => {
            $out.push('\n')
        };
        ($out:expr, $($arg:tt)*) => {{
            use std::fmt::Write as _;
            let _ = writeln!($out, $($arg)*);
        }};
    }

    let mut out = String::new();
    let s = Settings::load();
    line!(out, "wondershot media check");
    line!(out, "  settings camera_device: {:?}", s.camera_device);
    line!(out, "  settings mic_device:    {:?}", s.mic_device);
    line!(out);

    // 1. Device enumeration — what the Settings dropdowns show.
    let devices = recorder::list_capture_devices();
    if devices.is_empty() {
        #[cfg(target_os = "windows")]
        line!(
            out,
            "[FAIL] device enumeration: no DirectShow devices reported by FFmpeg"
        );
        #[cfg(not(target_os = "windows"))]
        line!(
            out,
            "[FAIL] device enumeration: no devices (gst DeviceMonitor returned nothing)"
        );
    } else {
        line!(out, "[PASS] device enumeration ({}):", devices.len());
        for (kind, label) in &devices {
            line!(out, "         {kind:11} {label}");
        }
    }
    line!(out);

    #[cfg(target_os = "windows")]
    {
        match wondershot_core::capture::native::capture_rgba() {
            Ok(img) => {
                let (w, h) = img.dimensions();
                let mut samples = Vec::new();
                let points = [
                    (0, 0),
                    (w / 2, h / 2),
                    (w.saturating_sub(1), h.saturating_sub(1)),
                    (w / 3, h / 3),
                    ((2 * w) / 3, (2 * h) / 3),
                ];
                for (x, y) in points {
                    let p = img.get_pixel(x, y);
                    samples.push([p[0], p[1], p[2], p[3]]);
                }
                let nonblank = samples.iter().any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0);
                if nonblank {
                    line!(
                        out,
                        "[PASS] native screenshot: {w}x{h}, sampled nonblank pixels"
                    );
                } else {
                    line!(
                        out,
                        "[FAIL] native screenshot: {w}x{h}, sampled pixels are all black"
                    );
                }
            }
            Err(e) => line!(out, "[FAIL] native screenshot: {e}"),
        }
        line!(out);

        let windows = wondershot_core::capture::native::window_rects();
        if windows.is_empty() {
            line!(
                out,
                "[FAIL] native window picker: no selectable top-level windows found"
            );
        } else {
            line!(
                out,
                "[PASS] native window picker ({} selectable):",
                windows.len()
            );
            for window in windows.iter().take(5) {
                line!(
                    out,
                    "         {}x{} at {},{} — {}",
                    window.width,
                    window.height,
                    window.x,
                    window.y,
                    window.title
                );
            }
        }
        line!(out);
    }

    #[cfg(target_os = "windows")]
    {
        let dir = std::env::temp_dir().join("wondershot-media-check");
        let tmp = dir.join("screen-recording.rendering.mp4");
        let final_out = dir.join("screen-recording.mp4");
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&final_out);
        let desc = recorder::build_recording_args(&tmp, Some((0, 0, 640, 360)), false, false, "")
            .join("\n");
        match recorder::Recorder::launch(&desc, tmp.clone(), final_out.clone(), |_| {}) {
            Ok(rec) => {
                std::thread::sleep(std::time::Duration::from_millis(700));
                rec.pause();
                std::thread::sleep(std::time::Duration::from_millis(600));
                rec.resume();
                std::thread::sleep(std::time::Duration::from_millis(900));
                rec.stop();
                match std::fs::metadata(&final_out).map(|m| m.len()) {
                    Ok(size) if size > 4 * 1024 => {
                        line!(
                            out,
                            "[PASS] recording smoke + pause/resume: wrote {} bytes",
                            size
                        );
                    }
                    Ok(size) => {
                        line!(
                            out,
                            "[FAIL] recording smoke + pause/resume: output too small ({} bytes)",
                            size
                        );
                    }
                    Err(e) => {
                        line!(
                            out,
                            "[FAIL] recording smoke + pause/resume: no output file ({e})"
                        );
                    }
                }
            }
            Err(e) => line!(out, "[FAIL] recording smoke + pause/resume: {e}"),
        }
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&final_out);
        line!(out);
    }

    // 2. Camera open + frames — exactly what the bubble streams.
    match wondershot_core::camera::open(&s.camera_device) {
        Ok(stream) => {
            let mut frames = 0;
            let mut bytes = 0usize;
            for _ in 0..5 {
                match stream.next_jpeg() {
                    Some(j) => {
                        frames += 1;
                        bytes += j.len();
                    }
                    None => break,
                }
            }
            if frames > 0 {
                line!(
                    out,
                    "[PASS] camera: {frames} JPEG frames ({bytes} bytes total)"
                );
            } else {
                line!(
                    out,
                    "[FAIL] camera: pipeline started but produced no frames in 5s"
                );
            }
        }
        Err(e) => line!(out, "[FAIL] camera: {e}"),
    }
    line!(out);

    // 3. Mic resolution + open — what a recording will do.
    #[cfg(target_os = "windows")]
    {
        if s.mic_device.is_empty() {
            let default_mic = devices
                .iter()
                .find_map(|(kind, label)| (kind == "audioinput").then_some(label.as_str()));
            if s.mic_enabled {
                match default_mic {
                    Some(label) => line!(out, "[PASS] mic default resolves: {label}"),
                    None => line!(
                        out,
                        "[FAIL] mic default: no DirectShow audio device reported"
                    ),
                }
            } else {
                line!(out, "[INFO] mic: disabled in settings");
            }
        } else if devices
            .iter()
            .any(|(kind, label)| kind == "audioinput" && label == &s.mic_device)
        {
            line!(out, "[PASS] mic resolves: {:?}", s.mic_device);
        } else {
            let fallback_mic = devices
                .iter()
                .find_map(|(kind, label)| (kind == "audioinput").then_some(label.as_str()));
            match fallback_mic {
                Some(label) => line!(
                    out,
                    "[WARN] mic: selected device {:?} was not reported by DirectShow; recordings will use {label:?}",
                    s.mic_device
                ),
                None => line!(out, "[FAIL] mic: selected device {:?} was not reported and no fallback audio device is available", s.mic_device),
            }
        }
        line!(
            out,
            "[INFO] noise suppression: not available in the Windows FFmpeg backend yet"
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        let source = recorder::resolve_mic_source(&s.mic_device);
        if s.mic_device.is_empty() {
            line!(
                out,
                "[INFO] mic: no device selected (recordings use the default source)"
            );
        } else if source.is_empty() {
            line!(
                out,
                "[FAIL] mic: could not resolve {:?} to a pulse/pipewire source",
                s.mic_device
            );
        } else {
            line!(out, "[PASS] mic resolves: {:?} -> {source}", s.mic_device);
        }
        if recorder::have_gst_element("webrtcdsp") {
            line!(out, "[PASS] noise suppression (webrtcdsp) available");
        } else {
            line!(
                out,
                "[WARN] webrtcdsp missing — recordings get raw mic audio (no noise suppression)"
            );
        }
        line!(out, "       (speak into the mic now — sampling ~1s)");
        match recorder::mic_probe(&source) {
        Ok(peak) if peak >= 0.01 => {
            line!(out, "[PASS] mic opens; peak level {:.0}% — audio is real", peak * 100.0)
        }
        Ok(peak) => line!(
            out,
            "[WARN] mic opens but is near-silent (peak {:.2}%) — wrong source selected, muted, or a monitor/loopback",
            peak * 100.0
        ),
        Err(e) => line!(out, "[FAIL] mic open: {e}"),
    }
    }
    let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
    #[cfg(target_os = "windows")]
    {
        let _ = std::fs::write(
            std::env::temp_dir().join("wondershot-media-check.txt"),
            &out,
        );
    }
}

pub fn run() {
    #[cfg(target_os = "macos")]
    if std::env::args().any(|arg| arg == "--desktop-check") {
        match macos_check::run() {
            Ok(()) => return,
            Err(e) => { eprintln!("[FAIL] {e}"); std::process::exit(1); }
        }
    }
    logging::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, session_path] = args.as_slice() {
        if flag == "--selector-session" {
            match wondershot_selector::run(session_path) {
                Ok(result) => println!("{}", serde_json::to_string(&result).unwrap()),
                Err(error) => {
                    eprintln!("selector failed: {error}");
                    println!(
                        "{}",
                        serde_json::to_string(&wondershot_selector::SelectionResult::Cancelled)
                            .unwrap()
                    );
                }
            }
            return;
        }
    }
    // Headless-friendly actions short-circuit before building the GUI, matching
    // the Python CLI (`--version`, `--install-desktop` work without a window).
    let launch = parse_args(args);
    match &launch {
        CliAction::Version => {
            let _ = std::io::Write::write_all(
                &mut std::io::stdout(),
                format!("wondershot {}\n", env!("CARGO_PKG_VERSION")).as_bytes(),
            );
            return;
        }
        CliAction::SelfCheck => {
            let _ = std::io::Write::write_all(
                &mut std::io::stdout(),
                format!("wondershot self check {}\n", env!("CARGO_PKG_VERSION")).as_bytes(),
            );
            return;
        }
        CliAction::InstallDesktop => {
            if let Err(e) = commands::install_desktop() {
                eprintln!("install-desktop failed: {e}");
            }
            return;
        }
        CliAction::MediaCheck => {
            media_check();
            return;
        }
        _ => {}
    }

    let context = tauri::generate_context!();
    // GTK3's Wayland windows use GLib's program name for xdg_toplevel.app_id,
    // independently of the GtkApplication ID. Match the installed desktop file
    // so Plasma resolves the Wondershot artwork instead of a legacy theme icon.
    #[cfg(target_os = "linux")]
    glib::set_prgname(Some(context.config().identifier.as_str()));

    tauri::Builder::default()
        .on_menu_event(|app, event| {
            if event.id().as_ref() == "open-settings" {
                use tauri::{Emitter, Manager};
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
                let _ = app.emit("settings://open", ());
            }
        })
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            // argv includes argv0 here; parse_args expects it stripped.
            let action = parse_args(argv.into_iter().skip(1));
            logging::log(format!("single-instance CLI action: {action:?}"));
            dispatch_cli(app, action);
        }))
        .plugin(tauri_plugin_drag::init())
        .manage(hotkeys::HotkeyState::default())
        .manage(commands::RecState::default())
        .manage(commands::AuthRouter::default())
        .manage(watcher::LibWatch::default())
        .manage(media_server::MediaServer(media_server::start()))
        .setup(move |app| {
            use tauri::{Listener, Manager};

            #[cfg(target_os = "macos")]
            {
                use tauri::menu::{Menu, PredefinedMenuItem};
                let menu = Menu::default(app.handle())?;
                let settings = MenuItemBuilder::with_id("open-settings", "Settings…")
                    .accelerator("CmdOrCtrl+,").build(app)?;
                if let Some(submenu) = menu.items()?.first().and_then(|item| item.as_submenu()) {
                    submenu.insert(&settings, 2)?;
                    submenu.insert(&PredefinedMenuItem::separator(app)?, 3)?;
                }
                app.set_menu(menu)?;
            }
            configure_camera_bubble_window(app.handle());
            // KDE's server-side GTK decoration intermittently loses its hover
            // and click input region. Linux uses the app-owned titlebar so the
            // controls live in the same webview surface as the working UI.
            #[cfg(target_os = "linux")]
            if let Some(main) = app.get_webview_window("main") {
                main.set_decorations(false)?;
            }
            #[cfg(target_os = "linux")]
            if let Err(error) = commands::ensure_kde_capture_authorization() {
                logging::log(format!("could not authorize KDE capture launchers: {error}"));
            }

            // Watch the library folders so externally created files (global
            // hotkey captures, drops from other apps) appear live.
            watcher::rewatch(app.handle(), app.state::<watcher::LibWatch>().inner());
            hotkeys::start(
                app.handle().clone(),
                app.state::<hotkeys::HotkeyState>().inner(),
            );
            // Tray "Record / Stop" item. Tray menu -> command wiring is awkward
            // (the menu handler has no access to the recorder's async start
            // path), so the item emits a `tray://record-toggle` event the
            // frontend listens for and dispatches the start/stop command.
            //
            // libappindicator-sys panics (not Result-errors) if neither
            // libayatana-appindicator3 nor libappindicator3 is present at
            // runtime — e.g. a GNOME-runtime Flatpak that doesn't bundle it. A
            // missing tray must not take the whole app down, so build it inside
            // catch_unwind and degrade to "no tray" on failure.
            let tray_handle = app.handle().clone();
            let tray = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let record_item =
                    MenuItemBuilder::with_id("record-toggle", "Record / Stop").build(&tray_handle)?;
                let show_item =
                    MenuItemBuilder::with_id("show", "Open Wondershot").build(&tray_handle)?;
                let quit_item =
                    MenuItemBuilder::with_id("quit", "Quit Wondershot").build(&tray_handle)?;
                let menu = MenuBuilder::new(&tray_handle)
                    .item(&record_item)
                    .separator()
                    .item(&show_item)
                    .item(&quit_item)
                    .build()?;
                // An explicit icon is required — without one the item registers
                // but renders blank ("the icon is there but invisible"). The
                // app icon's safe-area margin makes it tiny in a tray, so trays
                // get tightly cropped art: a monochrome template on macOS (AppKit
                // tints it like other menu-bar items), the color tile elsewhere.
                #[cfg(target_os = "macos")]
                let tray_icon = tauri::include_image!("icons/tray-template.png");
                #[cfg(not(target_os = "macos"))]
                let tray_icon = tauri::include_image!("icons/tray.png");
                let mut builder = TrayIconBuilder::new()
                    .tooltip("Wondershot")
                    .menu(&menu)
                    .icon(tray_icon)
                    .icon_as_template(cfg!(target_os = "macos"));
                // Flatpak: tray-icon writes the icon PNG to a temp dir and tells
                // the SNI host (plasmashell) to load it from that path. The
                // default $TEMP is inside the sandbox, which the host can't read
                // → a blank icon. Redirect it to the app cache dir, which lives
                // under the real $HOME (host-readable via --filesystem=home).
                if let Ok(cache) = tray_handle.path().app_cache_dir() {
                    let dir = cache.join("tray-icon");
                    let _ = std::fs::create_dir_all(&dir);
                    builder = builder.temp_dir_path(dir);
                }
                builder
                    .on_menu_event(|app, event| {
                        use tauri::{Emitter, Manager};
                        match event.id().as_ref() {
                            "record-toggle" => {
                                let _ = app.emit("tray://record-toggle", ());
                            }
                            "show" => {
                                if let Some(w) = app.get_webview_window("main") {
                                    let _ = w.show();
                                    let _ = w.unminimize();
                                    let _ = w.set_focus();
                                }
                            }
                            "quit" => {
                                // Linux needs to bypass GTK teardown; macOS must
                                // run the graceful recording finalization below.
                                #[cfg(target_os = "linux")]
                                std::process::exit(0);
                                #[cfg(not(target_os = "linux"))]
                                app.exit(0);
                            }
                            _ => {}
                        }
                    })
                    // Left-click the tray icon → bring the main window back, so a
                    // closed-to-tray app is always recoverable without the menu.
                    .on_tray_icon_event(|tray, event| {
                        use tauri::tray::{MouseButton, TrayIconEvent};
                        use tauri::Manager;
                        if let TrayIconEvent::Click { button: MouseButton::Left, .. } = event {
                            if let Some(w) = tray.app_handle().get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.unminimize();
                                let _ = w.set_focus();
                            }
                        }
                    })
                    .build(&tray_handle)?;
                Ok::<(), tauri::Error>(())
            }));
            let tray_ok = matches!(tray, Ok(Ok(())));
            match tray {
                Ok(Ok(())) => {}
                Ok(Err(e)) => eprintln!("tray icon unavailable: {e}"),
                Err(_) => eprintln!(
                    "tray icon unavailable: no appindicator library at runtime — continuing without a tray"
                ),
            }

            // Window-close behaviour:
            //  - With a tray: HIDE to tray (Python close-to-tray parity) — do
            //    NOT let the window be destroyed. Destroying it makes the tray
            //    "Open"/click unable to bring it back (the handle is gone) AND
            //    routinely aborts WebKit's web process during teardown — that's
            //    the "crash on close" notification. Hiding keeps the live
            //    window so relaunch/tray just re-shows it.
            //  - Without a tray: there's nowhere to reopen from, so quit. Use
            //    std::process::exit to terminate immediately and skip Tauri's
            //    crash-prone async GTK/WebKit teardown (the SIGABRT on exit);
            //    the OS reclaims the camera/PipeWire/portal resources cleanly.
            if let Some(main) = app.get_webview_window("main") {
                let win = main.clone();
                main.on_window_event(move |e| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                        if tray_ok {
                            api.prevent_close();
                            let _ = win.hide();
                        } else {
                            #[cfg(target_os = "linux")]
                            std::process::exit(0);
                            #[cfg(not(target_os = "linux"))]
                            {
                                api.prevent_close();
                                win.app_handle().exit(0);
                            }
                        }
                    }
                });
            }

            // Keep the main window hidden through cold startup. This prevents
            // `wondershot --capture` from flashing the gallery before the
            // selector starts. A normal launch is shown only after the webview
            // is ready; command launches are dispatched at that same point.
            let handle = app.handle().clone();
            let launch = launch.clone();
            app.listen_any("app://ready", move |_| {
                if launch == CliAction::Launch {
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                } else {
                    dispatch_cli(&handle, launch.clone());
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::health,
            commands::debug_log,
            commands::log_path,
            commands::platform,
            commands::get_settings,
            commands::set_settings,
            commands::list_library,
            commands::load_sidecar,
            commands::save_sidecar,
            commands::copy_image,
            commands::copy_files,
            commands::capture_region,
            commands::capture_fullscreen,
            commands::capture_window,
            commands::native_capture_capabilities,
            commands::native_capture_frame_b64,
            commands::macos_native_capture_picker,
            commands::prepare_native_capture_picker,
            commands::finish_native_capture_picker,
            commands::save_native_capture_window,
            commands::screen_capture_permission_status,
            commands::request_screen_capture_permission,
            commands::open_screen_capture_settings,
            commands::save_native_capture_crop,
            commands::save_native_capture_frame_crop,
            commands::pixelate_patch,
            commands::blur_patch,
            commands::crop_base,
            commands::cutout_base,
            commands::bg_model_available,
            commands::bg_model_download,
            commands::remove_background,
            commands::ai_redact,
            commands::ai_simplify,
            commands::flatten_save,
            commands::write_base,
            commands::ensure_base,
            commands::read_base_path,
            commands::save_recording_b64,
            commands::start_recording,
            commands::stop_recording,
            commands::pause_recording,
            commands::resume_recording,
            commands::video_thumb,
            commands::graph_connect_interactive,
            commands::list_media_devices,
            commands::recorder_capabilities,
            commands::authorize_media_capture,
            commands::capture_command,
            commands::share_capture,
            commands::share_status,
            media_server::media_server_port,
            commands::grab_frame,
            commands::apply_blur,
            commands::migrate_video_draft,
            commands::export_gif,
            commands::trim_video,
            commands::cut_video,
            commands::install_desktop,
            commands::import_files,
            commands::pick_import_files,
            commands::toggle_camera_bubble,
            commands::set_camera_bubble,
            commands::trash_item,
            commands::list_pinned,
            commands::set_pinned,
            commands::save_image_as,
            commands::show_in_folder,
            commands::pick_folder,
            commands::open_shortcut_settings,
            commands::test_ai_endpoint,
            commands::show_capture_window,
            commands::open_url,
            commands::graph_status,
            commands::graph_connect_start,
            commands::graph_connect_poll,
            commands::graph_disconnect,
            commands::graph_sites_search,
            commands::graph_site_drives,
        ])
        .build(context)
        .expect("error while building wondershot")
        .run(|app, event| {
            // Closing the main window hides it (close-to-tray), so a Dock click
            // must explicitly bring it back; AppKit only re-shows windows it
            // considers merely minimized.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                use tauri::Manager;
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.unminimize();
                    let _ = w.set_focus();
                }
                return;
            }
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                use tauri::Manager;
                use std::sync::atomic::{AtomicU8, Ordering};
                // 0 = running, 1 = finalizing, 2 = ready to exit. Repeated Quit
                // requests must not terminate FFmpeg while it writes the MP4.
                static SHUTDOWN: AtomicU8 = AtomicU8::new(0);
                if SHUTDOWN.load(Ordering::SeqCst) != 2 {
                    api.prevent_exit();
                    if SHUTDOWN.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                        let handle = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            media_server::stop_camera();
                            wondershot_core::camera::stop_all();
                            let state = handle.state::<commands::RecState>();
                            // Stop may already own a recorder outside its slot.
                            // Wait for that worker before terminating the app.
                            let _finalizing = state.finalization.lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let recorder = state.recorder.lock().ok().and_then(|mut slot| slot.take());
                            if let Some(recorder) = recorder {
                                recorder.stop();
                            }
                            SHUTDOWN.store(2, Ordering::SeqCst);
                            handle.exit(0);
                        });
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}
