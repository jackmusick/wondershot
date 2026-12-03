//! Process ownership, CLI forwarding, and global-capture shortcut support.
//!
//! This module is intentionally independent of GPUI. Start it before opening
//! the first window, then forward [`DesktopIntegration::listen`] actions into
//! the GPUI event loop. A second `wondershot-gpui` process forwards its parsed
//! [`CliAction`] and exits, while a system shortcut can safely execute
//! `wondershot-gpui --capture` on Wayland where in-process global shortcuts are
//! compositor-owned.

use std::{
    collections::hash_map::DefaultHasher,
    fmt,
    hash::{Hash, Hasher},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use interprocess::local_socket::{GenericFilePath, ListenerOptions, Stream, ToFsName, prelude::*};
use wondershot_core::cli::{self, CliAction};

const PROTOCOL_MAGIC: [u8; 4] = *b"WGP1";
const MAX_ARGS: usize = 128;
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_millis(400);

/// Distinguishes GPUI's private endpoint from Tauri's singleton endpoint and
/// scopes a scratch launch to the selected configuration/library.
#[derive(Debug, Clone)]
pub struct DesktopState {
    config_path: PathBuf,
    runtime_dir: PathBuf,
}

impl DesktopState {
    /// Uses `$XDG_RUNTIME_DIR/wondershot-gpui` when available. Otherwise macOS
    /// uses its per-user temporary directory, and other platforms use a private
    /// sibling of the active configuration.
    pub fn for_config(config_path: impl Into<PathBuf>) -> Result<Self, DesktopError> {
        let config_path = identity_path(config_path.into())?;
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .map(|path| path.join("wondershot-gpui"))
            .unwrap_or_else(|| default_runtime_dir(&config_path));
        Ok(Self {
            config_path,
            runtime_dir,
        })
    }

    /// Test and sandbox entry point. The directory is made private (0700 on
    /// Unix), so another local user cannot create or read a forwarded action.
    pub fn with_runtime_dir(
        config_path: impl Into<PathBuf>,
        runtime_dir: impl Into<PathBuf>,
    ) -> Result<Self, DesktopError> {
        Ok(Self {
            config_path: identity_path(config_path.into())?,
            runtime_dir: runtime_dir.into(),
        })
    }

    pub fn endpoint_path(&self) -> Result<PathBuf, DesktopError> {
        ensure_private_runtime_dir(&self.runtime_dir)?;
        let mut hasher = DefaultHasher::new();
        "io.github.jackmusick.wondershot.gpui".hash(&mut hasher);
        self.config_path.hash(&mut hasher);
        let prefix = if cfg!(target_os = "macos") {
            ""
        } else {
            "wondershot-gpui-"
        };
        let path = self
            .runtime_dir
            .join(format!("{prefix}{:016x}.sock", hasher.finish()));
        // Unix domain sockets reserve a small, platform-dependent path budget.
        // Fail safely instead of silently using a less isolated global name.
        if path.to_string_lossy().len() > 96 {
            return Err(DesktopError::new(
                "GPUI singleton endpoint path is too long",
            ));
        }
        Ok(path)
    }
}

#[cfg(target_os = "macos")]
fn default_runtime_dir(_config_path: &Path) -> PathBuf {
    std::env::temp_dir().join("wondershot-gpui")
}

#[cfg(not(target_os = "macos"))]
fn default_runtime_dir(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".wondershot-gpui-runtime")
}

