//! Native outbound file drag support.
//!
//! GPUI has native *inbound* file drop support, but not an outbound drag API.
//! This module keeps that platform work at the edge: Cocoa/Win32 use `drag-rs`
//! against GPUI's `raw-window-handle`, while X11 runs a complete XDND source on
//! a separate X connection. Wayland deliberately reports an error: starting a
//! `wl_data_device` drag requires the serial for the originating pointer press,
//! which GPUI does not expose to application code.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use async_channel::{Receiver, TryRecvError};
use gpui::Window;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOutcome {
    Dropped,
    Cancelled,
}

/// An in-flight native drag. On X11 it owns no GUI resources and can be
/// polled from the GPUI timer; macOS/Windows finish before `start` returns.
pub struct DragSession {
    completion: Receiver<Result<DragOutcome, String>>,
}

impl DragSession {
    #[cfg(test)]
    pub fn completed_for_test(outcome: DragOutcome) -> Self {
        let (sender, completion) = async_channel::bounded(1);
        sender.try_send(Ok(outcome)).unwrap();
        Self { completion }
    }

    /// Return the result when the native drag finishes, otherwise `Ok(None)`.
    pub fn try_finish(&self) -> Result<Option<DragOutcome>, String> {
        match self.completion.try_recv() {
            Ok(result) => result.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Closed) => Err("native drag stopped without a result".into()),
        }
    }

    pub async fn wait(&self) -> Result<DragOutcome, String> {
        self.completion
            .recv()
            .await
            .map_err(|_| "native drag stopped without a result".to_string())?
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsStr, fs};

    use super::{stage_wayland_file, wayland_session_from};

    #[test]
    fn detects_wayland_when_display_or_socket_is_available() {
        assert!(!wayland_session_from(None, None));
        assert!(wayland_session_from(Some(OsStr::new("wayland-0")), None));
        assert!(wayland_session_from(None, Some(OsStr::new("3"))));
        assert!(!wayland_session_from(
            Some(OsStr::new("")),
            Some(OsStr::new(""))
        ));
    }

    #[test]
    fn staging_copy_survives_a_receiver_move_without_touching_source() {
        let source_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("capture file.png");
        let original_bytes = b"wondershot staged outbound drag";
        fs::write(&source, original_bytes).unwrap();

        let (staging, staged) = stage_wayland_file(&source).unwrap();
        assert_eq!(staged.file_name(), source.file_name());
        assert_ne!(staging.path(), source_dir.path());
        assert_eq!(fs::read(&staged).unwrap(), original_bytes);

        let received = source_dir.path().join("receiver-copy.png");
        fs::rename(&staged, &received).unwrap();

        assert_eq!(fs::read(&received).unwrap(), original_bytes);
        assert_eq!(fs::read(&source).unwrap(), original_bytes);
    }
}

/// Whether this process is connected to a Wayland compositor.
///
/// `WAYLAND_SOCKET` is used by launchers that pass an already-open Wayland
/// socket instead of naming it with `WAYLAND_DISPLAY`.
pub fn wayland_session() -> bool {
    wayland_session_from(
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("WAYLAND_SOCKET").as_deref(),
    )
}

fn wayland_session_from(wayland_display: Option<&OsStr>, wayland_socket: Option<&OsStr>) -> bool {
    [wayland_display, wayland_socket]
        .into_iter()
        .flatten()
        .any(|value| !value.is_empty())
}

/// Make a private copy of a file for a Wayland drag session.
///
/// Wayland receivers may negotiate a move action even when the source offers
/// copy. Holding this directory for the lifetime of the native drag means a
/// receiver can only move the staged copy, never the capture in its library.
pub fn stage_wayland_file(source: &Path) -> Result<(tempfile::TempDir, PathBuf), String> {
    let file_name = source
        .file_name()
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "could not determine a filename for this drag".to_string())?;
    let source = std::fs::canonicalize(source)
        .map_err(|error| format!("could not stage this file for drag: {error}"))?;
    if !source.is_file() {
        return Err("only existing files can be staged for dragging".into());
    }
    let staging = tempfile::Builder::new()
        .prefix("wondershot-wayland-dnd-")
        .tempdir()
        .map_err(|error| format!("could not create private drag staging: {error}"))?;
    let staged = staging.path().join(file_name);
    std::fs::copy(&source, &staged)
        .map_err(|error| format!("could not stage this file for drag: {error}"))?;
    Ok((staging, staged))
}

