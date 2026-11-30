//! Native status-notifier integration for the GPUI application.
//!
//! Keep [`TrayMount`] alive for as long as the application should expose a
//! tray item. The tray never touches GPUI state directly: callbacks only send
//! a small [`TrayAction`] over the caller-provided channel.

use std::{fmt, sync::mpsc::Sender};

#[cfg(target_os = "linux")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Actions emitted by native tray menus and primary activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    RecordToggle,
    Open,
    Quit,
}

/// The owned native tray registration.
///
/// On Linux this owns the SNI service handle. On macOS and Windows it owns a
/// `tray-icon` status item created on GPUI's native event-loop thread.
pub struct TrayMount {
    #[cfg(target_os = "linux")]
    _handle: ksni::blocking::Handle<WonderShotTray>,
    #[cfg(target_os = "linux")]
    available: Arc<AtomicBool>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    _native: NativeTray,
}

/// A recoverable tray setup failure. The rest of the desktop application can
/// continue without a status notifier host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayError(String);

impl TrayError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for TrayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for TrayError {}

impl TrayMount {
    /// Register the native tray item.
    ///
    /// On Linux, this registers an SNI service but does not by itself prove a
    /// desktop watcher is present to render it. Use [`Self::is_available`]
    /// before deciding that hiding the only application window is recoverable.
    ///
    /// On macOS and Windows, call this from GPUI's UI thread after its native
    /// event loop has started. Native menu/click events are bridged to
    /// `actions` on worker threads.
    pub fn new(actions: Sender<TrayAction>) -> Result<Self, TrayError> {
        #[cfg(target_os = "linux")]
        {
            use ksni::blocking::TrayMethods as _;

            // `spawn` completes its initial registration synchronously. The
            // tray flips this to false before returning when the watcher is
            // missing, then tracks later watcher owner changes.
            let available = Arc::new(AtomicBool::new(true));
            let handle = WonderShotTray::new(actions, Arc::clone(&available))
                // A session can begin before its panel has registered an SNI
                // watcher. Keep trying instead of making app startup depend
                // on that optional desktop component.
                .assume_sni_available(true)
                .spawn()
                .map_err(|error| TrayError::new(format!("could not mount Linux tray: {error}")))?;
            return Ok(Self {
                _handle: handle,
                available,
            });
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            return NativeTray::new(actions).map(|native| Self { _native: native });
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = actions;
            Err(TrayError::new(
                "native tray support is unavailable on this platform",
            ))
        }
    }

    /// Whether a native host is currently expected to render the tray item.
    /// Linux updates this with KSNIs watcher lifecycle callbacks; macOS and
    /// Windows report true after their native status item mounted.
    pub fn is_available(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            return self.available.load(Ordering::Acquire);
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            return true;
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            false
        }
    }
}

#[cfg(target_os = "linux")]
struct WonderShotTray {
    actions: Sender<TrayAction>,
    available: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
impl WonderShotTray {
    fn new(actions: Sender<TrayAction>, available: Arc<AtomicBool>) -> Self {
        Self { actions, available }
    }

    fn send(&self, action: TrayAction) {
        // The GUI command bridge owns policy and shutdown. A disconnected
        // receiver only means the application is already exiting.
        let _ = self.actions.send(action);
    }
}

#[cfg(target_os = "linux")]
impl ksni::Tray for WonderShotTray {
    fn id(&self) -> String {
        "io.github.jackmusick.wondershot.gpui".into()
    }

    fn title(&self) -> String {
        "WonderShot".into()
    }

    fn icon_name(&self) -> String {
        "wondershot".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        tray_icon_pixmap()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayAction::Open);
    }