/// Result of attempting to own this GPUI configuration's singleton endpoint.
pub enum DesktopAcquire {
    Primary(DesktopIntegration),
    /// The initial action reached the existing primary. The caller should exit
    /// without creating a second GPUI window.
    Forwarded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyStatus {
    Registered(String),
    /// Nonfatal: Wayland deliberately reserves global shortcut registration to
    /// the compositor. Bind `wondershot-gpui --capture` in desktop settings.
    Unavailable(String),
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopError(String);

impl DesktopError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for DesktopError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for DesktopError {}

/// Owns the singleton listener and, where the platform permits it, one global
/// capture shortcut. Drop removes only this verified endpoint.
pub struct DesktopIntegration {
    state: DesktopState,
    actions: Option<Receiver<CliAction>>,
    shutdown: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
    hotkey: Option<NativeHotkey>,
}

impl DesktopIntegration {
    #[cfg(test)]
    pub fn for_test(config: &Path) -> Self {
        Self {
            state: DesktopState::for_config(config).unwrap(),
            actions: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            listener_thread: None,
            hotkey: None,
        }
    }

    /// Bind the endpoint, or forward `initial_action` to the current owner.
    /// The ownership race is safe: an occupied endpoint is always probed before
    /// stale cleanup, and cleanup is permitted only under the private runtime
    /// directory derived from this configuration.
    pub fn acquire(
        state: DesktopState,
        initial_action: CliAction,
        hotkey: &str,
    ) -> Result<(DesktopAcquire, HotkeyStatus), DesktopError> {
        let endpoint = state.endpoint_path()?;
        let listener = match create_listener(&endpoint) {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                match send_to_endpoint(&endpoint, initial_action.clone()) {
                    Ok(()) => {
                        return Ok((
                            DesktopAcquire::Forwarded,
                            HotkeyStatus::Unavailable("owned by the existing GPUI process".into()),
                        ));
                    }
                    Err(forward_error) if is_stale_endpoint_error(&forward_error) => {
                        remove_stale_endpoint(&state, &endpoint)?;
                        create_listener(&endpoint).map_err(|error| {
                            DesktopError::new(format!(
                                "could not claim the stale GPUI endpoint: {error}"
                            ))
                        })?
                    }
                    Err(forward_error) => {
                        return Err(DesktopError::new(format!(
                            "another GPUI instance owns the endpoint but could not receive the CLI action: {forward_error}"
                        )));
                    }
                }
            }
            Err(error) => {
                return Err(DesktopError::new(format!(
                    "could not bind GPUI singleton endpoint: {error}"
                )));
            }
        };

        let (sender, actions) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let listener_shutdown = Arc::clone(&shutdown);
        let listener_thread = thread::Builder::new()
            .name("wondershot-gpui-cli".into())
            .spawn(move || listen_loop(listener, sender, listener_shutdown))
            .map_err(|error| {
                DesktopError::new(format!("could not start GPUI CLI listener: {error}"))
            })?;

        let (hotkey, hotkey_status) = match NativeHotkey::start(hotkey, &shutdown, &endpoint) {
            Ok(result) => result,
            Err(error) => {
                shutdown.store(true, Ordering::SeqCst);
                let _ = connect(&endpoint);
                let _ = listener_thread.join();
                let _ = remove_socket_if_socket(&endpoint);
                return Err(error);
            }
        };
        Ok((
            DesktopAcquire::Primary(Self {
                state,
                actions: Some(actions),
                shutdown,
                listener_thread: Some(listener_thread),
                hotkey,
            }),
            hotkey_status,
        ))
    }

    /// Receive actions forwarded by a secondary invocation or the native
    /// hotkey. The receiving side owns UI dispatch; this layer never inspects
    /// files or emits user data itself.
    pub fn listen(&self) -> Option<&Receiver<CliAction>> {
        self.actions.as_ref()
    }

    /// Transfer the event channel into a bridge owned by the GPUI app. This is
    /// single-use by design: `std::sync::mpsc::Receiver` has exactly one
    /// consumer, while this handle must remain on the GUI thread for shortcut
    /// ownership and clean singleton teardown.
    pub fn take_actions(&mut self) -> Receiver<CliAction> {
        self.actions
            .take()
            .expect("GPUI desktop actions were already taken")
    }

    /// Forward a parsed CLI action to the current primary for this exact
    /// configuration. It never falls back to a global Tauri endpoint.
    pub fn forward(state: &DesktopState, action: CliAction) -> Result<(), DesktopError> {
        let endpoint = state.endpoint_path()?;
        send_to_endpoint(&endpoint, action).map_err(|error| {
            DesktopError::new(format!("could not forward GPUI CLI action: {error}"))
        })
    }

    /// Replace the native capture shortcut while retaining the current one if
    /// registration fails. On Wayland this returns `Unavailable` so callers can
    /// show the system-shortcut guidance without treating it as an app failure.
    pub fn update_capture_hotkey(&self, shortcut: &str) -> HotkeyStatus {
        if let Err(error) = parse_hotkey(shortcut) {
            return HotkeyStatus::Rejected(error);
        }
        match self.hotkey.as_ref() {
            Some(hotkey) => hotkey.update(shortcut),
            None => hotkey_unavailable_status(),
        }
    }

    pub fn endpoint_path(&self) -> Result<PathBuf, DesktopError> {
        self.state.endpoint_path()
    }
}

impl Drop for DesktopIntegration {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Wake `accept`; an empty payload is rejected by the worker.
        if let Ok(endpoint) = self.state.endpoint_path() {
            let _ = connect(&endpoint);
        }
        if let Some(thread) = self.listener_thread.take() {
            let _ = thread.join();
        }
        if let Ok(endpoint) = self.state.endpoint_path() {
            let _ = remove_socket_if_socket(&endpoint);
        }
    }
}