/// Begin a drag of a real existing file. Call this only after the app's
/// pointer-move threshold has been crossed; it does not synthesize a click.
pub fn start(path: impl AsRef<Path>, window: &Window) -> Result<DragSession, String> {
    let path = std::fs::canonicalize(path.as_ref())
        .map_err(|error| format!("could not drag this file: {error}"))?;
    if !path.is_file() {
        return Err("only existing files can be dragged out".into());
    }
    platform::start(path, window)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{
        os::unix::ffi::OsStrExt,
        thread,
        time::{Duration, Instant},
    };

    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::{
        CURRENT_TIME, NONE,
        connection::Connection,
        protocol::{
            Event,
            xproto::{
                Atom, AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt as _,
                CreateWindowAux, EventMask, GrabMode, KeyButMask, PropMode, SelectionNotifyEvent,
                Window, WindowClass,
            },
        },
        rust_connection::RustConnection,
    };

    use super::{DragOutcome, DragSession};
    use std::path::{Path, PathBuf};

    #[derive(Clone, Copy)]
    struct Atoms {
        aware: Atom,
        enter: Atom,
        leave: Atom,
        position: Atom,
        drop: Atom,
        finished: Atom,
        selection: Atom,
        action_copy: Atom,
        uri_list: Atom,
    }

    pub(super) fn start(path: PathBuf, _window: &gpui::Window) -> Result<DragSession, String> {
        // GPUI 0.2.2's public X11 `HasWindowHandle` implementation panics,
        // but XDND does not need the GPUI XID: our proxy input-only window is
        // the protocol source and owns the selection. Do not touch that API.
        if super::wayland_session() || std::env::var_os("DISPLAY").is_none() {
            return Err(
                "outbound file drag is not yet available for GPUI Wayland windows; use an X11 session"
                    .into(),
            );
        }
        let (sender, completion) = async_channel::bounded(1);
        thread::Builder::new()
            .name("wondershot-xdnd".into())
            .spawn(move || {
                // The receiver only needs one terminal result. Dropping a
                // Gallery during a drag simply drops the result harmlessly.
                let _ = sender.send_blocking(run(path));
            })
            .map_err(|error| format!("could not start X11 drag: {error}"))?;
        Ok(DragSession { completion })
    }

    fn run(path: PathBuf) -> Result<DragOutcome, String> {
        let (connection, screen_index) = RustConnection::connect(None)
            .map_err(|error| format!("could not connect to X11 for drag: {error}"))?;
        let root = connection.setup().roots[screen_index].root;
        let source = connection
            .generate_id()
            .map_err(|error| format!("could not allocate X11 drag source: {error}"))?;
        connection
            .create_window(
                0,
                source,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .map_err(|error| format!("could not create X11 drag source: {error}"))?;
        connection
            .map_window(source)
            .map_err(|error| format!("could not map X11 drag source: {error}"))?;

        let atoms = Atoms::load(&connection)?;
        let uri_list = file_uri_list(&path);
        connection
            .set_selection_owner(source, atoms.selection, CURRENT_TIME)
            .map_err(|error| format!("could not own X11 drag selection: {error}"))?;
        let pointer = connection
            .grab_pointer(
                false,
                root,
                EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                NONE,
                CURRENT_TIME,
            )
            .map_err(|error| format!("could not request X11 pointer grab for drag: {error}"))?
            .reply()
            .map_err(|error| format!("could not request X11 pointer grab for drag: {error}"))?;
        connection.flush().map_err(|error| error.to_string())?;

        // GPUI owns an implicit grab from the initiating press, so a second
        // grab is normally AlreadyGrabbed. Polling the global pointer still
        // gives this independent XDND source the exact position and Button1
        // state without competing with GPUI's internal drag bookkeeping.
        let outcome = if pointer.status == x11rb::protocol::xproto::GrabStatus::SUCCESS {
            drag_loop(&connection, root, source, atoms, &uri_list)
        } else {
            polling_drag_loop(&connection, root, source, atoms, &uri_list)
        };
        cleanup(&connection, source);
        outcome
    }

    fn drag_loop(
        connection: &RustConnection,
        root: Window,
        source: Window,
        atoms: Atoms,
        uri_list: &[u8],
    ) -> Result<DragOutcome, String> {
        let mut target = None;
        let mut dropped_at: Option<Instant> = None;
        loop {
            let event = if dropped_at.is_some() {
                match connection
                    .poll_for_event()
                    .map_err(|error| error.to_string())?
                {
                    Some(event) => event,
                    None => {
                        if dropped_at.is_some_and(|then| then.elapsed() > Duration::from_secs(8)) {
                            return Ok(DragOutcome::Cancelled);
                        }
                        thread::sleep(Duration::from_millis(12));
                        continue;
                    }
                }
            } else {
                connection
                    .wait_for_event()
                    .map_err(|error| format!("X11 drag event failed: {error}"))?
            };
            match event {
                Event::MotionNotify(event) => {
                    let next = drop_target(connection, root, atoms.aware)?;
                    if next != target {
                        if let Some(old) = target {
                            send(connection, old, atoms.leave, [source, 0, 0, 0, 0])?;
                        }
                        if let Some(new) = next {
                            // XDND version 5 and a single offered `text/uri-list` type.
                            send(
                                connection,
                                new,
                                atoms.enter,
                                [source, 5 << 24, atoms.uri_list, 0, 0],
                            )?;
                        }
                        target = next;
                    }
                    if let Some(target) = target {
                        let coordinates = pack_coordinates(event.root_x, event.root_y);
                        send(
                            connection,
                            target,
                            atoms.position,
                            [source, 0, coordinates, event.time, atoms.action_copy],
                        )?;
                    }
                }
                Event::ButtonRelease(event) => {
                    let next = drop_target(connection, root, atoms.aware)?;
                    if next != target {
                        if let Some(old) = target {
                            send(connection, old, atoms.leave, [source, 0, 0, 0, 0])?;
                        }
                        target = next;
                        if let Some(target) = target {
                            send(
                                connection,
                                target,
                                atoms.enter,
                                [source, 5 << 24, atoms.uri_list, 0, 0],
                            )?;
                        }
                    }
                    let Some(target) = target else {
                        return Ok(DragOutcome::Cancelled);
                    };
                    send(
                        connection,
                        target,
                        atoms.drop,
                        [source, 0, event.time, 0, 0],
                    )?;
                    dropped_at = Some(Instant::now());
                }
                Event::SelectionRequest(request) => {
                    respond_to_selection(connection, atoms, uri_list, request)?;
                }
                Event::ClientMessage(message) if message.type_ == atoms.finished => {
                    let data = message.data.as_data32();
                    if data[0] == source {
                        return Ok(if data[1] & 1 == 1 {
                            DragOutcome::Dropped
                        } else {
                            DragOutcome::Cancelled
                        });
                    }
                }
                _ => {}
            }
        }
    }

    /// Run an XDND source alongside another client's active X pointer grab.
    /// This is the normal GPUI path: the toolkit needs the original grab to
    /// maintain its drag preview, while this connection supplies only XDND.
    fn polling_drag_loop(
        connection: &RustConnection,
        root: Window,
        source: Window,
        atoms: Atoms,
        uri_list: &[u8],
    ) -> Result<DragOutcome, String> {
        let mut target = None;
        let mut previous_position = None;
        loop {
            while let Some(event) = connection
                .poll_for_event()
                .map_err(|error| error.to_string())?
            {
                if let Event::SelectionRequest(request) = event {
                    respond_to_selection(connection, atoms, uri_list, request)?;
                }
            }

            let pointer = connection
                .query_pointer(root)
                .map_err(|error| error.to_string())?
                .reply()
                .map_err(|error| error.to_string())?;
            let next = drop_target(connection, root, atoms.aware)?;
            if next != target {
                if let Some(old) = target {
                    send(connection, old, atoms.leave, [source, 0, 0, 0, 0])?;
                }
                if let Some(new) = next {
                    send(
                        connection,
                        new,
                        atoms.enter,
                        [source, 5 << 24, atoms.uri_list, 0, 0],
                    )?;
                }
                target = next;
                previous_position = None;
            }
            let position = (pointer.root_x, pointer.root_y);
            if let Some(target) = target.filter(|_| previous_position != Some(position)) {
                send(
                    connection,
                    target,
                    atoms.position,
                    [
                        source,
                        0,
                        pack_coordinates(pointer.root_x, pointer.root_y),
                        CURRENT_TIME,
                        atoms.action_copy,
                    ],
                )?;
                previous_position = Some(position);
            }
            if !pointer.mask.contains(KeyButMask::BUTTON1) {
                let Some(target) = target else {
                    return Ok(DragOutcome::Cancelled);
                };
                send(
                    connection,
                    target,
                    atoms.drop,
                    [source, 0, CURRENT_TIME, 0, 0],
                )?;
                return wait_for_finished(connection, source, atoms, uri_list);
            }
            thread::sleep(Duration::from_millis(12));
        }
    }

    fn wait_for_finished(
        connection: &RustConnection,
        source: Window,
        atoms: Atoms,
        uri_list: &[u8],
    ) -> Result<DragOutcome, String> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if Instant::now() >= deadline {
                return Ok(DragOutcome::Cancelled);
            }
            match connection
                .poll_for_event()
                .map_err(|error| error.to_string())?
            {
                Some(Event::SelectionRequest(request)) => {
                    respond_to_selection(connection, atoms, uri_list, request)?;
                }
                Some(Event::ClientMessage(message)) if message.type_ == atoms.finished => {
                    let data = message.data.as_data32();
                    if data[0] == source {
                        return Ok(if data[1] & 1 == 1 {
                            DragOutcome::Dropped
                        } else {
                            DragOutcome::Cancelled
                        });
                    }
                }
                Some(_) => {}
                None => thread::sleep(Duration::from_millis(12)),
            }
        }
    }

    fn drop_target(
        connection: &RustConnection,
        root: Window,
        aware: Atom,
    ) -> Result<Option<Window>, String> {
        let mut window = connection
            .query_pointer(root)
            .map_err(|error| error.to_string())?
            .reply()
            .map_err(|error| error.to_string())?
            .child;
        if window == NONE {
            return Ok(None);
        }
        // The pointer may initially hit a decoration/child. Walk ancestors to
        // find the nearest XdndAware client window.
        loop {
            if is_xdnd_aware(connection, window, aware)? {
                return Ok(Some(window));
            }
            let parent = connection
                .query_tree(window)
                .map_err(|error| error.to_string())?
                .reply()
                .map_err(|error| error.to_string())?
                .parent;
            if parent == NONE || parent == root {
                return Ok(None);
            }
            window = parent;
        }
    }

    fn is_xdnd_aware(
        connection: &RustConnection,
        window: Window,
        aware: Atom,
    ) -> Result<bool, String> {
        let reply = connection
            .get_property(false, window, aware, AtomEnum::ANY, 0, 1)
            .map_err(|error| error.to_string())?
            .reply()
            .map_err(|error| error.to_string())?;
        Ok(reply.value_len > 0)
    }

    fn respond_to_selection(
        connection: &RustConnection,
        atoms: Atoms,
        uri_list: &[u8],
        request: x11rb::protocol::xproto::SelectionRequestEvent,
    ) -> Result<(), String> {
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        if request.selection == atoms.selection && request.target == atoms.uri_list {
            connection
                .change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    request.target,
                    uri_list,
                )
                .map_err(|error| format!("could not provide X11 drag data: {error}"))?;
        }
        let event = SelectionNotifyEvent {
            response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if request.selection == atoms.selection && request.target == atoms.uri_list {
                property
            } else {
                NONE
            },
        };
        connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, event)
            .map_err(|error| format!("could not complete X11 drag selection: {error}"))?;
        connection.flush().map_err(|error| error.to_string())
    }

    fn send(
        connection: &RustConnection,
        target: Window,
        kind: Atom,
        data: [u32; 5],
    ) -> Result<(), String> {
        let event = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: target,
            type_: kind,
            data: ClientMessageData::from(data),
        };
        connection
            .send_event(false, target, EventMask::NO_EVENT, event)
            .map_err(|error| format!("could not send X11 drag message: {error}"))?;
        connection.flush().map_err(|error| error.to_string())
    }

    fn cleanup(connection: &RustConnection, source: Window) {
        let _ = connection.ungrab_pointer(CURRENT_TIME);
        let _ = connection.set_selection_owner(NONE, AtomEnum::NONE.into(), CURRENT_TIME);
        let _ = connection.destroy_window(source);
        let _ = connection.flush();
    }

    impl Atoms {
        fn load(connection: &RustConnection) -> Result<Self, String> {
            Ok(Self {
                aware: atom(connection, b"XdndAware")?,
                enter: atom(connection, b"XdndEnter")?,
                leave: atom(connection, b"XdndLeave")?,
                position: atom(connection, b"XdndPosition")?,
                drop: atom(connection, b"XdndDrop")?,
                finished: atom(connection, b"XdndFinished")?,
                selection: atom(connection, b"XdndSelection")?,
                action_copy: atom(connection, b"XdndActionCopy")?,
                uri_list: atom(connection, b"text/uri-list")?,
            })
        }
    }

    fn atom(connection: &RustConnection, name: &[u8]) -> Result<Atom, String> {
        connection
            .intern_atom(false, name)
            .map_err(|error| error.to_string())?
            .reply()
            .map(|reply| reply.atom)
            .map_err(|error| error.to_string())
    }

    fn pack_coordinates(x: i16, y: i16) -> u32 {
        (u32::from(x as u16) << 16) | u32::from(y as u16)
    }

    fn file_uri_list(path: &Path) -> Vec<u8> {
        let mut uri = b"file://".to_vec();
        for &byte in path.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
                uri.push(byte);
            } else {
                uri.extend_from_slice(format!("%{byte:02X}").as_bytes());
            }
        }
        uri.extend_from_slice(b"\r\n");
        uri
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn uri_list_is_file_uri_with_escaped_bytes() {
            assert_eq!(
                file_uri_list(Path::new("/tmp/a b#c.png")),
                b"file:///tmp/a%20b%23c.png\r\n"
            );
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod platform {
    use super::{DragOutcome, DragSession};
    use std::path::PathBuf;

    // Valid 1x1 transparent PNG used only as the system drag preview.
    const PREVIEW: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDAT\x08\xd7c\xf8\xff\xff?\0\x05\xfe\x02\xfe\xdc\xccY\xe7\0\0\0\0IEND\xaeB`\x82";

    pub(super) fn start(path: PathBuf, window: &gpui::Window) -> Result<DragSession, String> {
        let (sender, completion) = async_channel::bounded(1);
        drag::start_drag(
            window,
            drag::DragItem::Files(vec![path]),
            drag::Image::Raw(PREVIEW.to_vec()),
            move |result, _| {
                let outcome = match result {
                    drag::DragResult::Dropped => DragOutcome::Dropped,
                    drag::DragResult::Cancel => DragOutcome::Cancelled,
                };
                let _ = sender.try_send(Ok(outcome));
            },
            drag::Options::default(),
        )
        .map_err(|error| format!("could not start native file drag: {error}"))?;
        Ok(DragSession { completion })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod platform {
    use super::DragSession;
    use std::path::PathBuf;

    pub(super) fn start(_path: PathBuf, _window: &gpui::Window) -> Result<DragSession, String> {
        Err("outbound file drag is unsupported on this platform".into())
    }
}