    fn watcher_online(&self) {
        self.available.store(true, Ordering::Release);
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.available.store(false, Ordering::Release);
        // Continue serving so an SNI watcher that appears later can register
        // the already-running item.
        true
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            ksni::menu::StandardItem {
                label: "Record / Stop".into(),
                activate: Box::new(|tray: &mut Self| tray.send(TrayAction::RecordToggle)),
                ..Default::default()
            }
            .into(),
            ksni::menu::StandardItem {
                label: "Open WonderShot".into(),
                activate: Box::new(|tray: &mut Self| tray.send(TrayAction::Open)),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            ksni::menu::StandardItem {
                label: "Quit".into(),
                activate: Box::new(|tray: &mut Self| tray.send(TrayAction::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Converts the existing Tauri 32px RGBA icon to SNI's ARGB byte order.
#[cfg(target_os = "linux")]
fn tray_icon_pixmap() -> Vec<ksni::Icon> {
    use image::GenericImageView as _;

    let Ok(image) = image::load_from_memory(include_bytes!("../../../src-tauri/icons/32x32.png"))
    else {
        // A missing/corrupt compile-time asset should not prevent captures or
        // the main window from working; hosts can still use `icon_name`.
        return Vec::new();
    };
    let (width, height) = image.dimensions();
    let mut data = image.into_rgba8().into_raw();
    for pixel in data.chunks_exact_mut(4) {
        pixel.rotate_right(1);
    }
    vec![ksni::Icon {
        width: width as i32,
        height: height as i32,
        data,
    }]
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct NativeTray {
    // Keeping this alive keeps the OS status item alive. Menu items are owned
    // by the menu attached to the icon.
    _icon: tray_icon::TrayIcon,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl NativeTray {
    fn new(actions: Sender<TrayAction>) -> Result<Self, TrayError> {
        use tray_icon::{
            Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
            menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
        };

        const RECORD_TOGGLE_ID: &str = "wondershot.record-toggle";
        const OPEN_ID: &str = "wondershot.open";
        const QUIT_ID: &str = "wondershot.quit";

        let record = MenuItem::with_id(RECORD_TOGGLE_ID, "Record / Stop", true, None);
        let open = MenuItem::with_id(OPEN_ID, "Open WonderShot", true, None);
        let quit = MenuItem::with_id(QUIT_ID, "Quit", true, None);
        let menu = Menu::new();
        menu.append(&record)
            .and_then(|_| menu.append(&PredefinedMenuItem::separator()))
            .and_then(|_| menu.append(&open))
            .and_then(|_| menu.append(&quit))
            .map_err(|error| TrayError::new(format!("could not build tray menu: {error}")))?;

        #[cfg(target_os = "macos")]
        let icon = native_tray_icon(include_bytes!("../../../src-tauri/icons/tray-template.png"))?;
        #[cfg(target_os = "windows")]
        let icon = native_tray_icon(include_bytes!("../../../src-tauri/icons/tray.png"))?;
        let icon = Icon::from_rgba(icon.0, icon.1, icon.2)
            .map_err(|error| TrayError::new(format!("could not load tray icon: {error}")))?;
        let icon = TrayIconBuilder::new()
            .with_id("io.github.jackmusick.wondershot.gpui")
            .with_tooltip("Wondershot")
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_icon_as_template(cfg!(target_os = "macos"))
            // Primary activation opens the app; the context menu remains on
            // secondary click as expected on Windows and macOS.
            .with_menu_on_left_click(false)
            .build()
            .map_err(|error| TrayError::new(format!("could not mount native tray: {error}")))?;
        let icon_id = icon.id().clone();

        let menu_actions = actions.clone();
        let menu_events = MenuEvent::receiver().clone();
        std::thread::spawn(move || {
            while let Ok(event) = menu_events.recv() {
                let action = match event.id().as_ref() {
                    RECORD_TOGGLE_ID => Some(TrayAction::RecordToggle),
                    OPEN_ID => Some(TrayAction::Open),
                    QUIT_ID => Some(TrayAction::Quit),
                    _ => None,
                };
                if let Some(action) = action {
                    if menu_actions.send(action).is_err() {
                        break;
                    }
                }
            }
        });

        let click_events = TrayIconEvent::receiver().clone();
        std::thread::spawn(move || {
            while let Ok(event) = click_events.recv() {
                let should_open = matches!(
                    event,
                    TrayIconEvent::Click {
                        ref id,
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } if id == &icon_id
                ) || matches!(
                    event,
                    TrayIconEvent::DoubleClick {
                        ref id,
                        button: MouseButton::Left,
                        ..
                    } if id == &icon_id
                );
                if should_open && actions.send(TrayAction::Open).is_err() {
                    break;
                }
            }
        });

        Ok(Self { _icon: icon })
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn native_tray_icon(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), TrayError> {
    use image::GenericImageView as _;

    let image = image::load_from_memory(bytes)
        .map_err(|error| TrayError::new(format!("could not decode tray icon: {error}")))?;
    let (width, height) = image.dimensions();
    Ok((image.into_rgba8().into_raw(), width, height))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn activate_standard_item(tray: &mut WonderShotTray, item: ksni::MenuItem<WonderShotTray>) {
        let ksni::MenuItem::Standard(item) = item else {
            panic!("expected a standard menu item");
        };
        (item.activate)(tray);
    }

    #[test]
    fn primary_activation_opens_the_app() {
        let (sender, receiver) = mpsc::channel();
        let mut tray = WonderShotTray::new(sender, Arc::new(AtomicBool::new(true)));

        ksni::Tray::activate(&mut tray, 0, 0);

        assert_eq!(receiver.recv().unwrap(), TrayAction::Open);
    }

    #[test]
    fn menu_forwards_record_toggle_open_and_quit() {
        let (sender, receiver) = mpsc::channel();
        let mut tray = WonderShotTray::new(sender, Arc::new(AtomicBool::new(true)));
        let mut menu = ksni::Tray::menu(&tray).into_iter();

        activate_standard_item(&mut tray, menu.next().unwrap());
        activate_standard_item(&mut tray, menu.next().unwrap());
        assert!(matches!(menu.next(), Some(ksni::MenuItem::Separator)));
        activate_standard_item(&mut tray, menu.next().unwrap());

        assert_eq!(receiver.recv().unwrap(), TrayAction::RecordToggle);
        assert_eq!(receiver.recv().unwrap(), TrayAction::Open);
        assert_eq!(receiver.recv().unwrap(), TrayAction::Quit);
    }

    #[test]
    fn watcher_callbacks_track_whether_a_linux_host_can_render_the_item() {
        let available = Arc::new(AtomicBool::new(true));
        let (sender, _) = mpsc::channel();
        let tray = WonderShotTray::new(sender, Arc::clone(&available));

        assert!(ksni::Tray::watcher_offline(&tray, ksni::OfflineReason::No));
        assert!(!available.load(Ordering::Acquire));
        ksni::Tray::watcher_online(&tray);
        assert!(available.load(Ordering::Acquire));
    }

    #[test]
    fn embedded_icon_is_a_valid_32px_argb_pixmap() {
        let icons = tray_icon_pixmap();

        assert_eq!(icons.len(), 1);
        assert_eq!((icons[0].width, icons[0].height), (32, 32));
        assert_eq!(icons[0].data.len(), 32 * 32 * 4);
    }
}