struct NativeHotkey {
    manager: GlobalHotKeyManager,
    current: Arc<Mutex<Option<HotKey>>>,
    shutdown: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
    action_thread: Option<JoinHandle<()>>,
}

impl NativeHotkey {
    fn start(
        shortcut: &str,
        shutdown: &Arc<AtomicBool>,
        endpoint: &Path,
    ) -> Result<(Option<Self>, HotkeyStatus), DesktopError> {
        if is_wayland() {
            return Ok((None, hotkey_unavailable_status()));
        }
        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => manager,
            Err(error) => return Ok((None, HotkeyStatus::Unavailable(error.to_string()))),
        };
        let current = Arc::new(Mutex::new(None::<HotKey>));
        let worker_shutdown = Arc::clone(shutdown);
        let worker_current = Arc::clone(&current);
        // `global-hotkey` owns its native event loop as needed (X11/Windows).
        // macOS creation occurs on the caller's main thread as documented by
        // the crate; this polling worker merely relays already-emitted events.
        let (hotkey_sender, hotkey_receiver) = mpsc::channel();
        let listener_thread = thread::Builder::new()
            .name("wondershot-gpui-hotkey".into())
            .spawn(move || {
                while !worker_shutdown.load(Ordering::SeqCst) {
                    match GlobalHotKeyEvent::receiver().recv_timeout(Duration::from_millis(120)) {
                        Ok(event) if event.state == HotKeyState::Pressed => {
                            let matches = worker_current
                                .lock()
                                .ok()
                                .and_then(|hotkey| *hotkey)
                                .is_some_and(|hotkey| hotkey.id() == event.id);
                            if matches {
                                let _ = hotkey_sender.send(());
                            }
                        }
                        _ => {}
                    }
                }
            })
            .map_err(|error| {
                DesktopError::new(format!("could not start global-hotkey relay: {error}"))
            })?;

        // The static global-hotkey receiver is not a suitable UI channel. A
        // second tiny relay converts presses into our ordinary CLI action
        // stream. It exits with the same shutdown flag.
        let action_shutdown = Arc::clone(shutdown);
        let endpoint_for_hotkey = endpoint.to_path_buf();
        let action_thread = thread::Builder::new()
            .name("wondershot-gpui-hotkey-action".into())
            .spawn(move || {
                while !action_shutdown.load(Ordering::SeqCst) {
                    match hotkey_receiver.recv_timeout(Duration::from_millis(120)) {
                        Ok(()) => {
                            // Routing through the singleton endpoint gives hotkey and
                            // second-instance CLI calls identical validation semantics.
                            let _ = send_to_endpoint(&endpoint_for_hotkey, CliAction::Capture);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|error| {
                DesktopError::new(format!("could not start hotkey action relay: {error}"))
            })?;

        let hotkey = Self {
            manager,
            current,
            shutdown: Arc::clone(shutdown),
            listener_thread: Some(listener_thread),
            action_thread: Some(action_thread),
        };
        let status = hotkey.update(shortcut);
        Ok((Some(hotkey), status))
    }

    fn update(&self, shortcut: &str) -> HotkeyStatus {
        let next = match parse_hotkey(shortcut) {
            Ok(next) => next,
            Err(error) => return HotkeyStatus::Rejected(error),
        };
        let mut current = match self.current.lock() {
            Ok(current) => current,
            Err(_) => return HotkeyStatus::Rejected("global-hotkey state is unavailable".into()),
        };
        if let Some(old) = *current {
            let _ = self.manager.unregister(old);
        }
        match self.manager.register(next) {
            Ok(()) => {
                *current = Some(next);
                HotkeyStatus::Registered(shortcut.into())
            }
            Err(error) => {
                // Best effort restore avoids silently losing a working shortcut
                // when the replacement is reserved by another application.
                if let Some(old) = *current {
                    let _ = self.manager.register(old);
                }
                HotkeyStatus::Rejected(error.to_string())
            }
        }
    }
}

impl Drop for NativeHotkey {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Ok(current) = self.current.lock()
            && let Some(hotkey) = *current
        {
            let _ = self.manager.unregister(hotkey);
        }
        if let Some(thread) = self.listener_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.action_thread.take() {
            let _ = thread.join();
        }
    }
}

fn hotkey_unavailable_status() -> HotkeyStatus {
    HotkeyStatus::Unavailable(
        "native global shortcuts are unavailable on Wayland; bind `wondershot-gpui --capture` in system settings".into(),
    )
}

fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|value| value.eq_ignore_ascii_case("wayland"))
}

