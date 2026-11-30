//! Headless desktop-integration commands for the GPUI shell.
//!
//! The application entry point owns process lifetime and printing; this module
//! only provides the reusable work behind `--install-desktop`, `--self-check`,
//! and `--media-check`.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Command,
};

use wondershot_core::{cli::CliAction, ffmpeg, record::recorder, settings::Settings};

pub const DESKTOP_ID: &str = "io.github.jackmusick.wondershot.gpui";

/// Return output for a headless desktop command, or `None` when the action
/// belongs to the normal GPUI process lifecycle. The entry point prints the
/// returned string and exits with failure only when the enclosed result fails.
pub fn handle(action: &CliAction, version: &str) -> Option<Result<String, String>> {
    match action {
        CliAction::InstallDesktop => Some(
            install_desktop()
                .map(|path| format!("Installed desktop integration: {}", path.display())),
        ),
        CliAction::SelfCheck => Some(Ok(self_check(version))),
        CliAction::MediaCheck => Some(Ok(media_check(&Settings::load()))),
        _ => None,
    }
}

/// Install the GPUI `.desktop` launcher in the current user's XDG data home.
/// The resulting entry registers `wondershot://auth` for Microsoft callbacks.
#[cfg(target_os = "linux")]
pub fn install_desktop() -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    install_desktop_into(&executable, &xdg_data_home(), true)
}

/// Desktop registration is currently implemented for Linux only. The macOS
/// bundle and Windows installer own protocol registration on those platforms.
#[cfg(not(target_os = "linux"))]
pub fn install_desktop() -> Result<PathBuf, String> {
    Err("--install-desktop is currently supported on Linux only".into())
}

/// Write a Linux desktop entry into an explicit XDG data fixture. `refresh`
/// controls best-effort external cache/association commands and is `false` in
/// tests so no host desktop state is touched.
pub fn install_desktop_into(
    executable: &Path,
    xdg_data_home: &Path,
    refresh: bool,
) -> Result<PathBuf, String> {
    if !executable.is_file() {
        return Err(format!(
            "Wondershot executable does not exist: {}",
            executable.display()
        ));
    }
    let applications = xdg_data_home.join("applications");
    std::fs::create_dir_all(&applications).map_err(|error| error.to_string())?;
    let path = applications.join(format!("{DESKTOP_ID}.desktop"));
    std::fs::write(&path, desktop_entry(executable)).map_err(|error| error.to_string())?;

    if refresh {
        let _ = Command::new("update-desktop-database")
            .arg(&applications)
            .status();
        let _ = Command::new("xdg-mime")
            .args([
                "default",
                &format!("{DESKTOP_ID}.desktop"),
                "x-scheme-handler/wondershot",
            ])
            .status();
    }
    Ok(path)
}

/// A portable, non-invasive diagnostic report. It checks the shared capture
/// dependencies without opening a window, requesting a portal, or recording.
pub fn self_check(version: &str) -> String {
    let mut output = format!("Wondershot GPUI self check {version}\n");
    let _ = match std::env::current_exe() {
        Ok(path) if path.is_file() => writeln!(output, "[PASS] executable: {}", path.display()),
        Ok(path) => writeln!(
            output,
            "[FAIL] executable is unavailable: {}",
            path.display()
        ),
        Err(error) => writeln!(output, "[FAIL] executable path: {error}"),
    };
    let _ = match ffmpeg::find_ffmpeg() {
        Ok(path) => writeln!(output, "[PASS] ffmpeg: {}", path.display()),
        Err(error) => writeln!(output, "[WARN] ffmpeg: {error}"),
    };
    #[cfg(target_os = "linux")]
    {
        let desktop = xdg_data_home()
            .join("applications")
            .join(format!("{DESKTOP_ID}.desktop"));
        if desktop.is_file() {
            let _ = writeln!(output, "[PASS] desktop entry: {}", desktop.display());
        } else {
            let _ = writeln!(
                output,
                "[INFO] desktop entry: run --install-desktop to register callbacks"
            );
        }
    }
    output
}

