//! Native capture and recording service for the GPUI shell.
//!
//! The service deliberately has no GPUI dependency.  Call its blocking methods
//! from a GPUI background task and use [`CaptureService::subscribe`] to bring
//! completion and recorder lifecycle events back to the UI thread.

use std::{
    fmt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};

#[cfg(any(target_os = "windows", target_os = "macos"))]
use wondershot_core::capture::CaptureMode;
use wondershot_core::record::recorder::RecEvent;
use wondershot_core::{
    capture::{self, FrozenDisplay},
    paths,
    record::{files, recorder},
};

static OPERATION_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Handles the selector-child invocation before GPUI initializes a window.
///
/// The GPUI binary must call this at the very beginning of `main`:
///
/// ```ignore
/// if let Some(status) = capture::handle_selector_session_cli() {
///     std::process::exit(status);
/// }
/// ```
///
/// Returning `None` means the process was launched normally.
pub fn handle_selector_session_cli() -> Option<i32> {
    let mut args = std::env::args_os();
    let _program = args.next();
    let flag = args.next()?;
    if flag != "--selector-session" {
        return None;
    }
    let Some(session_path) = args.next() else {
        eprintln!("--selector-session requires a session file path");
        return Some(2);
    };
    if args.next().is_some() {
        eprintln!("--selector-session accepts exactly one session file path");
        return Some(2);
    }

    match wondershot_selector::run(session_path) {
        Ok(result) => match serde_json::to_string(&result) {
            Ok(json) => {
                println!("{json}");
                Some(0)
            }
            Err(error) => {
                eprintln!("could not serialize selector result: {error}");
                Some(1)
            }
        },
        Err(error) => {
            eprintln!("selector failed: {error}");
            Some(1)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTarget {
    Region,
    Window,
    Screen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingTarget {
    Region,
    Window,
    Screen,
}

/// A rectangle whose origin is relative to the virtual desktop's top-left.
/// This is the coordinate convention expected by the Windows and macOS
/// recorder backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl ScreenRect {
    fn valid(self) -> bool {
        self.width >= 2 && self.height >= 2
    }

    fn tuple(self) -> (u32, u32, u32, u32) {
        (self.x, self.y, self.width, self.height)
    }
}

#[derive(Debug, Clone)]
pub struct CaptureRequest {
    pub target: CaptureTarget,
    pub capture_cursor: bool,
    pub delay: Duration,
}

impl Default for CaptureRequest {
    fn default() -> Self {
        Self {
            target: CaptureTarget::Region,
            capture_cursor: false,
            delay: Duration::ZERO,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordingRequest {
    pub target: RecordingTarget,
    /// Supplying a rectangle avoids opening the native selector. Linux portals
    /// choose their stream independently, so the rectangle is intentionally
    /// not used as a live-stream crop there.
    pub rect: Option<ScreenRect>,
    pub capture_cursor: bool,
    pub microphone: bool,
    pub microphone_device: String,
    pub noise_suppression: bool,
    pub cursor_halo: bool,
}

impl Default for RecordingRequest {
    fn default() -> Self {
        Self {
            target: RecordingTarget::Screen,
            rect: None,
            capture_cursor: false,
            microphone: false,
            microphone_device: String::new(),
            noise_suppression: false,
            cursor_halo: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureResult {
    Captured {
        path: PathBuf,
        backend: &'static str,
    },
    /// The region selector's action bar chose Record. The caller must start a
    /// recording with this rectangle instead of opening a second selector.
    Record {
        rect: ScreenRect,
    },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingStart {
    Started,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingState {
    Idle,
    Starting,
    Recording { paused: bool },
    Stopping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureEvent {
    Captured(CaptureResult),
    RecordingState(RecordingState),
    RecordingTick(String),
    RecordingFinished(PathBuf),
    RecordingFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureError(pub String);

/// Screen-recording permission state used by the macOS capture UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenCapturePermission {
    pub required: bool,
    pub granted: bool,
    pub can_request: bool,
}

pub fn screen_capture_permission_status() -> ScreenCapturePermission {
    #[cfg(target_os = "macos")]
    {
        return ScreenCapturePermission {
            required: true,
            granted: capture::macos::screen_capture_access_granted(),
            can_request: true,
        };
    }

    #[cfg(not(target_os = "macos"))]
    {
        ScreenCapturePermission {
            required: false,
            granted: true,
            can_request: false,
        }
    }
}

pub fn request_screen_capture_permission() -> ScreenCapturePermission {
    #[cfg(target_os = "macos")]
    {
        let granted = capture::macos::request_screen_capture_access();
        return ScreenCapturePermission {
            required: true,
            granted,
            can_request: true,
        };
    }

    #[cfg(not(target_os = "macos"))]
    {
        screen_capture_permission_status()
    }
}

pub fn open_screen_capture_permission_settings() -> Result<(), CaptureError> {
    #[cfg(target_os = "macos")]
    {
        let _ = capture::macos::request_screen_capture_access();
        return capture::macos::open_screen_capture_settings().map_err(CaptureError::from);
    }

    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CaptureError {}

impl From<String> for CaptureError {
    fn from(value: String) -> Self {
        Self(value)
    }
}

#[derive(Default)]
struct EventHub {
    subscribers: Mutex<Vec<Sender<CaptureEvent>>>,
}

impl EventHub {
    fn subscribe(&self) -> Receiver<CaptureEvent> {
        let (sender, receiver) = mpsc::channel();
        self.subscribers
            .lock()
            .expect("capture subscribers poisoned")
            .push(sender);
        receiver
    }

    fn emit(&self, event: CaptureEvent) {
        let mut subscribers = self
            .subscribers
            .lock()
            .expect("capture subscribers poisoned");
        subscribers.retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }
}

struct RecordingSlot {
    recorder: Option<Arc<recorder::Recorder>>,
    state: RecordingState,
    #[cfg(target_os = "linux")]
    portal_session: Option<wondershot_core::record::portal::CastSession>,
}

impl Default for RecordingSlot {
    fn default() -> Self {
        Self {
            recorder: None,
            state: RecordingState::Idle,
            #[cfg(target_os = "linux")]
            portal_session: None,
        }
    }
}

/// The native implementation behind GPUI capture and recorder controls.
/// Device boundary for native controller acceptance tests. The production
/// implementation below retains all OS permission and capture behavior.
pub trait CaptureBackend: Send + Sync {
    fn output_directory(&self) -> Option<&Path> {
        None
    }
    fn subscribe(&self) -> Receiver<CaptureEvent>;
    fn capture(&self, request: CaptureRequest) -> Result<CaptureResult, CaptureError>;
    fn select_recording_rect(
        &self,
        target: RecordingTarget,
        cursor: bool,
    ) -> Result<Option<ScreenRect>, CaptureError>;
    fn start_recording(&self, request: RecordingRequest) -> Result<RecordingStart, CaptureError>;
    fn pause_recording(&self) -> Result<(), CaptureError>;
    fn resume_recording(&self) -> Result<(), CaptureError>;
    fn stop_recording(&self) -> Result<(), CaptureError>;
    fn permission(&self) -> ScreenCapturePermission {
        screen_capture_permission_status()
    }
    fn request_permission(&self) -> ScreenCapturePermission {
        request_screen_capture_permission()
    }
    fn open_permission_settings(&self) -> Result<(), CaptureError> {
        open_screen_capture_permission_settings()
    }
}

impl CaptureBackend for CaptureService {
    fn output_directory(&self) -> Option<&Path> {
        Some(&self.library_dir)
    }
    fn subscribe(&self) -> Receiver<CaptureEvent> {
        CaptureService::subscribe(self)
    }
    fn capture(&self, request: CaptureRequest) -> Result<CaptureResult, CaptureError> {
        CaptureService::capture(self, request)
    }
    fn select_recording_rect(
        &self,
        target: RecordingTarget,
        cursor: bool,
    ) -> Result<Option<ScreenRect>, CaptureError> {
        CaptureService::select_recording_rect(self, target, cursor)
    }
    fn start_recording(&self, request: RecordingRequest) -> Result<RecordingStart, CaptureError> {
        CaptureService::start_recording(self, request)
    }
    fn pause_recording(&self) -> Result<(), CaptureError> {
        CaptureService::pause_recording(self)
    }
    fn resume_recording(&self) -> Result<(), CaptureError> {
        CaptureService::resume_recording(self)
    }
    fn stop_recording(&self) -> Result<(), CaptureError> {
        CaptureService::stop_recording(self)
    }
}

#[derive(Clone)]
pub struct CaptureService {
    library_dir: PathBuf,
    events: Arc<EventHub>,
    recording: Arc<Mutex<RecordingSlot>>,
}

impl CaptureService {
    pub fn new(library_dir: impl Into<PathBuf>) -> Self {
        Self {
            library_dir: library_dir.into(),
            events: Arc::new(EventHub::default()),
            recording: Arc::new(Mutex::new(RecordingSlot::default())),
        }
    }

    pub fn subscribe(&self) -> Receiver<CaptureEvent> {
        self.events.subscribe()
    }

    pub fn recording_state(&self) -> RecordingState {
        self.recording
            .lock()
            .expect("recording state poisoned")
            .state
            .clone()
    }

    /// Capture an image. `Cancelled` is a normal result, never an error.
    pub fn capture(&self, request: CaptureRequest) -> Result<CaptureResult, CaptureError> {
        if !request.delay.is_zero() {
            std::thread::sleep(request.delay);
        }
        std::fs::create_dir_all(&self.library_dir).map_err(io_error)?;
        let out = paths::unique_path(&self.library_dir, &paths::timestamp_name("Screenshot"));
        let result = self.capture_to(request.target, &out, request.capture_cursor)?;
        self.events.emit(CaptureEvent::Captured(result.clone()));
        Ok(result)
    }

    /// Start a native recorder. The recorder emits lifecycle events through
    /// [`CaptureService::subscribe`]. The actual recording is asynchronous
    /// after this method returns.
    pub fn start_recording(
        &self,
        request: RecordingRequest,
    ) -> Result<RecordingStart, CaptureError> {
        {
            let mut slot = self.recording.lock().expect("recording state poisoned");
            if slot.recorder.is_some() || !matches!(slot.state, RecordingState::Idle) {
                return Err(CaptureError("a recording is already active".into()));
            }
            slot.state = RecordingState::Starting;
        }
        self.events
            .emit(CaptureEvent::RecordingState(RecordingState::Starting));

        let started = self.start_recorder(request);
        if let Err(error) = &started {
            self.set_recording_state(RecordingState::Idle);
            self.events
                .emit(CaptureEvent::RecordingFailed(error.0.clone()));
        }
        if matches!(started, Ok(RecordingStart::Cancelled)) {
            self.set_recording_state(RecordingState::Idle);
            self.events
                .emit(CaptureEvent::RecordingState(RecordingState::Idle));
        }
        started
    }

    pub fn pause_recording(&self) -> Result<(), CaptureError> {
        let recorder = self
            .recording
            .lock()
            .expect("recording state poisoned")
            .recorder
            .clone();
        let Some(recorder) = recorder else {
            return Err(CaptureError("no recording is active".into()));
        };
        recorder.pause();
        Ok(())
    }

    pub fn resume_recording(&self) -> Result<(), CaptureError> {
        let recorder = self
            .recording
            .lock()
            .expect("recording state poisoned")
            .recorder
            .clone();
        let Some(recorder) = recorder else {
            return Err(CaptureError("no recording is active".into()));
        };
        recorder.resume();
        Ok(())
    }

    /// Finalization can wait for a recorder EOS. Invoke this from a GPUI
    /// background task, just as `capture` should be invoked off the UI thread.
    pub fn stop_recording(&self) -> Result<(), CaptureError> {
        let (recorder, prior_state) = {
            let mut slot = self.recording.lock().expect("recording state poisoned");
            let Some(recorder) = slot.recorder.take() else {
                return Err(CaptureError("no recording is active".into()));
            };
            let prior_state = slot.state.clone();
            slot.state = RecordingState::Stopping;
            (recorder, prior_state)
        };
        let recorder = match Arc::try_unwrap(recorder) {
            Ok(recorder) => recorder,
            Err(recorder) => {
                let mut slot = self.recording.lock().expect("recording state poisoned");
                slot.recorder = Some(recorder);
                slot.state = prior_state;
                return Err(CaptureError(
                    "recording control is busy; try stopping again".into(),
                ));
            }
        };
        self.events
            .emit(CaptureEvent::RecordingState(RecordingState::Stopping));
        recorder.stop();
        Ok(())
    }

    fn set_recording_state(&self, state: RecordingState) {
        self.recording
            .lock()
            .expect("recording state poisoned")
            .state = state;
    }

    fn capture_to(
        &self,
        target: CaptureTarget,
        out: &Path,
        capture_cursor: bool,
    ) -> Result<CaptureResult, CaptureError> {
        #[cfg(target_os = "windows")]
        {
            return self.capture_windows(target, out, capture_cursor);
        }
        #[cfg(target_os = "macos")]
        {
            return self.capture_macos(target, out, capture_cursor);
        }
        #[cfg(target_os = "linux")]
        {
            return self.capture_linux(target, out, capture_cursor);
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let _ = (target, out, capture_cursor);
            Err(CaptureError(
                "native capture is not available on this platform".into(),
            ))
        }
    }

    #[cfg(target_os = "windows")]
    fn capture_windows(
        &self,
        target: CaptureTarget,
        out: &Path,
        capture_cursor: bool,
    ) -> Result<CaptureResult, CaptureError> {
        match target {
            CaptureTarget::Screen => {
                capture::windows::capture_once(CaptureMode::Fullscreen, out, capture_cursor)
                    .map_err(CaptureError::from)?;
            }
            CaptureTarget::Region | CaptureTarget::Window => {
                let selected = self.select_windows_or_macos(
                    target,
                    capture_cursor,
                    capture_action_bar_enabled(target),
                )?;
                let Some((selected, _session)) = selected else {
                    return Ok(CaptureResult::Cancelled);
                };
                match selected {
                    SelectorChoice::Region {
                        displays,
                        display_id,
                        rect,
                        action,
                    } => {
                        if action == wondershot_selector::SelectionAction::Record {
                            return Ok(CaptureResult::Record {
                                rect: selected_region_rect(&displays, &display_id, rect)?,
                            });
                        }
                        crop_frozen_region(&displays, &display_id, rect, out)?;
                    }
                    SelectorChoice::Window { window_id, .. } => {
                        capture::windows::capture_window_by_id(&window_id, out, capture_cursor)
                            .map_err(CaptureError::from)?;
                    }
                }
            }
        }
        Ok(CaptureResult::Captured {
            path: out.to_path_buf(),
            backend: "windows-graphics-capture",
        })
    }

    #[cfg(target_os = "macos")]
    fn capture_macos(
        &self,
        target: CaptureTarget,
        out: &Path,
        capture_cursor: bool,
    ) -> Result<CaptureResult, CaptureError> {
        match target {
            CaptureTarget::Screen => {
                capture::macos::capture_once(CaptureMode::Fullscreen, out, capture_cursor)
                    .map_err(CaptureError::from)?;
            }
            CaptureTarget::Region | CaptureTarget::Window => {
                let selected = self.select_windows_or_macos(
                    target,
                    capture_cursor,
                    capture_action_bar_enabled(target),
                )?;
                let Some((selected, _session)) = selected else {
                    return Ok(CaptureResult::Cancelled);
                };
                match selected {
                    SelectorChoice::Region {
                        displays,
                        display_id,
                        rect,
                        action,
                    } => {
                        if action == wondershot_selector::SelectionAction::Record {
                            return Ok(CaptureResult::Record {
                                rect: selected_region_rect(&displays, &display_id, rect)?,
                            });
                        }
                        crop_frozen_region(&displays, &display_id, rect, out)?;
                    }
                    SelectorChoice::Window { window_id, .. } => {
                        capture::macos::capture_window_by_id(&window_id, out, capture_cursor)
                            .map_err(CaptureError::from)?;
                    }
                }
            }
        }
        Ok(CaptureResult::Captured {
            path: out.to_path_buf(),
            backend: "screen-capture-kit",
        })
    }

    #[cfg(target_os = "linux")]
    fn capture_linux(
        &self,
        target: CaptureTarget,
        out: &Path,
        capture_cursor: bool,
    ) -> Result<CaptureResult, CaptureError> {
        match target {
            CaptureTarget::Screen | CaptureTarget::Window => {
                let Some(source) = portal_screenshot(target == CaptureTarget::Window) else {
                    return Ok(CaptureResult::Cancelled);
                };
                publish_capture(&source, out)?;
                Ok(CaptureResult::Captured {
                    path: out.to_path_buf(),
                    backend: "portal",
                })
            }
            CaptureTarget::Region => {
                let session_dir = self.selection_dir();
                std::fs::create_dir_all(&session_dir).map_err(io_error)?;
                let result = (|| {
                    let Some(displays) = freeze_linux_displays(&session_dir, capture_cursor)?
                    else {
                        return Ok(CaptureResult::Cancelled);
                    };
                    let choice = run_selector(
                        &session_dir,
                        CaptureTarget::Region,
                        &displays,
                        capture_action_bar_enabled(CaptureTarget::Region),
                    )?;
                    match choice {
                        Some(SelectorChoice::Region {
                            display_id,
                            rect,
                            action,
                            ..
                        }) => {
                            if action == wondershot_selector::SelectionAction::Record {
                                return Ok(CaptureResult::Record {
                                    rect: selected_region_rect(&displays, &display_id, rect)?,
                                });
                            }
                            crop_frozen_region(&displays, &display_id, rect, out)?;
                            Ok(CaptureResult::Captured {
                                path: out.to_path_buf(),
                                backend: "wondershot-selector",
                            })
                        }
                        Some(SelectorChoice::Window { .. }) => Err(CaptureError(
                            "Linux region selector returned a window".into(),
                        )),
                        None => Ok(CaptureResult::Cancelled),
                    }
                })();
                let _ = std::fs::remove_dir_all(session_dir);
                result
            }
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn select_windows_or_macos(
        &self,
        target: CaptureTarget,
        capture_cursor: bool,
        action_bar: bool,
    ) -> Result<Option<(SelectorChoice, tempfile::TempDir)>, CaptureError> {
        let session_dir = self.selection_dir();
        select_in_session(&session_dir, |session_dir| {
            let displays = {
                #[cfg(target_os = "windows")]
                {
                    capture::windows::freeze_displays(session_dir, capture_cursor)
                }
                #[cfg(target_os = "macos")]
                {
                    capture::macos::freeze_displays(session_dir, capture_cursor)
                }
            }
            .map_err(CaptureError::from)?;
            run_selector(session_dir, target, &displays, action_bar)
        })
    }

    /// Choose one recording rectangle before a countdown starts. Passing the
    /// returned rectangle to [`RecordingRequest`] prevents `start_recording`
    /// from opening a second selector.
    pub fn select_recording_rect(
        &self,
        target: RecordingTarget,
        capture_cursor: bool,
    ) -> Result<Option<ScreenRect>, CaptureError> {
        if target == RecordingTarget::Screen {
            return Ok(None);
        }

        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let target = match target {
                RecordingTarget::Region => CaptureTarget::Region,
                RecordingTarget::Window => CaptureTarget::Window,
                RecordingTarget::Screen => unreachable!(),
            };
            return self
                .select_windows_or_macos(target, capture_cursor, false)?
                .map(|(choice, _session)| choice.screen_rect())
                .transpose();
        }

        #[cfg(target_os = "linux")]
        {
            if target == RecordingTarget::Window {
                // xdg-desktop-portal owns the source picker for window
                // streams and cannot promise stable source geometry.
                return Ok(None);
            }
            let session_dir = self.selection_dir();
            std::fs::create_dir_all(&session_dir).map_err(io_error)?;
            let result = (|| {
                let Some(displays) = freeze_linux_displays(&session_dir, capture_cursor)? else {
                    return Ok(None);
                };
                self.run_region_selector_rect(&session_dir, &displays)
            })();
            let _ = std::fs::remove_dir_all(session_dir);
            return result;
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let _ = capture_cursor;
            Err(CaptureError(
                "screen recording is not available on this platform".into(),
            ))
        }
    }

    #[cfg(target_os = "linux")]
    fn run_region_selector_rect(
        &self,
        session_dir: &Path,
        displays: &[FrozenDisplay],
    ) -> Result<Option<ScreenRect>, CaptureError> {
        match run_selector(session_dir, CaptureTarget::Region, displays, false)? {
            Some(SelectorChoice::Region {
                display_id, rect, ..
            }) => selected_region_rect(displays, &display_id, rect).map(Some),
            Some(SelectorChoice::Window { .. }) => Err(CaptureError(
                "Linux region selector returned a window".into(),
            )),
            None => Ok(None),
        }
    }

    fn start_recorder(&self, request: RecordingRequest) -> Result<RecordingStart, CaptureError> {
        std::fs::create_dir_all(&self.library_dir).map_err(io_error)?;
        let rendering = files::rendering_dir(&self.library_dir);
        std::fs::create_dir_all(&rendering).map_err(io_error)?;
        let name = files::recording_name();
        let tmp = rendering.join(&name);
        let out = paths::unique_path(&self.library_dir, &name);

        #[cfg(target_os = "windows")]
        let launch = {
            let rect = self.recording_rect(request.target, request.rect, request.capture_cursor)?;
            let Some(rect) = rect else {
                return Ok(RecordingStart::Cancelled);
            };
            let description = recorder::build_recording_args(
                &tmp,
                rect,
                request.capture_cursor,
                request.microphone,
                &request.microphone_device,
            )
            .join("\n");
            self.launch_recorder(description, tmp, out, None)
        };

        #[cfg(target_os = "macos")]
        let launch = {
            if !capture::macos::screen_capture_access_granted() {
                return Err(CaptureError(
                    "macOS Screen Recording permission is required".into(),
                ));
            }
            let rect = self.recording_rect(request.target, request.rect, request.capture_cursor)?;
            let Some(rect) = rect else {
                return Ok(RecordingStart::Cancelled);
            };
            let description = recorder::build_recording_args(
                &tmp,
                rect,
                request.capture_cursor,
                request.microphone,
                &request.microphone_device,
            )
            .map_err(CaptureError::from)?
            .join("\n");
            self.launch_recorder(description, tmp, out, None)
        };

        #[cfg(target_os = "linux")]
        let launch = {
            use std::os::fd::AsRawFd;
            // The portal chooses the monitor/window stream. We retain a
            // region-selection step for callers that did not preselect one,
            // but PipeWire does not expose source geometry for an enforceable
            // crop.
            if request.target == RecordingTarget::Region && request.rect.is_none() {
                if self
                    .select_recording_rect(RecordingTarget::Region, request.capture_cursor)?
                    .is_none()
                {
                    return Ok(RecordingStart::Cancelled);
                }
            }
            let (fd, node, session) = open_portal_screencast()?;
            let options = wondershot_core::record::pipeline::PipelineOpts {
                mic_enabled: request.microphone,
                mic_device: recorder::resolve_mic_source(&request.microphone_device),
                noise_suppression: request.noise_suppression,
                have_webrtcdsp: recorder::have_gst_element("webrtcdsp"),
                crop: None,
                halo: request.cursor_halo,
            };
            let tmp_path = tmp.to_str().ok_or_else(|| {
                CaptureError("recording temporary path is not valid UTF-8".into())
            })?;
            let description = wondershot_core::record::pipeline::build_pipeline_description(
                fd.as_raw_fd(),
                node,
                tmp_path,
                &options,
            );
            let result = self.launch_recorder(description, tmp, out, Some(session));
            drop(fd);
            result
        };

        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        let launch: Result<(), CaptureError> = Err(CaptureError(
            "screen recording is not available on this platform".into(),
        ));

        launch?;
        Ok(RecordingStart::Started)
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn recording_rect(
        &self,
        target: RecordingTarget,
        supplied: Option<ScreenRect>,
        capture_cursor: bool,
    ) -> Result<Option<Option<(u32, u32, u32, u32)>>, CaptureError> {
        if let Some(rect) = supplied {
            if !rect.valid() {
                return Err(CaptureError(
                    "recording region must be at least 2 by 2 pixels".into(),
                ));
            }
            return Ok(Some(Some(rect.tuple())));
        }
        if target == RecordingTarget::Screen {
            return Ok(Some(None));
        }
        Ok(Some(
            self.select_recording_rect(target, capture_cursor)?
                .map(ScreenRect::tuple),
        ))
    }

    fn launch_recorder(
        &self,
        description: String,
        tmp: PathBuf,
        out: PathBuf,
        #[cfg(target_os = "linux")] portal_session: Option<
            wondershot_core::record::portal::CastSession,
        >,
        #[cfg(not(target_os = "linux"))] _portal_session: Option<()>,
    ) -> Result<(), CaptureError> {
        let events = Arc::clone(&self.events);
        let recording = Arc::downgrade(&self.recording);
        let recorder = match recorder::Recorder::launch(&description, tmp, out, move |event| {
            forward_recording_event(&events, &recording, event);
        }) {
            Ok(recorder) => Arc::new(recorder),
            Err(error) => {
                #[cfg(target_os = "linux")]
                if let Some(session) = portal_session {
                    close_portal_screencast(session);
                }
                return Err(CaptureError::from(error));
            }
        };

        let mut slot = self.recording.lock().expect("recording state poisoned");
        slot.recorder = Some(recorder);
        #[cfg(target_os = "linux")]
        {
            slot.portal_session = portal_session;
        }
        Ok(())
    }

    fn selection_dir(&self) -> PathBuf {
        let sequence = OPERATION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        self.library_dir
            .join(".wondershot")
            .join("selection")
            .join(format!("gpui-{}-{sequence}", std::process::id()))
    }
}

#[derive(Debug)]
enum SelectorChoice {
    Region {
        displays: Vec<FrozenDisplay>,
        display_id: String,
        rect: (u32, u32, u32, u32),
        action: wondershot_selector::SelectionAction,
    },
    Window {
        displays: Vec<FrozenDisplay>,
        window_id: String,
        rect: ScreenRect,
    },
}

// The caller must retain the session until it has consumed the frozen frames.
// Returning only the choice and deleting its directory makes region crops fail
// after an otherwise successful selection on macOS and Windows.
fn select_in_session(
    directory: &Path,
    select: impl FnOnce(&Path) -> Result<Option<SelectorChoice>, CaptureError>,
) -> Result<Option<(SelectorChoice, tempfile::TempDir)>, CaptureError> {
    let parent = directory
        .parent()
        .ok_or_else(|| CaptureError("Invalid selector directory".into()))?;
    std::fs::create_dir_all(parent).map_err(io_error)?;
    let session = tempfile::TempDir::new_in(parent).map_err(io_error)?;
    Ok(select(session.path())?.map(|choice| (choice, session)))
}

impl SelectorChoice {
    fn screen_rect(&self) -> Result<ScreenRect, CaptureError> {
        match self {
            Self::Region {
                displays,
                display_id,
                rect,
                ..
            } => selected_region_rect(displays, display_id, *rect),
            Self::Window { rect, .. } => Ok(*rect),
        }
    }
}

fn run_selector(
    session_dir: &Path,
    target: CaptureTarget,
    displays: &[FrozenDisplay],
    action_bar: bool,
) -> Result<Option<SelectorChoice>, CaptureError> {
    std::fs::create_dir_all(session_dir).map_err(io_error)?;
    let mode = match target {
        CaptureTarget::Region => wondershot_selector::SelectionMode::Region,
        CaptureTarget::Window => wondershot_selector::SelectionMode::Window,
        CaptureTarget::Screen => {
            return Err(CaptureError(
                "screen capture does not need the selector".into(),
            ));
        }
    };
    let selector_displays: Vec<wondershot_selector::FrozenDisplay> = displays
        .iter()
        .map(|display| wondershot_selector::FrozenDisplay {
            id: display.id.clone(),
            frame_path: display.frame_path.to_string_lossy().into_owned(),
            x: display.x,
            y: display.y,
            pixel_width: display.pixel_width,
            pixel_height: display.pixel_height,
            windows: display
                .windows
                .iter()
                .map(|window| wondershot_selector::WindowTarget {
                    id: window.id.clone(),
                    title: window.title.clone(),
                    application: window.application.clone(),
                    x: window.x,
                    y: window.y,
                    width: window.width,
                    height: window.height,
                    z_order: window.z_order,
                    capturable: window.capturable,
                })
                .collect(),
        })
        .collect();
    let session = wondershot_selector::SelectionSession {
        operation_id: session_dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        mode,
        displays: selector_displays,
        action_bar,
    };
    let session_path = session_dir.join("session.json");
    let bytes = serde_json::to_vec(&session).map_err(|error| CaptureError(error.to_string()))?;
    std::fs::write(&session_path, bytes).map_err(io_error)?;

    let executable = std::env::current_exe().map_err(io_error)?;
    let output = Command::new(executable)
        .arg("--selector-session")
        .arg(&session_path)
        .output()
        .map_err(|error| CaptureError(format!("could not start Wondershot selector: {error}")))?;
    if !output.status.success() {
        return Err(CaptureError(format!(
            "Wondershot selector failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let result: wondershot_selector::SelectionResult = serde_json::from_slice(&output.stdout)
        .map_err(|error| {
            CaptureError(format!(
                "Wondershot selector returned invalid output: {error}"
            ))
        })?;
    match result {
        wondershot_selector::SelectionResult::Region {
            display_id,
            x,
            y,
            width,
            height,
            action,
        } => Ok(Some(SelectorChoice::Region {
            displays: displays.to_vec(),
            display_id,
            rect: (x, y, width, height),
            action,
        })),
        wondershot_selector::SelectionResult::Window { window_id } => {
            let window = displays
                .iter()
                .flat_map(|display| display.windows.iter())
                .find(|window| window.id == window_id)
                .ok_or_else(|| CaptureError("selected window is no longer available".into()))?;
            let rect =
                normalize_global_rect(displays, window.x, window.y, window.width, window.height);
            Ok(Some(SelectorChoice::Window {
                displays: displays.to_vec(),
                window_id,
                rect,
            }))
        }
        wondershot_selector::SelectionResult::Cancelled => Ok(None),
    }
}

fn crop_frozen_region(
    displays: &[FrozenDisplay],
    display_id: &str,
    (x, y, width, height): (u32, u32, u32, u32),
    out: &Path,
) -> Result<(), CaptureError> {
    let display = displays
        .iter()
        .find(|display| display.id == display_id)
        .ok_or_else(|| CaptureError("selected display is no longer available".into()))?;
    if width < 2 || height < 2 {
        return Err(CaptureError(
            "selected region must be at least 2 by 2 pixels".into(),
        ));
    }
    let image =
        image::open(&display.frame_path).map_err(|error| CaptureError(error.to_string()))?;
    if x.checked_add(width)
        .is_none_or(|right| right > image.width())
        || y.checked_add(height)
            .is_none_or(|bottom| bottom > image.height())
    {
        return Err(CaptureError(
            "selected region falls outside its frozen display".into(),
        ));
    }
    image
        .crop_imm(x, y, width, height)
        .save(out)
        .map_err(|error| CaptureError(error.to_string()))
}

fn selected_region_rect(
    displays: &[FrozenDisplay],
    display_id: &str,
    (x, y, width, height): (u32, u32, u32, u32),
) -> Result<ScreenRect, CaptureError> {
    let display = displays
        .iter()
        .find(|display| display.id == display_id)
        .ok_or_else(|| CaptureError("selected display is no longer available".into()))?;
    Ok(normalize_global_rect(
        displays,
        display.x.saturating_add_unsigned(x),
        display.y.saturating_add_unsigned(y),
        width,
        height,
    ))
}

fn capture_action_bar_enabled(target: CaptureTarget) -> bool {
    target == CaptureTarget::Region
}

fn normalize_global_rect(
    displays: &[FrozenDisplay],
    global_x: i32,
    global_y: i32,
    width: u32,
    height: u32,
) -> ScreenRect {
    let origin_x = displays.iter().map(|display| display.x).min().unwrap_or(0);
    let origin_y = displays.iter().map(|display| display.y).min().unwrap_or(0);
    ScreenRect {
        x: global_x.saturating_sub(origin_x).max(0) as u32,
        y: global_y.saturating_sub(origin_y).max(0) as u32,
        width,
        height,
    }
}

fn publish_capture(source: &Path, destination: &Path) -> Result<(), CaptureError> {
    std::fs::copy(source, destination)
        .map(|_| ())
        .map_err(io_error)
}

fn io_error(error: impl fmt::Display) -> CaptureError {
    CaptureError(error.to_string())
}

fn forward_recording_event(
    events: &EventHub,
    recording: &Weak<Mutex<RecordingSlot>>,
    event: RecEvent,
) {
    match event {
        RecEvent::Started => {
            set_weak_recording_state(recording, RecordingState::Recording { paused: false });
            events.emit(CaptureEvent::RecordingState(RecordingState::Recording {
                paused: false,
            }));
        }
        RecEvent::Stopping => {
            set_weak_recording_state(recording, RecordingState::Stopping);
            events.emit(CaptureEvent::RecordingState(RecordingState::Stopping));
        }
        RecEvent::PausedChanged(paused) => {
            let state = RecordingState::Recording { paused };
            set_weak_recording_state(recording, state.clone());
            events.emit(CaptureEvent::RecordingState(state));
        }
        RecEvent::Tick(elapsed) => events.emit(CaptureEvent::RecordingTick(elapsed)),
        RecEvent::Finished(path) => {
            clear_terminal_recording(recording);
            events.emit(CaptureEvent::RecordingFinished(path));
            events.emit(CaptureEvent::RecordingState(RecordingState::Idle));
        }
        RecEvent::Failed(error) => {
            clear_terminal_recording(recording);
            events.emit(CaptureEvent::RecordingFailed(error));
            events.emit(CaptureEvent::RecordingState(RecordingState::Idle));
        }
    }
}

fn set_weak_recording_state(recording: &Weak<Mutex<RecordingSlot>>, state: RecordingState) {
    if let Some(recording) = recording.upgrade() {
        recording.lock().expect("recording state poisoned").state = state;
    }
}

fn clear_terminal_recording(recording: &Weak<Mutex<RecordingSlot>>) {
    let Some(recording) = recording.upgrade() else {
        return;
    };
    #[cfg(target_os = "linux")]
    let session = {
        let mut slot = recording.lock().expect("recording state poisoned");
        slot.recorder = None;
        slot.state = RecordingState::Idle;
        slot.portal_session.take()
    };
    #[cfg(not(target_os = "linux"))]
    {
        let mut slot = recording.lock().expect("recording state poisoned");
        slot.recorder = None;
        slot.state = RecordingState::Idle;
    }
    #[cfg(target_os = "linux")]
    if let Some(session) = session {
        close_portal_screencast(session);
    }
}

#[cfg(target_os = "linux")]
fn portal_runtime() -> Result<&'static tokio::runtime::Runtime, CaptureError> {
    static RUNTIME: std::sync::OnceLock<Result<tokio::runtime::Runtime, String>> =
        std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| CaptureError(error.clone()))
}

#[cfg(target_os = "linux")]
fn portal_screenshot(interactive: bool) -> Option<PathBuf> {
    portal_runtime()
        .ok()?
        .block_on(capture::portal::screenshot(interactive))
}

#[cfg(target_os = "linux")]
fn open_portal_screencast() -> Result<
    (
        std::os::fd::OwnedFd,
        u32,
        wondershot_core::record::portal::CastSession,
    ),
    CaptureError,
> {
    portal_runtime()?
        .block_on(wondershot_core::record::portal::open_screencast())
        .map_err(CaptureError::from)
}

#[cfg(target_os = "linux")]
fn close_portal_screencast(session: wondershot_core::record::portal::CastSession) {
    if let Ok(runtime) = portal_runtime() {
        runtime.block_on(wondershot_core::record::portal::close_session(&session));
    }
}

/// Freeze a Linux desktop for the selector. KDE gets the direct KWin service
/// when the host desktop entry is eligible; every other environment retains
/// the portal's screenshot geometry and consent behavior.
#[cfg(target_os = "linux")]
fn freeze_linux_displays(
    session_dir: &Path,
    capture_cursor: bool,
) -> Result<Option<Vec<FrozenDisplay>>, CaptureError> {
    let workspace = session_dir.join("workspace.png");
    let direct_kwin = is_kde_desktop() && !paths::in_flatpak();
    let captured = if direct_kwin {
        portal_runtime()
            .and_then(|runtime| {
                runtime
                    .block_on(capture::kwin::capture_workspace(&workspace, capture_cursor))
                    .map_err(CaptureError::from)
            })
            .is_ok()
    } else {
        false
    };

    if !captured {
        let Some(source) = portal_screenshot(false) else {
            return Ok(None);
        };
        publish_capture(&source, &workspace)?;
    }
    freeze_linux_workspace(&workspace, session_dir).map(Some)
}

/// Split a frozen workspace into logical displays when KScreen reports a
/// layout. A portal screenshot with no trustworthy layout remains one display:
/// that deliberately preserves portal geometry instead of inventing monitor
/// boundaries that would make a selected crop incorrect.
#[cfg(target_os = "linux")]
fn freeze_linux_workspace(
    workspace: &Path,
    session_dir: &Path,
) -> Result<Vec<FrozenDisplay>, CaptureError> {
    let image = image::open(workspace).map_err(io_error)?;
    let layouts = linux_display_layout();
    if layouts.is_empty() {
        return Ok(vec![FrozenDisplay {
            id: "linux-workspace".into(),
            frame_path: workspace.to_path_buf(),
            x: 0,
            y: 0,
            pixel_width: image.width(),
            pixel_height: image.height(),
            windows: Vec::new(),
        }]);
    }

    let min_x = layouts.iter().map(|layout| layout.x).min().unwrap_or(0);
    let min_y = layouts.iter().map(|layout| layout.y).min().unwrap_or(0);
    let max_x = layouts
        .iter()
        .map(|layout| i64::from(layout.x) + i64::from(layout.width))
        .max()
        .unwrap_or(i64::from(min_x));
    let max_y = layouts
        .iter()
        .map(|layout| i64::from(layout.y) + i64::from(layout.height))
        .max()
        .unwrap_or(i64::from(min_y));
    let desktop_width = (max_x - i64::from(min_x)).max(1) as f64;
    let desktop_height = (max_y - i64::from(min_y)).max(1) as f64;
    let scale_x = f64::from(image.width()) / desktop_width;
    let scale_y = f64::from(image.height()) / desktop_height;

    layouts
        .iter()
        .enumerate()
        .map(|(index, layout)| {
            let x = (f64::from(layout.x - min_x) * scale_x).round() as u32;
            let y = (f64::from(layout.y - min_y) * scale_y).round() as u32;
            let width = (f64::from(layout.width) * scale_x).round() as u32;
            let height = (f64::from(layout.height) * scale_y).round() as u32;
            let width = width.min(image.width().saturating_sub(x));
            let height = height.min(image.height().saturating_sub(y));
            if width == 0 || height == 0 {
                return Err(CaptureError(
                    "workspace screenshot does not match compositor display geometry".into(),
                ));
            }
            let frame_path = session_dir.join(format!("linux-display-{index}.png"));
            image
                .crop_imm(x, y, width, height)
                .save(&frame_path)
                .map_err(io_error)?;
            Ok(FrozenDisplay {
                id: format!("linux-display-{index}"),
                frame_path,
                x: layout.x,
                y: layout.y,
                pixel_width: width,
                pixel_height: height,
                windows: Vec::new(),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
struct LinuxDisplayLayout {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[cfg(target_os = "linux")]
fn linux_display_layout() -> Vec<LinuxDisplayLayout> {
    let Ok(output) = Command::new("kscreen-doctor").arg("-j").output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Vec::new();
    };
    let Some(outputs) = value.get("outputs").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    outputs
        .iter()
        .filter(|output| output.get("enabled").and_then(serde_json::Value::as_bool) != Some(false))
        .filter_map(|output| {
            let position = output.get("pos").or_else(|| output.get("position"))?;
            let size = output.get("size")?;
            Some(LinuxDisplayLayout {
                x: json_i32(position.get("x")?)?,
                y: json_i32(position.get("y")?)?,
                width: json_u32(size.get("width")?)?,
                height: json_u32(size.get("height")?)?,
            })
        })
        .filter(|layout| layout.width > 0 && layout.height > 0)
        .collect()
}

#[cfg(target_os = "linux")]
fn json_i32(value: &serde_json::Value) -> Option<i32> {
    value.as_i64().and_then(|value| i32::try_from(value).ok())
}

#[cfg(target_os = "linux")]
fn json_u32(value: &serde_json::Value) -> Option<u32> {
    value.as_u64().and_then(|value| u32::try_from(value).ok())
}

#[cfg(target_os = "linux")]
fn is_kde_desktop() -> bool {
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .filter_map(|value| value.into_string().ok())
    .any(|value| {
        let value = value.to_ascii_lowercase();
        value.contains("kde") || value.contains("plasma")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_rect_requires_a_real_area() {
        assert!(
            !ScreenRect {
                x: 0,
                y: 0,
                width: 1,
                height: 10
            }
            .valid()
        );
        assert!(
            !ScreenRect {
                x: 0,
                y: 0,
                width: 10,
                height: 1
            }
            .valid()
        );
        assert!(
            ScreenRect {
                x: 0,
                y: 0,
                width: 2,
                height: 2
            }
            .valid()
        );
    }

    #[test]
    fn record_action_preserves_the_selected_virtual_desktop_rectangle() {
        let displays = vec![FrozenDisplay {
            id: "left-display".into(),
            frame_path: PathBuf::from("unused.png"),
            x: -1920,
            y: 60,
            pixel_width: 1920,
            pixel_height: 1080,
            windows: Vec::new(),
        }];

        assert_eq!(
            selected_region_rect(&displays, "left-display", (100, 20, 640, 480)).unwrap(),
            ScreenRect {
                x: 100,
                y: 20,
                width: 640,
                height: 480,
            }
        );
    }

    #[test]
    fn default_region_capture_enables_the_action_bar_only_for_regions() {
        assert!(capture_action_bar_enabled(CaptureTarget::Region));
        assert!(!capture_action_bar_enabled(CaptureTarget::Window));
        assert!(!capture_action_bar_enabled(CaptureTarget::Screen));
    }

    #[test]
    fn event_subscribers_receive_terminal_events() {
        let hub = EventHub::default();
        let receiver = hub.subscribe();
        hub.emit(CaptureEvent::RecordingFinished(PathBuf::from(
            "recording.mp4",
        )));
        assert_eq!(
            receiver.recv().unwrap(),
            CaptureEvent::RecordingFinished(PathBuf::from("recording.mp4"))
        );
    }

    #[test]
    fn frozen_desktop_region_is_cropped_without_touching_the_source() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("display.png");
        let destination = directory.path().join("crop.png");
        let mut image = image::RgbaImage::new(4, 3);
        image.put_pixel(1, 1, image::Rgba([11, 22, 33, 255]));
        image.put_pixel(2, 1, image::Rgba([44, 55, 66, 255]));
        image.save(&source).unwrap();
        let displays = vec![FrozenDisplay {
            id: "desktop".into(),
            frame_path: source.clone(),
            x: 0,
            y: 0,
            pixel_width: 4,
            pixel_height: 3,
            windows: Vec::new(),
        }];

        crop_frozen_region(&displays, "desktop", (1, 1, 2, 2), &destination).unwrap();

        let crop = image::open(destination).unwrap().to_rgba8();
        assert_eq!(crop.dimensions(), (2, 2));
        assert_eq!(crop.get_pixel(0, 0).0, [11, 22, 33, 255]);
        assert_eq!(crop.get_pixel(1, 0).0, [44, 55, 66, 255]);
        let source_again = image::open(source).unwrap();
        assert_eq!((source_again.width(), source_again.height()), (4, 3));
    }

    #[test]
    fn selector_session_keeps_frames_until_the_confirmed_crop_is_saved() {
        let directory = tempfile::tempdir().unwrap();
        let selected = select_in_session(&directory.path().join("selection"), |session| {
            let source = session.join("display.png");
            image::RgbaImage::from_pixel(4, 3, image::Rgba([11, 22, 33, 255]))
                .save(&source)
                .unwrap();
            Ok(Some(SelectorChoice::Region {
                displays: vec![FrozenDisplay {
                    id: "desktop".into(),
                    frame_path: source,
                    x: 0,
                    y: 0,
                    pixel_width: 4,
                    pixel_height: 3,
                    windows: Vec::new(),
                }],
                display_id: "desktop".into(),
                rect: (1, 1, 2, 2),
                action: wondershot_selector::SelectionAction::Capture,
            }))
        })
        .unwrap()
        .unwrap();
        let (choice, session) = selected;
        let session_path = session.path().to_path_buf();
        let SelectorChoice::Region {
            displays,
            display_id,
            rect,
            ..
        } = choice
        else {
            panic!("region expected")
        };
        let output = directory.path().join("capture.png");
        crop_frozen_region(&displays, &display_id, rect, &output).unwrap();
        assert_eq!(
            image::open(&output).unwrap().to_rgba8().get_pixel(0, 0).0,
            [11, 22, 33, 255]
        );
        drop(session);
        assert!(!session_path.exists());
        assert!(output.exists());

        assert!(
            select_in_session(&directory.path().join("cancelled"), |_| Ok(None))
                .unwrap()
                .is_none()
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn recorder_events_transition_through_pause_and_terminal_idle() {
        let hub = Arc::new(EventHub::default());
        let receiver = hub.subscribe();
        let recording = Arc::new(Mutex::new(RecordingSlot::default()));
        let weak = Arc::downgrade(&recording);

        forward_recording_event(&hub, &weak, RecEvent::Started);
        forward_recording_event(&hub, &weak, RecEvent::PausedChanged(true));
        forward_recording_event(&hub, &weak, RecEvent::Finished(PathBuf::from("done.mp4")));

        assert_eq!(recording.lock().unwrap().state, RecordingState::Idle);
        assert_eq!(
            receiver.recv().unwrap(),
            CaptureEvent::RecordingState(RecordingState::Recording { paused: false })
        );
        assert_eq!(
            receiver.recv().unwrap(),
            CaptureEvent::RecordingState(RecordingState::Recording { paused: true })
        );
        assert_eq!(
            receiver.recv().unwrap(),
            CaptureEvent::RecordingFinished(PathBuf::from("done.mp4"))
        );
        assert_eq!(
            receiver.recv().unwrap(),
            CaptureEvent::RecordingState(RecordingState::Idle)
        );
    }
}