fn parse_hotkey(shortcut: &str) -> Result<HotKey, String> {
    let normalized = shortcut
        .split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "print" | "prtsc" | "prtscr" | "printscreen" => "PrintScreen".into(),
            "win" | "windows" => "Meta".into(),
            "option" => "Alt".into(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("+");
    normalized
        .parse::<HotKey>()
        .map_err(|error| error.to_string())
}

fn listen_loop(
    listener: interprocess::local_socket::Listener,
    sender: Sender<CliAction>,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::SeqCst) {
        let Ok(mut stream) = listener.accept() else {
            continue;
        };
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let _ = stream.set_recv_timeout(Some(IO_TIMEOUT));
        if let Ok(action) = read_action(&mut stream) {
            let _ = sender.send(action);
        }
    }
}

fn create_listener(endpoint: &Path) -> std::io::Result<interprocess::local_socket::Listener> {
    ListenerOptions::new()
        .name(endpoint.to_fs_name::<GenericFilePath>()?)
        // Reclaiming/unlinking on bind races a living primary. We only remove a
        // stale endpoint after a refused connection and a private-dir check.
        .reclaim_name(false)
        .create_sync()
}

fn connect(endpoint: &Path) -> std::io::Result<Stream> {
    Stream::connect(endpoint.to_fs_name::<GenericFilePath>()?)
}

fn send_to_endpoint(endpoint: &Path, action: CliAction) -> std::io::Result<()> {
    let mut stream = connect(endpoint)?;
    let _ = stream.set_send_timeout(Some(IO_TIMEOUT));
    write_action(&mut stream, &action)
}

fn write_action(stream: &mut impl Write, action: &CliAction) -> std::io::Result<()> {
    let arguments = action_arguments(action);
    let mut payload = Vec::new();
    payload.extend_from_slice(&PROTOCOL_MAGIC);
    payload.extend_from_slice(&(arguments.len() as u16).to_be_bytes());
    for argument in arguments {
        let bytes = argument.as_bytes();
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "CLI argument is too large",
            ));
        }
        payload.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        payload.extend_from_slice(bytes);
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "CLI action is too large",
        ));
    }
    stream.write_all(&payload)
}

fn read_action(stream: &mut impl Read) -> std::io::Result<CliAction> {
    let mut magic = [0u8; 4];
    stream.read_exact(&mut magic)?;
    if magic != PROTOCOL_MAGIC {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unexpected GPUI CLI protocol",
        ));
    }
    let mut count = [0u8; 2];
    stream.read_exact(&mut count)?;
    let count = u16::from_be_bytes(count) as usize;
    if count > MAX_ARGS {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "too many forwarded CLI arguments",
        ));
    }
    let mut total = 6usize;
    let mut arguments = Vec::with_capacity(count);
    for _ in 0..count {
        let mut length = [0u8; 4];
        stream.read_exact(&mut length)?;
        let length = u32::from_be_bytes(length) as usize;
        total = total.checked_add(4 + length).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "CLI action overflows length",
            )
        })?;
        if total > MAX_PAYLOAD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "CLI action is too large",
            ));
        }
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes)?;
        arguments.push(String::from_utf8(bytes).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "CLI argument is not UTF-8")
        })?);
    }
    Ok(cli::parse_args(arguments))
}

fn action_arguments(action: &CliAction) -> Vec<String> {
    match action {
        CliAction::Launch => Vec::new(),
        CliAction::Capture => vec!["--capture".into()],
        CliAction::Fullscreen => vec!["--fullscreen".into()],
        CliAction::Edit(path) => vec!["--edit".into(), path.clone()],
        CliAction::Import(paths) => std::iter::once("--import".into())
            .chain(paths.iter().cloned())
            .collect(),
        CliAction::Quit => vec!["--quit".into()],
        CliAction::InstallDesktop => vec!["--install-desktop".into()],
        CliAction::Version => vec!["--version".into()],
        CliAction::SelfCheck => vec!["--self-check".into()],
        CliAction::MediaCheck => vec!["--media-check".into()],
        CliAction::OpenUrl(url) => vec![url.clone()],
    }
}