/// A headless report of the exact media device labels the GPUI recorder uses.
/// It intentionally avoids opening a camera or microphone, which can prompt
/// for permissions or reserve a device merely to run a diagnostic command.
pub fn media_check(settings: &Settings) -> String {
    let devices = recorder::list_capture_devices();
    let mut output = String::from("Wondershot GPUI media check\n");
    let _ = writeln!(
        output,
        "  settings camera_device: {:?}",
        settings.camera_device
    );
    let _ = writeln!(
        output,
        "  settings mic_device:    {:?}",
        settings.mic_device
    );
    if devices.is_empty() {
        let _ = writeln!(
            output,
            "[WARN] device enumeration returned no recording devices"
        );
    } else {
        let _ = writeln!(output, "[PASS] device enumeration ({}):", devices.len());
        for (kind, label) in &devices {
            let _ = writeln!(output, "       {kind:11} {label}");
        }
    }
    selected_device_status(
        &mut output,
        "camera",
        "videoinput",
        &settings.camera_device,
        &devices,
    );
    if settings.mic_enabled {
        selected_device_status(
            &mut output,
            "microphone",
            "audioinput",
            &settings.mic_device,
            &devices,
        );
    } else {
        let _ = writeln!(output, "[INFO] microphone: disabled in settings");
    }
    #[cfg(target_os = "linux")]
    if recorder::have_gst_element("webrtcdsp") {
        let _ = writeln!(output, "[PASS] noise suppression: webrtcdsp available");
    } else {
        let _ = writeln!(output, "[WARN] noise suppression: webrtcdsp unavailable");
    }
    output
}

fn selected_device_status(
    output: &mut String,
    friendly_name: &str,
    kind: &str,
    selected: &str,
    devices: &[(String, String)],
) {
    if selected.is_empty() {
        let _ = writeln!(
            output,
            "[INFO] {friendly_name}: default device will be used"
        );
    } else if devices
        .iter()
        .any(|(device_kind, label)| device_kind == kind && label == selected)
    {
        let _ = writeln!(output, "[PASS] {friendly_name}: selected device resolves");
    } else {
        let _ = writeln!(
            output,
            "[WARN] {friendly_name}: selected device is not currently available"
        );
    }
}

pub fn desktop_entry(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Wondershot (GPUI)\n\
         Comment=Screenshot & screen-recording with annotation\n\
         Exec={} %U\nIcon={DESKTOP_ID}\nTerminal=false\n\
         Categories=Utility;Graphics;\nStartupNotify=true\n\
         X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n\
         MimeType=x-scheme-handler/wondershot;\n",
        desktop_exec(executable),
    )
}

fn desktop_exec(executable: &Path) -> String {
    let executable = executable.to_string_lossy();
    format!(
        "\"{}\"",
        executable.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

fn xdg_data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".local")
                .join("share")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_install_writes_callback_capable_desktop_entry_to_fixture() {
        let fixture = tempfile::tempdir().unwrap();
        let executable = fixture.path().join("Wondershot GPUI");
        std::fs::write(&executable, b"fixture").unwrap();

        let installed = install_desktop_into(&executable, fixture.path(), false).unwrap();
        assert_eq!(
            installed,
            fixture
                .path()
                .join("applications/io.github.jackmusick.wondershot.gpui.desktop")
        );
        let entry = std::fs::read_to_string(installed).unwrap();
        assert!(entry.contains("Exec=\""));
        assert!(entry.contains(" %U\n"));
        assert!(entry.contains("MimeType=x-scheme-handler/wondershot;"));
        assert!(entry.contains("X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2"));
    }

    #[test]
    fn headless_handler_only_claims_desktop_diagnostics() {
        let output = handle(&wondershot_core::cli::CliAction::SelfCheck, "0.2.6");
        assert!(output.is_some());
        assert!(handle(&wondershot_core::cli::CliAction::Capture, "0.2.6").is_none());
    }
}
