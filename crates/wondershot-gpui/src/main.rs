mod app;
mod assets;
mod capture;
mod capture_ui;
mod desktop;
mod desktop_cli;
mod document;
mod integration;
mod interaction;
mod media;
mod native_drag;
mod theme;
mod tray;
mod video;
mod view;

use std::{path::PathBuf, process::ExitCode};

use gpui::{prelude::*, *};
use wondershot_core::{
    cli::{self, CliAction},
    settings::Settings,
};

fn main() -> ExitCode {
    if let Some(code) = capture::handle_selector_session_cli() {
        return ExitCode::from(code as u8);
    }
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!(
            "WonderShot\n  --library PATH\n  --capture\n  --fullscreen\n  --edit FILE\n  --import FILE…\n  --quit\n  --install-desktop\n  --self-check\n  --media-check\n  --version"
        );
        return ExitCode::SUCCESS;
    }
    let installed_config = Settings::conf_path();
    let preview = cfg!(all(target_os = "macos", feature = "macos-preview"));
    let default_settings_path = if preview {
        installed_config
            .with_file_name("gpui-preview")
            .join("wondershot.conf")
    } else {
        installed_config
    };
    let (settings_path, settings) =
        if let Some(index) = args.iter().position(|arg| arg == "--library") {
            if index + 1 >= args.len() {
                eprintln!("Choose a directory after --library");
                return ExitCode::FAILURE;
            }
            let dir = PathBuf::from(args.remove(index + 1));
            args.remove(index);
            let settings_path = dir.join(".wondershot/wondershot.conf");
            let mut settings = std::fs::read_to_string(&settings_path)
                .map(|text| Settings::from_conf_str(&text))
                .unwrap_or_default();
            settings.library_dir = dir.to_string_lossy().into_owned();
            settings.extra_dirs.clear();
            (settings_path, settings)
        } else {
            let settings = std::fs::read_to_string(&default_settings_path)
                .map(|text| Settings::from_conf_str(&text))
                .unwrap_or_else(|_| {
                    let mut settings = Settings::default();
                    if preview {
                        settings.library_dir = default_settings_path
                            .with_file_name("Captures")
                            .to_string_lossy()
                            .into_owned();
                    }
                    settings
                });
            (default_settings_path.clone(), settings)
        };
    let action = cli::parse_args(args);
    if let Some(result) = desktop_cli::handle(&action, env!("CARGO_PKG_VERSION")) {
        return match result {
            Ok(message) => {
                println!("{message}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    if action == CliAction::Version {
        println!("Wondershot {} (GPUI)", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if let Err(err) = std::fs::create_dir_all(&settings.library_dir) {
        eprintln!("Could not open the capture library: {err}");
        return ExitCode::FAILURE;
    }
    if let Some(directory) = settings_path.parent()
        && let Err(error) = std::fs::create_dir_all(directory)
    {
        eprintln!("Could not open the WonderShot configuration directory: {error}");
        return ExitCode::FAILURE;
    }

    let desktop_state = match desktop::DesktopState::for_config(&settings_path) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("Could not locate the WonderShot instance: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut desktop = match desktop::DesktopIntegration::acquire(
        desktop_state.clone(),
        action.clone(),
        &settings.hotkey_capture,
    ) {
        Ok((desktop::DesktopAcquire::Primary(primary), _)) => primary,
        Ok((desktop::DesktopAcquire::Forwarded, _)) => return ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Could not start WonderShot: {error}");
            return ExitCode::FAILURE;
        }
    };
    if action == CliAction::Quit {
        return ExitCode::SUCCESS;
    }
    let desktop_actions = desktop.take_actions();

    let application = gpui_platform::application().with_assets(assets::Assets);
    application.on_open_urls(move |urls| {
        for url in urls
            .into_iter()
            .filter(|url| url.starts_with("wondershot://auth"))
        {
            let _ = desktop::DesktopIntegration::forward(&desktop_state, CliAction::OpenUrl(url));
        }
    });
    #[cfg(target_os = "macos")]
    application.on_reopen(|cx| {
        for handle in cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<app::Gallery>())
        {
            let _ = handle.update(cx, |_, window, cx| {
                cx.activate(true);
                window.activate_window();
            });
        }
    });
    application.run(move |cx| {
        if let Err(err) = assets::install_fonts(cx) {
            eprintln!("Could not load WonderShot fonts: {err}");
        }
        let id = if preview {
            "io.github.jackmusick.wondershot.gpui.preview"
        } else if cfg!(target_os = "macos") {
            "io.github.jackmusick.wondershot"
        } else if settings_path == default_settings_path {
            "io.github.jackmusick.wondershot.gpui"
        } else {
            "io.github.jackmusick.wondershot.gpui.scratch"
        };
        let result = cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Wondershot".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1100.), px(720.)),
                    cx,
                ))),
                window_min_size: Some(size(px(980.), px(620.))),
                window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client),
                app_id: Some(id.into()),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    app::Gallery::new(
                        settings,
                        settings_path,
                        action,
                        desktop,
                        desktop_actions,
                        window,
                        cx,
                    )
                })
            },
        );
        match result {
            Ok(main_window) => {
                cx.activate(true);
                #[cfg(target_os = "macos")]
                install_macos_menu(main_window, cx);
                #[cfg(not(target_os = "macos"))]
                let _ = main_window;
            }
            Err(err) => {
                eprintln!("Could not open the Wondershot window: {err}");
                cx.quit();
            }
        }
    });
    ExitCode::SUCCESS
}

#[cfg(target_os = "macos")]
actions!(wondershot, [OpenSettings, QuitWonderShot]);

#[cfg(target_os = "macos")]
fn install_macos_menu(main: WindowHandle<app::Gallery>, cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-q", QuitWonderShot, None),
    ]);
    cx.on_action(move |_: &OpenSettings, cx| {
        // Menu actions also bubble here while the active window is borrowed by
        // GPUI's dispatcher. Updating that window synchronously fails. Wait
        // until dispatch has returned before updating its root entity.
        cx.defer(move |cx| {
            if let Err(error) = main.update(cx, |app, window, cx| {
                window.activate_window();
                app.command(app::Command::Settings, window, cx);
            }) {
                eprintln!("Could not open Wondershot settings: {error}");
            }
        });
    });
    cx.on_action(move |_: &QuitWonderShot, cx| {
        cx.defer(move |cx| {
            if let Err(error) = main.update(cx, |app, window, cx| {
                app.command(app::Command::Quit, window, cx)
            }) {
                eprintln!("Could not quit Wondershot: {error}");
            }
        });
    });
    cx.set_menus(vec![Menu::new("WonderShot").items([
        MenuItem::action("Settings…", OpenSettings),
        MenuItem::separator(),
        MenuItem::os_submenu("Services", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action("Quit WonderShot", QuitWonderShot),
    ])]);
}