fn is_stale_endpoint_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
    )
}

fn remove_stale_endpoint(state: &DesktopState, endpoint: &Path) -> Result<(), DesktopError> {
    ensure_private_runtime_dir(&state.runtime_dir)?;
    remove_socket_if_socket(endpoint).map_err(|error| {
        DesktopError::new(format!("could not remove stale GPUI endpoint: {error}"))
    })
}

fn remove_socket_if_socket(endpoint: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        match std::fs::symlink_metadata(endpoint) {
            Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(endpoint),
            Ok(_) => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to remove a non-socket GPUI endpoint",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = endpoint;
        Ok(())
    }
}

fn ensure_private_runtime_dir(directory: &Path) -> Result<(), DesktopError> {
    std::fs::create_dir_all(directory).map_err(|error| {
        DesktopError::new(format!("could not create GPUI runtime directory: {error}"))
    })?;
    let metadata = std::fs::symlink_metadata(directory).map_err(|error| {
        DesktopError::new(format!("could not inspect GPUI runtime directory: {error}"))
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(DesktopError::new(
            "GPUI runtime path must be a real directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| DesktopError::new(format!("could not secure GPUI runtime directory: {error}")),
        )?;
    }
    Ok(())
}

fn identity_path(path: PathBuf) -> Result<PathBuf, DesktopError> {
    if path.exists() {
        return std::fs::canonicalize(path).map_err(|error| {
            DesktopError::new(format!("could not canonicalize GPUI config path: {error}"))
        });
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = std::fs::canonicalize(parent).map_err(|error| {
        DesktopError::new(format!(
            "could not canonicalize GPUI config directory: {error}"
        ))
    })?;
    Ok(parent.join(path.file_name().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_actions_round_trip_without_shell_interpretation() {
        let actions = [
            CliAction::Capture,
            CliAction::Edit("/tmp/odd\nname.png".into()),
            CliAction::Import(vec!["a.png".into(), "b;not-a-shell.png".into()]),
        ];
        for action in actions {
            let mut bytes = Vec::new();
            write_action(&mut bytes, &action).unwrap();
            assert_eq!(read_action(&mut bytes.as_slice()).unwrap(), action);
        }
    }

    #[test]
    fn endpoints_are_distinct_for_scratch_configurations() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().join("runtime");
        let first =
            DesktopState::with_runtime_dir(directory.path().join("one.conf"), &runtime).unwrap();
        let second =
            DesktopState::with_runtime_dir(directory.path().join("two.conf"), &runtime).unwrap();
        assert_ne!(
            first.endpoint_path().unwrap(),
            second.endpoint_path().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn stale_socket_is_removed_only_after_a_refused_probe() {
        let directory = tempfile::tempdir().unwrap();
        let state = DesktopState::with_runtime_dir(
            directory.path().join("scratch.conf"),
            directory.path().join("runtime"),
        )
        .unwrap();
        let endpoint = state.endpoint_path().unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&endpoint).unwrap();
        drop(listener);
        assert!(endpoint.exists());
        assert!(DesktopIntegration::forward(&state, CliAction::Capture).is_err());
        remove_stale_endpoint(&state, &endpoint).unwrap();
        assert!(!endpoint.exists());
    }

    #[cfg(unix)]
    #[test]
    fn secondary_invocation_forwards_to_its_matching_primary() {
        let directory = tempfile::tempdir().unwrap();
        let state = DesktopState::with_runtime_dir(
            directory.path().join("scratch.conf"),
            directory.path().join("runtime"),
        )
        .unwrap();
        let (first, _) =
            DesktopIntegration::acquire(state.clone(), CliAction::Launch, "Ctrl+Shift+S").unwrap();
        let DesktopAcquire::Primary(first) = first else {
            panic!("first process must own the endpoint");
        };
        let (second, _) =
            DesktopIntegration::acquire(state, CliAction::Capture, "Ctrl+Shift+S").unwrap();
        assert!(matches!(second, DesktopAcquire::Forwarded));
        assert_eq!(
            first
                .listen()
                .unwrap()
                .recv_timeout(Duration::from_secs(1))
                .unwrap(),
            CliAction::Capture
        );
    }

    #[test]
    fn settings_hotkey_spelling_is_accepted() {
        assert!(parse_hotkey("Ctrl+Shift+S").is_ok());
        assert!(parse_hotkey("Ctrl+Shift+Print").is_ok());
    }
}
