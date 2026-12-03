use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gpui::{prelude::*, *};
use wondershot_core::{cli::CliAction, settings::Settings};

use crate::{
    capture, capture_ui, desktop,
    document::{
        Document, EditStyle, Point as ImagePoint, SelectionControls, SelectionDragPreview,
        SelectionEdit, Tool,
    },
    integration::{self, AiOutput, AiTool},
    interaction::{self, Handle, SelectionGesture},
    media, native_drag,
    theme::Theme,
    video,
};

type ClipboardSink =
    Arc<dyn Fn(&[PathBuf], bool) -> Result<Option<arboard::Clipboard>, String> + Send + Sync>;

pub struct Editor {
    pub path: PathBuf,
    pub document: Option<Document>,
    pub preview: Arc<RenderImage>,
    pub dims: (u32, u32),
    pub can_undo: bool,
    pub can_redo: bool,
    pub save_error: bool,
    pub disk_revision: Option<(u64, std::time::SystemTime)>,
}

impl Editor {
    fn open(path: PathBuf) -> Result<Self, String> {
        let document = Document::open(&path)?;
        let pixels = document.render_preview()?;
        let disk_revision = source_revision(&path);
        Ok(Self {
            path,
            disk_revision,
            dims: pixels.dimensions(),
            preview: media::preview(pixels),
            can_undo: false,
            can_redo: false,
            document: Some(document),
            save_error: false,
        })
    }
}

pub struct PlayingVideo {
    pub path: PathBuf,
    pub session: video::VideoSession,
    pub frame: Option<Arc<RenderImage>>,
    pub playing: bool,
    pub position: f64,
    pub seek_generation: u64,
    pub range: Option<(f64, f64)>,
    pub gif: Option<GifOptions>,
    pub draw_blur: bool,
    pub draft: video::VideoDraftHistory,
    pub selected_blur: Option<usize>,
}

pub struct GifOptions {
    pub fps: i64,
    pub width: i64,
    pub use_range: bool,
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Copy, Debug)]
pub enum TimelineEdge {
    Start,
    End,
}

#[derive(Clone, Copy)]
pub enum TimelineDrag {
    Edge(TimelineEdge),
    Selection(f64),
}

#[derive(Clone, Copy)]
enum BlurSpanMode {
    Edge(TimelineEdge),
    Move(f64),
    Define(f64),
}

#[derive(Clone, Copy)]
pub struct BlurSpanDrag {
    pub index: usize,
    mode: BlurSpanMode,
    original: (f64, f64),
    pub range: (f64, f64),
    position: f64,
}

pub enum Active {
    Image(Box<Editor>),
    Video(Box<PlayingVideo>),
}

impl Active {
    pub fn path(&self) -> &Path {
        match self {
            Self::Image(editor) => &editor.path,
            Self::Video(editor) => &editor.path,
        }
    }
    fn image(&self) -> Option<&Editor> {
        if let Self::Image(editor) = self {
            Some(editor)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Capture,
    Recording,
    Output,
    Sharing,
    Ai,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Annotation,
    Stroke,
    TextSize,
    CornerRadius,
    FadeHeight,
    Color,
    CaptureDelay,
    Countdown,
    QuickTimeout,
    Hotkey,
    Library,
    DefaultStroke,
    DefaultTextSize,
    DefaultColor,
    DefaultCornerRadius,
    DefaultFadeHeight,
    DefaultVideoBlurStrength,
    SharePointQuery,
    GifFps,
    GifWidth,
    VideoBlurStrength,
    EditStart,
    EditEnd,
    BlurStart,
    BlurEnd,
    BlurX,
    BlurY,
    BlurWidth,
    BlurHeight,
    ExportGifStart,
    ExportGifEnd,
    ExportGifFps,
    ExportGifWidth,
    Extra(&'static str),
}

impl Field {
    pub fn secret(self) -> bool {
        matches!(
            self,
            Self::Extra("ai_api_key" | "s3_secret_key" | "azure_key")
        )
    }
}

pub struct TextInput {
    pub field: Field,
    pub title: &'static str,
    pub value: String,
    pub replace: bool,
    pub cursor: usize,
    pub anchor: Option<usize>,
    pub annotation: Option<ImagePoint>,
    pub annotation_item: Option<usize>,
    pub annotation_bounds: Option<[f64; 4]>,
}

impl TextInput {
    fn left(&self) -> usize {
        self.value[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn right(&self) -> usize {
        self.cursor
            + self.value[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8)
    }

    pub fn selection_range(&self) -> Option<std::ops::Range<usize>> {
        if self.replace && !self.value.is_empty() {
            return Some(0..self.value.len());
        }
        self.anchor
            .filter(|anchor| *anchor != self.cursor)
            .map(|anchor| anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    fn insert(&mut self, text: &str) {
        if let Some(range) = self.selection_range() {
            self.cursor = range.start;
            self.value.replace_range(range, "");
        }
        self.replace = false;
        self.anchor = None;
        self.value.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    fn delete(&mut self, backwards: bool) {
        if self.selection_range().is_some() {
            self.insert("");
        } else if backwards {
            let previous = self.left();
            self.value.replace_range(previous..self.cursor, "");
            self.cursor = previous;
        } else {
            self.value.replace_range(self.cursor..self.right(), "");
        }
        self.anchor = None;
    }

    fn navigate(&mut self, key: &str, word: bool, command: bool, extend: bool) {
        let original = self.cursor;
        let range = self.selection_range();
        self.replace = false;
        let line_start = self.value[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        let line_end = self.value[self.cursor..]
            .find('\n')
            .map_or(self.value.len(), |i| self.cursor + i);
        self.cursor = match key {
            "home" => {
                if command {
                    0
                } else {
                    line_start
                }
            }
            "end" => {
                if command {
                    self.value.len()
                } else {
                    line_end
                }
            }
            "left" if !extend && range.is_some() => range.unwrap().start,
            "right" if !extend && range.is_some() => range.unwrap().end,
            "left" if command => line_start,
            "right" if command => line_end,
            "left" if word => {
                let mut p = self.cursor;
                while p > 0 {
                    let c = self.value[..p].chars().next_back().unwrap();
                    if !c.is_whitespace() {
                        break;
                    }
                    p -= c.len_utf8();
                }
                while p > 0 {
                    let c = self.value[..p].chars().next_back().unwrap();
                    if c.is_whitespace() {
                        break;
                    }
                    p -= c.len_utf8();
                }
                p
            }
            "right" if word => {
                let mut p = self.cursor;
                while p < self.value.len() {
                    let c = self.value[p..].chars().next().unwrap();
                    if c.is_whitespace() {
                        break;
                    }
                    p += c.len_utf8();
                }
                while p < self.value.len() {
                    let c = self.value[p..].chars().next().unwrap();
                    if !c.is_whitespace() {
                        break;
                    }
                    p += c.len_utf8();
                }
                p
            }
            "left" => self.left(),
            "right" => self.right(),
            "up" | "down" => {
                let column = self.value[line_start..self.cursor].chars().count();
                let target = if key == "up" {
                    if line_start == 0 {
                        0..0
                    } else {
                        let end = line_start - 1;
                        let start = self.value[..end].rfind('\n').map_or(0, |i| i + 1);
                        start..end
                    }
                } else if line_end == self.value.len() {
                    self.value.len()..self.value.len()
                } else {
                    let start = line_end + 1;
                    let end = self.value[start..]
                        .find('\n')
                        .map_or(self.value.len(), |i| start + i);
                    start..end
                };
                target.start
                    + self.value[target.clone()]
                        .char_indices()
                        .nth(column)
                        .map_or(target.len(), |(i, _)| i)
            }
            _ => self.cursor,
        };
        if extend {
            self.anchor.get_or_insert(original);
        } else {
            self.anchor = None;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialog {
    Settings(SettingsTab),
    Capture,
    CapturePermission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Number {
    Stroke,
    TextSize,
    CornerRadius,
    FadeHeight,
    CaptureDelay,
    Countdown,
    QuickTimeout,
    GifFps,
    GifWidth,
    ExportGifFps,
    ExportGifWidth,
    DefaultStroke,
    DefaultTextSize,
    DefaultCornerRadius,
    DefaultFadeHeight,
    DefaultVideoBlurStrength,
    VideoBlurStrength,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Cursor,
    CopyAfterCapture,
    ShowAfterCapture,
    QuickActions,
    Mic,
    NoiseSuppression,
    CursorHalo,
    DarkTheme,
    PinOnTop,
    AutoShare,
    DefaultRounded,
    DefaultFade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsChoice {
    Microphone,
    Camera,
    ShareProvider,
}

#[derive(Clone, Debug)]
pub enum Command {
    CaptureMenu,
    Capture(capture::CaptureTarget),
    RequestCapturePermission,
    OpenCapturePermissionSettings,
    RefreshCapturePermission,
    Record(capture::RecordingTarget),
    RecordToggle,
    RecordPause,
    RecordStop,
    Import,
    Settings,
    SettingsTab(SettingsTab),
    SaveSettings,
    ChooseSetting(SettingsChoice),
    SetChoice(SettingsChoice, String),
    CloseDialog,
    Camera,
    Share,
    Tool(Tool),
    Undo,
    Redo,
    Ai(AiTool),
    More,
    ColorMenu,
    SetColor(u32),
    Nudge(Number, i64),
    EditNumber(Number),
    Rounded,
    Fade,
    Align(&'static str),
    Fit,
    Actual,
    ZoomIn,
    ZoomOut,
    Copy,
    SaveAs,
    RetrySave,
    Reveal,
    Pin,
    Trash,
    ShowShortcuts,
    DismissQuick,
    ConnectGraph,
    ConnectGraphDevice,
    DisconnectGraph,
    CopyGraphCode,
    TestAiConnection,
    FindSharePointSites,
    ChooseSharePointSite(String),
    ChooseSharePointDrive(String, String),
    UseOneDrive,
    UseSharePoint,
    EditField(Field, &'static str),
    Toggle(Setting),
    LibraryFolder,
    AddLibraryFolder,
    RemoveLibraryFolder(usize),
    Play,
    Seek(f64),
    Range,
    Trim,
    Cut,
    Frame,
    Gif,
    ExportGif,
    GifRange,
    AdjustTrim(TimelineEdge, f64),
    VideoBlur,
    ApplyBlur,
    ClearBlur,
    SelectBlur(usize),
    DeleteBlur,
    CloseWindow,
    Quit,
}

#[derive(Clone)]
pub enum Menu {
    Toolbar(Vec<crate::view::ToolButton>),
    Gallery { position: gpui::Point<Pixels> },
    Colors,
}

#[derive(Clone, Copy)]
pub struct Fit {
    pub bounds: Bounds<Pixels>,
    pub scale: f32,
    pub dims: (u32, u32),
}

impl Fit {
    pub fn new(
        view: Bounds<Pixels>,
        dims: (u32, u32),
        zoom: Option<f32>,
        pan: gpui::Point<Pixels>,
    ) -> Self {
        let scale = zoom.unwrap_or_else(|| {
            (f32::from(view.size.width) / dims.0 as f32)
                .min(f32::from(view.size.height) / dims.1 as f32)
                .clamp(0.0, 1.0)
        });
        let size = size(px(dims.0 as f32 * scale), px(dims.1 as f32 * scale));
        let margin = (view.size - size) / 2.0;
        Self {
            bounds: Bounds {
                origin: view.origin + point(margin.width, margin.height) + pan,
                size,
            },
            scale,
            dims,
        }
    }

    pub fn image_point(self, position: gpui::Point<Pixels>) -> ImagePoint {
        let rel = (position - self.bounds.origin) / self.scale.max(0.0001);
        [
            f64::from(f32::from(rel.x)).clamp(0.0, f64::from(self.dims.0)),
            f64::from(f32::from(rel.y)).clamp(0.0, f64::from(self.dims.1)),
        ]
    }

    pub fn unclamped_image_point(self, position: gpui::Point<Pixels>) -> ImagePoint {
        let rel = (position - self.bounds.origin) / self.scale.max(0.0001);
        [f64::from(f32::from(rel.x)), f64::from(f32::from(rel.y))]
    }

    pub fn screen_point(self, p: ImagePoint) -> gpui::Point<Pixels> {
        self.bounds.origin + point(px(p[0] as f32 * self.scale), px(p[1] as f32 * self.scale))
    }

    pub fn rect(self, [x, y, w, h]: [f64; 4]) -> Bounds<Pixels> {
        Bounds {
            origin: self.screen_point([x, y]),
            size: size(px(w as f32 * self.scale), px(h as f32 * self.scale)),
        }
    }
}

pub struct Drag {
    pub points: Vec<ImagePoint>,
    pub adjustment: Option<SelectionGesture>,
    pub video_adjustment: Option<VideoAdjustment>,
    pub selection_preview: Option<Arc<SelectionDragPreview>>,
}

#[derive(Clone, Copy)]
pub struct VideoAdjustment {
    pub index: usize,
    pub original: [f64; 4],
    pub resizing: bool,
}

impl VideoAdjustment {
    pub fn bounds(self, start: ImagePoint, end: ImagePoint, dims: (u32, u32)) -> [f64; 4] {
        let [x, y, w, h] = self.original;
        let (max_x, max_y) = (f64::from(dims.0), f64::from(dims.1));
        let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
        if self.resizing {
            [
                x,
                y,
                (w + dx).clamp(2., (max_x - x).max(2.)),
                (h + dy).clamp(2., (max_y - y).max(2.)),
            ]
        } else {
            [
                (x + dx).clamp(0., (max_x - w).max(0.)),
                (y + dy).clamp(0., (max_y - h).max(0.)),
                w,
                h,
            ]
        }
    }
}

enum PreviewSource {
    Image(Arc<SelectionDragPreview>, SelectionEdit),
    Video {
        path: PathBuf,
        position: f64,
        draft: video::VideoDraft,
        bounds: [f64; 4],
    },
}
struct SelectionPreviewRequest {
    source: PreviewSource,
    epoch: u64,
}

enum AfterText {
    Open(PathBuf),
    Command(Command),
    Drag(PathBuf),
}

enum DeferredAction {
    Command(Command),
    Open(PathBuf),
    Select(PathBuf, Modifiers),
    Drag(PathBuf),
}

pub struct Gallery {
    pub settings: Settings,
    settings_draft: Option<Settings>,
    pub settings_path: PathBuf,
    pub theme: Theme,
    pub focus: FocusHandle,
    pub gallery_focus: FocusHandle,
    pub active: Option<Active>,
    pub entries: Vec<media::Entry>,
    pub pins: Vec<PathBuf>,
    pub selected: HashSet<PathBuf>,
    pub anchor: Option<PathBuf>,
    pub tool: Tool,
    pub style: EditStyle,
    pub zoom: Option<f32>,
    pub pan: gpui::Point<Pixels>,
    pub fit: Option<Fit>,
    pub canvas_bounds: Option<Bounds<Pixels>>,
    pub timeline_bounds: Option<Bounds<Pixels>>,
    pub timeline_drag: Option<TimelineDrag>,
    pub blur_span_bounds: Option<Bounds<Pixels>>,
    pub blur_span_drag: Option<BlurSpanDrag>,
    pub drag: Option<Drag>,
    pub selection_drag_controls: Option<SelectionControls>,
    pub hover_handle: Option<Handle>,
    pub selection_drag_bounds: Option<[f64; 4]>,
    selection_preview_epoch: u64,
    selection_preview_running: bool,
    selection_preview_pending: Option<SelectionPreviewRequest>,
    pub panning: Option<(gpui::Point<Pixels>, gpui::Point<Pixels>)>,
    pub status: Option<(String, bool)>,
    pub busy: bool,
    pub clipboard: Option<arboard::Clipboard>,
    clipboard_sink: ClipboardSink,
    integrations: Arc<dyn integration::IntegrationBackend>,
    outbound_drag: bool,
    wayland_drag_video: Option<StagedVideoDrag>,
    desktop: desktop::DesktopIntegration,
    tray: Option<crate::tray::TrayMount>,
    pub menu: Option<Menu>,
    pub quick_actions: Option<PathBuf>,
    pub graph_code: Option<String>,
    pub graph_account: Option<String>,
    graph_attempt: u64,
    graph_auth: Option<wondershot_core::graph::InteractiveAuth>,
    pub sharepoint_query: String,
    pub sharepoint_sites: Vec<serde_json::Value>,
    pub sharepoint_drives: Vec<serde_json::Value>,
    pub sharepoint_site: Option<String>,
    pub sharepoint_mode: bool,
    pub settings_choice: Option<SettingsChoice>,
    pub devices: Option<Result<integration::MediaDevices, String>>,
    pub settings_message: Option<(String, bool)>,
    resume_share: Option<Output>,
    pub dialog: Option<Dialog>,
    permission_retry: Option<Command>,
    pub input: Option<TextInput>,
    after_text: Option<AfterText>,
    text_selecting: bool,
    deferred: VecDeque<DeferredAction>,
    pub watcher: Option<notify::RecommendedWatcher>,
    pub refreshing: bool,
    refresh_pending: bool,
    pub capture: Arc<dyn capture::CaptureBackend>,
    pub recording: Option<RecordingUi>,
    countdown: Option<WindowHandle<capture_ui::Countdown>>,
    recorded_while_busy: Option<PathBuf>,
    pub camera: Option<AnyWindowHandle>,
    recording_camera: bool,
    capture_library_pending: bool,
}

pub struct RecordingUi {
    pub paused: bool,
    pub elapsed: Duration,
}

struct StagedVideoDrag {
    source: PathBuf,
    modified: std::time::SystemTime,
    draft: video::VideoDraft,
    directory: tempfile::TempDir,
    path: PathBuf,
}

impl Gallery {
    pub fn new(
        settings: Settings,
        settings_path: PathBuf,
        action: CliAction,
        desktop: desktop::DesktopIntegration,
        desktop_actions: std::sync::mpsc::Receiver<CliAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let gallery_focus = cx.focus_handle();
        window.focus(&focus, cx);
        let dark = settings.extra.get("gpui_theme").map(String::as_str) != Some("light");
        let pins = media::read_pins(&settings_path);
        let capture = Self::capture_service(&settings);
        let standard_settings = Settings::default();
        let mut style = EditStyle::default();
        if settings.stroke_width != standard_settings.stroke_width {
            style.width = i64::from(settings.stroke_width.clamp(1, 64));
        }
        if settings.font_size != standard_settings.font_size {
            style.point_size = i64::from(settings.font_size.clamp(6, 96));
        }
        if settings.tool_color != standard_settings.tool_color
            && settings.tool_color.len() == 7
            && u32::from_str_radix(settings.tool_color.trim_start_matches('#'), 16).is_ok()
        {
            style.color = format!("{}ff", settings.tool_color);
        }
        let mut app = Self {
            settings,
            settings_draft: None,
            settings_path,
            theme: if dark { Theme::DARK } else { Theme::LIGHT },
            active: None,
            entries: Vec::new(),
            pins,
            selected: HashSet::new(),
            anchor: None,
            focus,
            gallery_focus,
            tool: Tool::Select,
            style,
            zoom: None,
            pan: point(px(0.), px(0.)),
            fit: None,
            canvas_bounds: None,
            timeline_bounds: None,
            timeline_drag: None,
            blur_span_bounds: None,
            blur_span_drag: None,
            drag: None,
            selection_drag_controls: None,
            hover_handle: None,
            selection_drag_bounds: None,
            selection_preview_epoch: 0,
            selection_preview_running: false,
            selection_preview_pending: None,
            panning: None,
            status: None,
            busy: false,
            clipboard: None,
            integrations: Arc::new(integration::NativeIntegrations),
            clipboard_sink: Arc::new(|paths, image| {
                if image {
                    media::copy_image(&paths[0])
                } else {
                    media::copy_files(paths)
                }
            }),
            outbound_drag: false,
            wayland_drag_video: None,
            desktop,
            tray: None,
            menu: None,
            quick_actions: None,
            graph_code: None,
            graph_account: None,
            graph_attempt: 0,
            graph_auth: None,
            sharepoint_query: String::new(),
            sharepoint_sites: Vec::new(),
            sharepoint_drives: Vec::new(),
            sharepoint_site: None,
            sharepoint_mode: false,
            settings_choice: None,
            devices: None,
            settings_message: None,
            resume_share: None,
            dialog: None,
            permission_retry: None,
            input: None,
            after_text: None,
            text_selecting: false,
            deferred: VecDeque::new(),
            watcher: None,
            refreshing: false,
            refresh_pending: false,
            capture,
            recording: None,
            countdown: None,
            recorded_while_busy: None,
            camera: None,
            recording_camera: false,
            capture_library_pending: false,
        };
        if !cfg!(test) {
            app.watch_library(window, cx);
            app.watch_capture(window, cx);
            app.watch_desktop(desktop_actions, Self::launch_action, window, cx);
            {
                let (tx, rx) = std::sync::mpsc::channel();
                if let Ok(tray) = crate::tray::TrayMount::new(tx) {
                    app.tray = Some(tray);
                    app.watch_desktop(rx, Self::tray_action, window, cx);
                }
            }
        }
        window.on_window_should_close(cx, |window, cx| {
            if let Some(Some(gallery)) = window.root::<Gallery>() {
                gallery.update(cx, |app, cx| app.command(Command::CloseWindow, window, cx));
                false
            } else {
                true
            }
        });
        app.reload(window, cx);
        window.on_next_frame(move |window, cx| {
            if let Some(Some(gallery)) = window.root::<Gallery>() {
                gallery.update(cx, |app, cx| app.launch_action(action, window, cx));
            }
        });
        app
    }

    pub fn editor(&self) -> Option<&Editor> {
        self.active.as_ref().and_then(Active::image)
    }
    fn editor_mut(&mut self) -> Option<&mut Editor> {
        if let Some(Active::Image(editor)) = &mut self.active {
            Some(editor)
        } else {
            None
        }
    }
    pub fn video(&self) -> Option<&PlayingVideo> {
        if let Some(Active::Video(video)) = &self.active {
            Some(video)
        } else {
            None
        }
    }
    fn video_mut(&mut self) -> Option<&mut PlayingVideo> {
        if let Some(Active::Video(video)) = &mut self.active {
            Some(video)
        } else {
            None
        }
    }
    pub fn path(&self) -> Option<&Path> {
        self.active.as_ref().map(Active::path)
    }

    pub fn report(&mut self, error: impl Into<String>, cx: &mut Context<Self>) {
        self.status = Some((error.into(), true));
        cx.notify();
    }

    fn job<T: Send + 'static>(
        &mut self,
        label: &str,
        window: &Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        finish: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.menu = None;
        self.status = Some((label.into(), false));
        cx.notify();
        let work = cx.background_executor().spawn(async move { work() });
        cx.spawn_in(window, async move |entity, cx| {
            let result = work.await;
            let _ = entity.update_in(cx, |app, window, cx| {
                app.busy = false;
                app.status = None;
                match result {
                    Ok(value) => finish(app, value, window, cx),
                    Err(error) => app.status = Some((error, true)),
                }
                if !app.busy {
                    if let Some(path) = app.recorded_while_busy.take() {
                        app.open(path, window, cx);
                    }
                }
                app.drain_deferred(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn launch_action(
        &mut self,
        action: CliAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            CliAction::Edit(path) => self.open(PathBuf::from(path), window, cx),
            CliAction::Import(paths) => {
                self.import(paths.into_iter().map(PathBuf::from).collect(), window, cx)
            }
            CliAction::Capture => {
                self.command(Command::Capture(capture::CaptureTarget::Region), window, cx)
            }
            CliAction::Fullscreen => {
                self.command(Command::Capture(capture::CaptureTarget::Screen), window, cx)
            }
            CliAction::Quit => self.command(Command::Quit, window, cx),
            CliAction::Launch => Self::activate(window, cx),
            CliAction::OpenUrl(url) => self.receive_graph_callback(url, window, cx),
            _ => {}
        }
    }

    fn minimize_window(window: &mut Window) {
        // GPUI's test platform does not implement native minimization. Keep
        // this OS-only effect outside the controller state-machine tests.
        #[cfg(not(test))]
        window.minimize_window();
        #[cfg(test)]
        let _ = window;
    }

    fn activate(window: &mut Window, cx: &mut App) {
        cx.activate(true);
        window.activate_window();
    }

    fn tray_action(
        &mut self,
        action: crate::tray::TrayAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            crate::tray::TrayAction::RecordToggle => {
                self.command(Command::RecordToggle, window, cx)
            }
            crate::tray::TrayAction::Open => Self::activate(window, cx),
            crate::tray::TrayAction::Quit => self.command(Command::Quit, window, cx),
        }
    }

    fn watch_desktop<A: Send + 'static>(
        &self,
        actions: std::sync::mpsc::Receiver<A>,
        dispatch: fn(&mut Self, A, &mut Window, &mut Context<Self>),
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (tx, rx) = async_channel::bounded(32);
        std::thread::spawn(move || {
            while let Ok(action) = actions.recv() {
                if tx.send_blocking(action).is_err() {
                    break;
                }
            }
        });
        cx.spawn_in(window, async move |entity, cx| {
            while let Ok(action) = rx.recv().await {
                if entity
                    .update_in(cx, |app, window, cx| dispatch(app, action, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn watch_library(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Ok((watcher, changes)) = media::watch(&self.settings.library_dirs()) {
            self.watcher = Some(watcher);
            let timer = cx.background_executor().clone();
            cx.spawn_in(window, async move |app, cx| {
                while changes.recv().await.is_ok() {
                    timer.timer(Duration::from_millis(130)).await;
                    while changes.try_recv().is_ok() {}
                    if app
                        .update_in(cx, |app, window, cx| app.reload(window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    pub fn reload(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.refreshing {
            self.refresh_pending = true;
            return;
        }
        self.refreshing = true;
        let settings = self.settings.clone();
        let pins = self.pins.clone();
        let cached: HashMap<_, _> = self
            .entries
            .iter()
            .filter_map(|entry| {
                entry.thumbnail.clone().map(|thumbnail| {
                    (
                        (entry.capture.path.clone(), entry.capture.created_at),
                        thumbnail,
                    )
                })
            })
            .collect();
        let work = cx.background_executor().spawn(async move {
            media::scan(&settings, &pins)
                .into_iter()
                .map(|capture| {
                    if let Some(image) = cached.get(&(capture.path.clone(), capture.created_at)) {
                        media::Entry {
                            capture,
                            thumbnail: Some(image.clone()),
                        }
                    } else {
                        media::entry(capture)
                    }
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |entity, cx| {
            let entries = work.await;
            let _ = entity.update_in(cx, |app, window, cx| {
                app.refreshing = false;
                let new_images: HashSet<_> = entries
                    .iter()
                    .filter_map(|entry| entry.thumbnail.as_ref().map(|img| img.id))
                    .collect();
                for entry in std::mem::replace(&mut app.entries, entries) {
                    if let Some(image) = entry.thumbnail
                        && !new_images.contains(&image.id)
                    {
                        cx.drop_image(image, Some(window));
                    }
                }
                let changed = app
                    .editor()
                    .filter(|editor| {
                        !editor.save_error && editor.disk_revision != source_revision(&editor.path)
                    })
                    .map(|editor| editor.path.clone());
                if !app.busy && app.input.is_none() && app.drag.is_none() {
                    if let Some(path) = changed {
                        app.open(path, window, cx);
                    }
                }
                if std::mem::take(&mut app.refresh_pending) {
                    app.reload(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn select_entry(
        &mut self,
        path: PathBuf,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor().is_some_and(|editor| editor.save_error)
            && (self.path() != Some(path.as_path()) || modifiers.control || modifiers.platform)
        {
            self.report(
                "Edits have not been saved. Retry save before switching captures.",
                cx,
            );
            return;
        }
        if self.busy {
            self.deferred
                .push_back(DeferredAction::Select(path, modifiers));
            return;
        }
        window.focus(&self.gallery_focus, cx);
        self.menu = None;
        if modifiers.shift
            && let Some(anchor) = &self.anchor
            && let Some(start) = self
                .entries
                .iter()
                .position(|entry| &entry.capture.path == anchor)
            && let Some(end) = self
                .entries
                .iter()
                .position(|entry| entry.capture.path == path)
        {
            self.selected = self.entries[start.min(end)..=start.max(end)]
                .iter()
                .map(|entry| entry.capture.path.clone())
                .collect();
        } else if modifiers.control || modifiers.platform {
            if !self.selected.insert(path.clone()) {
                self.selected.remove(&path);
                if self.path() == Some(path.as_path()) {
                    let replacement = self
                        .entries
                        .iter()
                        .find(|entry| self.selected.contains(&entry.capture.path))
                        .map(|entry| entry.capture.path.clone());
                    if let Some(path) = replacement {
                        self.open(path, window, cx);
                    } else {
                        self.close_active(window, cx);
                    }
                }
                cx.notify();
                return;
            }
            self.anchor = Some(path.clone());
        } else {
            self.selected.clear();
            self.selected.insert(path.clone());
            self.anchor = Some(path.clone());
        }
        self.open(path, window, cx);
        cx.notify();
    }

    fn step_filmstrip(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.entries.len().checked_sub(1) else {
            return;
        };
        let current = self.path().and_then(|path| {
            self.entries
                .iter()
                .position(|entry| entry.capture.path == path)
        });
        let next = current.map_or(0, |index| index.saturating_add_signed(delta).min(last));
        if Some(next) != current {
            self.select_entry(
                self.entries[next].capture.path.clone(),
                Modifiers::default(),
                window,
                cx,
            );
        }
    }

    fn video_draft_for_path(&self, path: &Path) -> Result<video::VideoDraft, String> {
        if let Some(active) = self.video().filter(|video| video.path == path) {
            return Ok(active.draft.current().clone());
        }
        Ok(video::VideoDraft::load(path)?.unwrap_or_default())
    }

    pub fn drag_out(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            self.deferred.push_back(DeferredAction::Drag(path));
            return;
        }
        if self.outbound_drag {
            return;
        }
        if self
            .input
            .as_ref()
            .is_some_and(|input| input.field == Field::Annotation)
        {
            self.after_text = Some(AfterText::Drag(path));
            self.submit_input(window, cx);
            self.finish_text_action(window, cx);
            return;
        }
        if let Some(editor) = self.editor()
            && editor.path == path
            && editor.save_error
        {
            self.report("Save the current edits before dragging", cx);
            return;
        }
        let video = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(wondershot_core::library::is_video_ext);
        if native_drag::wayland_session() {
            if video {
                self.prepare_wayland_video(path, window, cx);
            }
            return;
        }
        if video {
            let directory = self.settings.library_dir.clone();
            let draft = match self.video_draft_for_path(&path) {
                Ok(draft) => draft,
                Err(error) => {
                    self.report(error, cx);
                    return;
                }
            };
            self.job(
                "Preparing video…",
                window,
                cx,
                move || Output::Video(path, draft, directory).prepare(),
                |app, path, window, cx| app.begin_drag(path, window, cx),
            );
        } else {
            self.begin_drag(path, window, cx);
        }
    }

    fn prepare_wayland_video(&mut self, source: PathBuf, window: &Window, cx: &mut Context<Self>) {
        let draft = match self.video_draft_for_path(&source) {
            Ok(draft) if !draft.redactions.is_empty() => draft,
            Ok(_) => return,
            Err(error) => {
                self.report(error, cx);
                return;
            }
        };
        let modified = match fs::metadata(&source).and_then(|meta| meta.modified()) {
            Ok(modified) => modified,
            Err(error) => {
                self.report(error.to_string(), cx);
                return;
            }
        };
        if self.wayland_drag_video.as_ref().is_some_and(|staged| {
            staged.source == source && staged.modified == modified && staged.draft == draft
        }) {
            return;
        }
        self.job(
            "Preparing video with blur edits…",
            window,
            cx,
            move || {
                let directory = tempfile::Builder::new()
                    .prefix("wondershot-wayland-dnd-")
                    .tempdir()
                    .map_err(|error| error.to_string())?;
                let path = video::VideoEditor::new(directory.path()).apply_blur(
                    &source,
                    &draft.redactions,
                    draft.blur,
                )?;
                Ok(StagedVideoDrag {
                    source,
                    modified,
                    draft,
                    directory,
                    path,
                })
            },
            |app, staged, _, _| {
                app.wayland_drag_video = Some(staged);
                app.status = Some(("Video is ready to drag".into(), false));
            },
        );
    }

    pub fn wayland_file_payload(
        &mut self,
        source: &Path,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<ExternalDragPayload> {
        if !native_drag::wayland_session() || self.busy {
            return None;
        }
        if self
            .editor()
            .is_some_and(|editor| editor.path == source && editor.save_error)
        {
            return None;
        }
        let is_video = source
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(wondershot_core::library::is_video_ext);
        let edited = if is_video {
            match self.video_draft_for_path(source) {
                Ok(draft) => (!draft.redactions.is_empty()).then_some(draft),
                Err(error) => {
                    self.report(error, cx);
                    return None;
                }
            }
        } else {
            None
        };
        let (staging, path) = if let Some(draft) = edited {
            let modified = fs::metadata(source).and_then(|meta| meta.modified()).ok()?;
            if self.wayland_drag_video.as_ref().is_some_and(|staged| {
                staged.source == source && staged.modified == modified && staged.draft == draft
            }) {
                let staged = self.wayland_drag_video.take()?;
                (staged.directory, staged.path)
            } else {
                self.prepare_wayland_video(source.to_path_buf(), window, cx);
                return None;
            }
        } else {
            match native_drag::stage_wayland_file(source) {
                Ok(staged) => staged,
                Err(error) => {
                    self.report(error, cx);
                    return None;
                }
            }
        };
        let timer = cx.background_executor().timer(Duration::from_secs(120));
        cx.background_executor()
            .spawn(async move {
                timer.await;
                drop(staging);
            })
            .detach();
        Some(ExternalDragPayload::Files(FileDragPaths::new([(
            path, false,
        )])))
    }

    fn begin_drag(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let drag = match self.integrations.start_drag(&path, window) {
            Ok(drag) => drag,
            Err(error) => {
                self.report(error, cx);
                return;
            }
        };
        self.outbound_drag = true;
        cx.spawn_in(window, async move |entity, cx| {
            let outcome = drag.wait().await;
            let _ = entity.update_in(cx, |app, window, cx| {
                app.outbound_drag = false;
                cx.stop_active_drag(window);
                if let Err(error) = outcome {
                    app.report(error, cx);
                }
            });
        })
        .detach();
    }

    pub fn gallery_menu(
        &mut self,
        path: PathBuf,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selected.contains(&path) {
            self.select_entry(path, Modifiers::default(), window, cx);
        }
        self.menu = Some(Menu::Gallery { position });
        cx.notify();
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor().is_some_and(|editor| editor.save_error)
            && self.path() != Some(path.as_path())
        {
            self.report(
                "Edits have not been saved. Retry save before switching captures.",
                cx,
            );
            return;
        }
        if self.busy {
            self.deferred.push_back(DeferredAction::Open(path));
            return;
        }
        if self
            .input
            .as_ref()
            .is_some_and(|input| input.field == Field::Annotation)
        {
            self.after_text = Some(AfterText::Open(path));
            self.submit_input(window, cx);
            self.finish_text_action(window, cx);
            return;
        }
        if self.path() == Some(path.as_path())
            && self.editor().is_none_or(|editor| {
                editor.disk_revision == source_revision(&path) || editor.save_error
            })
        {
            return;
        }
        let video = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(wondershot_core::library::is_video_ext);
        if video {
            self.open_video(path, window, cx);
            return;
        }
        self.job(
            "Opening image…",
            window,
            cx,
            move || Editor::open(path),
            |app, editor, window, cx| app.install(Active::Image(Box::new(editor)), window, cx),
        );
    }

    fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_preview_epoch = self.selection_preview_epoch.wrapping_add(1);
        self.selection_preview_pending = None;
        self.selection_drag_bounds = None;
        self.selection_drag_controls = None;
        match self.active.take() {
            Some(Active::Image(editor)) => cx.drop_image(editor.preview, Some(window)),
            Some(Active::Video(video)) => {
                if let Some(frame) = video.frame {
                    cx.drop_image(frame, Some(window));
                }
            }
            None => {}
        }
        self.fit = None;
        self.timeline_drag = None;
        self.blur_span_drag = None;
    }

    fn install(&mut self, active: Active, window: &mut Window, cx: &mut Context<Self>) {
        let path = active.path().to_path_buf();
        self.close_active(window, cx);
        if !self.selected.contains(&path) {
            self.selected.clear();
            self.anchor = Some(path.clone());
            self.selected.insert(path);
        }
        self.active = Some(active);
        self.zoom = None;
        self.pan = point(px(0.), px(0.));
        self.drag = None;
    }

    fn edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Document) -> Result<bool, String>,
    ) {
        if self.busy {
            return;
        }
        let Some(editor) = self.editor_mut() else {
            return;
        };
        let Some(document) = &mut editor.document else {
            return;
        };
        if let Some(reason) = document.write_block_reason().map(str::to_owned) {
            self.report(reason, cx);
            return;
        }
        match change(document) {
            Ok(true) => {}
            Ok(false) => {
                self.selection_drag_controls = None;
                if self.selection_drag_bounds.take().is_some() {
                    self.refresh_editor_preview(window, cx);
                }
                cx.notify();
                return;
            }
            Err(error) => {
                self.report(error, cx);
                return;
            }
        }
        let document = editor.document.take().expect("open document");
        self.job(
            "Saving…",
            window,
            cx,
            move || {
                let preview = document
                    .render_preview()
                    .map(|pixels| (pixels.dimensions(), media::preview(pixels)));
                let save = document.autosave_atomic();
                let revision = source_revision(document.path());
                Ok((document, preview, save, revision))
            },
            |app, (document, preview, save, revision), window, cx| {
                let editor = app.editor_mut().expect("open editor during save");
                editor.can_undo = document.can_undo();
                editor.can_redo = document.can_redo();
                editor.document = Some(document);
                editor.save_error = save.is_err();
                if save.is_ok() {
                    editor.disk_revision = revision;
                }
                match preview {
                    Ok((dims, image)) => {
                        editor.dims = dims;
                        cx.drop_image(std::mem::replace(&mut editor.preview, image), Some(window));
                    }
                    Err(error) => app.report(error, cx),
                }
                if let Err(error) = save {
                    app.report(format!("Save failed. {error}"), cx);
                }
                app.selection_drag_bounds = None;
                app.selection_drag_controls = None;
                app.sync_selection_style();
                app.reload(window, cx);
                app.finish_text_action(window, cx);
            },
        );
    }

    fn import(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let dir = PathBuf::from(&self.settings.library_dir);
        self.job(
            "Importing…",
            window,
            cx,
            move || media::import(&dir, &paths),
            |app, paths, window, cx| {
                app.reload(window, cx);
                if let Some(path) = paths.into_iter().last() {
                    app.open(path, window, cx);
                }
            },
        );
    }

    pub fn drop_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.import(paths.paths().to_vec(), window, cx);
    }

    fn choose_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import images or videos".into()),
        });
        cx.spawn_in(window, async move |entity, cx| {
            let result = picker.await;
            let _ = entity.update_in(cx, |app, window, cx| match result {
                Ok(Ok(Some(paths))) => app.import(paths, window, cx),
                Ok(Ok(None)) => {}
                Ok(Err(error)) => app.report(error.to_string(), cx),
                Err(error) => app.report(error.to_string(), cx),
            });
        })
        .detach();
    }

    fn capture_service(settings: &Settings) -> Arc<dyn capture::CaptureBackend> {
        Arc::new(capture::CaptureService::new(&settings.library_dir))
    }

    fn receive_capture_event(
        &mut self,
        event: capture::CaptureEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            capture::CaptureEvent::RecordingState(state) => match state {
                capture::RecordingState::Idle => {
                    self.recording = None;
                    self.close_recording_camera(cx);
                    if std::mem::take(&mut self.capture_library_pending) {
                        self.capture = Self::capture_service(&self.settings);
                        self.watch_capture(window, cx);
                    }
                }
                capture::RecordingState::Recording { paused } => {
                    self.recording
                        .get_or_insert(RecordingUi {
                            paused,
                            elapsed: Duration::ZERO,
                        })
                        .paused = paused;
                }
                _ => {}
            },
            capture::CaptureEvent::RecordingTick(text) => {
                if let Some(recording) = &mut self.recording {
                    let parts: Vec<_> = text
                        .trim()
                        .split(':')
                        .map(|p| p.parse::<u64>().unwrap_or(0))
                        .collect();
                    let seconds = parts.iter().fold(0u64, |time, part| {
                        time.saturating_mul(60).saturating_add(*part)
                    });
                    recording.elapsed = Duration::from_secs(seconds);
                }
            }
            capture::CaptureEvent::RecordingFinished(path) => {
                self.reload(window, cx);
                if self.busy {
                    self.recorded_while_busy = Some(path);
                } else {
                    self.open(path, window, cx);
                }
                window.activate_window();
            }
            capture::CaptureEvent::RecordingFailed(error) => self.report(error, cx),
            capture::CaptureEvent::Captured(_) => {}
        }
        cx.notify();
    }

    fn watch_capture(&mut self, window: &Window, cx: &mut Context<Self>) {
        let events = self.capture.subscribe();
        let (sender, receiver) = async_channel::unbounded();
        std::thread::spawn(move || {
            while let Ok(event) = events.recv() {
                if sender.send_blocking(event).is_err() {
                    break;
                }
            }
        });
        cx.spawn_in(window, async move |entity, cx| {
            while let Ok(event) = receiver.recv().await {
                if entity
                    .update_in(cx, |app, window, cx| {
                        app.receive_capture_event(event, window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn take_capture(
        &mut self,
        target: capture::CaptureTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.countdown.is_some() {
            return;
        }
        if !self.capture.permission().granted {
            self.dialog = Some(Dialog::CapturePermission);
            self.permission_retry = Some(Command::Capture(target));
            window.activate_window();
            return;
        }
        self.dialog = None;
        self.input = None;
        Self::minimize_window(window);
        let service = self.capture.clone();
        let request = capture::CaptureRequest {
            target,
            capture_cursor: self.settings.capture_cursor,
            delay: Duration::from_millis(400)
                + Duration::from_secs(u64::from(self.settings.capture_delay)),
        };
        let copy = self.settings.copy_after_capture;
        let sink = self.clipboard_sink.clone();
        let effects = wondershot_core::editor::Effects {
            rounded: self.settings.effect_rounded,
            corner_radius: i64::from(self.settings.effect_corner_radius),
            fade: self.settings.effect_fade,
            fade_height: i64::from(self.settings.effect_fade_height),
        };
        self.job(
            "Capturing…",
            window,
            cx,
            move || {
                let result = service
                    .capture(request)
                    .map_err(|e| e.to_string())
                    .and_then(|result| {
                        if (effects.rounded || effects.fade)
                            && let capture::CaptureResult::Captured { path, .. } = &result
                        {
                            let mut document = Document::open(path)?;
                            document.set_effects(effects);
                            document.autosave_atomic()?;
                        }
                        Ok(result)
                    });
                let clipboard = if let Ok(capture::CaptureResult::Captured { path, .. }) = &result
                    && copy
                {
                    sink(&[path.clone()], true)
                } else {
                    Ok(None)
                };
                Ok((result, clipboard))
            },
            |app, (result, clipboard), window, cx| match result {
                Ok(capture::CaptureResult::Captured { path, .. }) => {
                    app.reload(window, cx);
                    match clipboard {
                        Ok(Some(owner)) => app.clipboard = Some(owner),
                        Err(error) => app.report(error, cx),
                        Ok(None) => {}
                    }
                    app.auto_share_capture(path.clone(), window, cx);
                    if app.settings.show_gallery_after_capture || app.settings.quick_bar_enabled {
                        window.activate_window();
                        app.open(path.clone(), window, cx);
                    }
                    if app.settings.quick_bar_enabled {
                        app.show_quick_actions(path, window, cx);
                    }
                }
                Ok(capture::CaptureResult::Record { rect }) => {
                    app.record_selected(capture::RecordingTarget::Region, Some(rect), window, cx);
                }
                Ok(capture::CaptureResult::Cancelled) => window.activate_window(),
                Err(error) => {
                    window.activate_window();
                    app.report(error, cx);
                }
            },
        );
    }

    fn show_quick_actions(&mut self, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        self.quick_actions = Some(path.clone());
        let timer = cx
            .background_executor()
            .timer(Duration::from_secs(u64::from(
                self.settings.quick_bar_timeout.clamp(2, 60),
            )));
        cx.spawn_in(window, async move |entity, cx| {
            timer.await;
            let _ = entity.update_in(cx, |app, _, cx| {
                if app.quick_actions.as_ref() == Some(&path) {
                    app.quick_actions = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn record(
        &mut self,
        target: capture::RecordingTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.recording.is_some() || self.countdown.is_some() {
            return;
        }
        if !self.capture.permission().granted {
            self.dialog = Some(Dialog::CapturePermission);
            self.permission_retry = Some(Command::Record(target));
            window.activate_window();
            return;
        }
        self.dialog = None;
        let needs_picker = target == capture::RecordingTarget::Region
            || (cfg!(any(target_os = "windows", target_os = "macos"))
                && target == capture::RecordingTarget::Window);
        if !needs_picker {
            self.record_selected(target, None, window, cx);
            return;
        }
        let service = self.capture.clone();
        let cursor = self.settings.capture_cursor;
        Self::minimize_window(window);
        self.job(
            "Selecting a recording area…",
            window,
            cx,
            move || {
                std::thread::sleep(Duration::from_millis(400));
                Ok(service.select_recording_rect(target, cursor))
            },
            move |app, result, window, cx| match result {
                Ok(Some(rect)) => app.record_selected(target, Some(rect), window, cx),
                Ok(None) => window.activate_window(),
                Err(error) => {
                    window.activate_window();
                    app.report(error.to_string(), cx);
                }
            },
        );
    }

    fn record_selected(
        &mut self,
        target: capture::RecordingTarget,
        rect: Option<capture::ScreenRect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.recording.is_some() || self.countdown.is_some() {
            window.activate_window();
            return;
        }
        let seconds = self.settings.record_countdown;
        if seconds == 0 {
            self.start_recording(target, rect, window, cx);
            return;
        }
        Self::minimize_window(window);
        match capture_ui::show_countdown(seconds, window, cx) {
            Ok((countdown, result)) => {
                self.countdown = Some(countdown);
                cx.spawn_in(window, async move |entity, cx| {
                    let start = result.recv().await.unwrap_or(false);
                    let _ = entity.update_in(cx, |app, window, cx| {
                        app.countdown = None;
                        if start {
                            app.start_recording(target, rect, window, cx);
                        } else {
                            window.activate_window();
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Err(error) => {
                window.activate_window();
                self.report(error.to_string(), cx);
            }
        }
    }

    fn start_recording(
        &mut self,
        target: capture::RecordingTarget,
        rect: Option<capture::ScreenRect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let service = self.capture.clone();
        let request = capture::RecordingRequest {
            target,
            rect,
            capture_cursor: self.settings.capture_cursor,
            microphone: self.settings.mic_enabled,
            microphone_device: self.settings.mic_device.clone(),
            noise_suppression: self.settings.noise_suppression,
            cursor_halo: self.settings.record_cursor_halo,
        };
        Self::minimize_window(window);
        if !self.settings.camera_device.is_empty() && self.camera.is_none() {
            self.toggle_camera(window, cx);
            self.recording_camera = self.camera.is_some();
        }
        self.job(
            "Starting recording…",
            window,
            cx,
            move || {
                std::thread::sleep(Duration::from_millis(400));
                Ok(service.start_recording(request))
            },
            |app, result, window, cx| {
                window.activate_window();
                match result {
                    Ok(capture::RecordingStart::Started) => {}
                    Ok(capture::RecordingStart::Cancelled) => app.close_recording_camera(cx),
                    Err(error) => {
                        app.close_recording_camera(cx);
                        app.report(error.to_string(), cx);
                    }
                }
            },
        );
    }

    fn close_recording_camera(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.recording_camera)
            && let Some(camera) = self.camera.take()
        {
            let _ = camera.update(cx, |_, window, _| window.remove_window());
        }
    }

    fn add_annotation(
        &mut self,
        tool: Tool,
        points: Vec<ImagePoint>,
        style: EditStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit(window, cx, move |document| {
            document
                .add_annotation(tool, &points, &style)
                .map(|item| item.is_some())
        });
    }

    fn begin_text(
        &mut self,
        at: ImagePoint,
        existing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = existing
            .then(|| self.editor()?.document.as_ref()?.selected_text())
            .flatten();
        let (annotation_item, value, at) = if let Some((index, text, point, style)) = selected {
            self.style = style;
            (Some(index), text, point)
        } else {
            (None, String::new(), at)
        };
        self.input = Some(TextInput {
            field: Field::Annotation,
            title: "Annotation text",
            cursor: value.len(),
            anchor: None,
            value,
            replace: false,
            annotation: Some(at),
            annotation_item,
            annotation_bounds: None,
        });
        window.focus(&self.focus, cx);
        self.status = Some((
            if cfg!(target_os = "macos") {
                "Type on the image. Click outside or press ⌘Enter to finish; Esc to cancel."
            } else {
                "Type on the image. Click outside or press Ctrl+Enter to finish; Esc to cancel."
            }
            .into(),
            false,
        ));
        self.refresh_editor_preview(window, cx);
    }

    fn refresh_editor_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.editor().and_then(|editor| editor.document.as_ref()) else {
            return;
        };
        let result = if let Some(input) = self
            .input
            .as_ref()
            .filter(|input| input.field == Field::Annotation)
        {
            document
                .text_draft_preview(
                    input.annotation_item,
                    input.annotation.unwrap_or_default(),
                    &input.value,
                    &self.style,
                )
                .map(|(image, bounds)| (image, Some(bounds)))
        } else {
            document.render_preview().map(|image| (image, None))
        };
        match result {
            Ok((pixels, bounds)) => {
                if let Some(input) = &mut self.input {
                    input.annotation_bounds = bounds;
                }
                if let Some(editor) = self.editor_mut() {
                    editor.dims = pixels.dimensions();
                    cx.drop_image(
                        std::mem::replace(&mut editor.preview, media::preview(pixels)),
                        Some(window),
                    );
                }
            }
            Err(error) => self.report(error, cx),
        }
        cx.notify();
    }

    fn drain_deferred(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while !self.busy {
            let Some(action) = self.deferred.pop_front() else {
                break;
            };
            match action {
                DeferredAction::Command(command) => self.command(command, window, cx),
                DeferredAction::Open(path) => self.open(path, window, cx),
                DeferredAction::Select(path, modifiers) => {
                    self.select_entry(path, modifiers, window, cx)
                }
                DeferredAction::Drag(path) => self.drag_out(path, window, cx),
            }
        }
    }

    fn finish_text_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.input.is_some() {
            return;
        }
        match self.after_text.take() {
            Some(AfterText::Open(path)) => self.open(path, window, cx),
            Some(AfterText::Command(command)) => self.command(command, window, cx),
            Some(AfterText::Drag(path)) => self.drag_out(path, window, cx),
            None => {}
        }
    }

    fn cancel_selection_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_preview_epoch = self.selection_preview_epoch.wrapping_add(1);
        self.selection_preview_pending = None;
        self.selection_drag_controls = None;
        if self.selection_drag_bounds.take().is_some() {
            if self.video().is_some() {
                self.refresh_video_frame(window, cx);
            } else {
                self.refresh_editor_preview(window, cx);
            }
        }
    }

    fn start_selection_preview(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.selection_preview_running {
            return;
        }
        let Some(request) = self.selection_preview_pending.take() else {
            return;
        };
        self.selection_preview_running = true;
        let epoch = request.epoch;
        let task = cx.background_executor().spawn(async move {
            match request.source {
                PreviewSource::Image(snapshot, edit) => {
                    let controls = snapshot.controls(edit);
                    snapshot.render_edit(edit).map(|(pixels, bounds)| {
                        let dims = pixels.dimensions();
                        (media::preview(pixels), dims, bounds, controls)
                    })
                }
                PreviewSource::Video {
                    path,
                    position,
                    draft,
                    bounds,
                } => {
                    let session = video::VideoSession::open(path)?;
                    let frame = session.decode_frame_at(position)?;
                    let dims = frame.image.dimensions();
                    Ok((video_preview(frame, &draft), dims, bounds, None))
                }
            }
        });
        cx.spawn_in(window, async move |entity, cx| {
            let result = task.await;
            let _ = entity.update_in(cx, |app, window, cx| {
                app.selection_preview_running = false;
                if app.selection_preview_epoch == epoch
                    && app.drag.as_ref().is_some_and(|drag| {
                        drag.selection_preview.is_some() || drag.video_adjustment.is_some()
                    })
                {
                    match result {
                        Ok((image, dims, bounds, controls)) => {
                            if let Some(editor) = app.editor_mut() {
                                editor.dims = dims;
                                cx.drop_image(
                                    std::mem::replace(&mut editor.preview, image),
                                    Some(window),
                                );
                            } else if let Some(video) = app.video_mut() {
                                if let Some(old) = video.frame.replace(image) {
                                    cx.drop_image(old, Some(window));
                                }
                            }
                            app.selection_drag_bounds = Some(bounds);
                            app.selection_drag_controls = controls;
                            cx.notify();
                        }
                        Err(error) => app.report(error, cx),
                    }
                }
                // Keep one render in flight and coalesce mouse events to the
                // latest requested position, rather than queuing every sample.
                app.start_selection_preview(window, cx);
            });
        })
        .detach();
    }

    fn position_text_cursor(
        &mut self,
        position: gpui::Point<Pixels>,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(fit) = self.fit else { return };
        let Some(input) = self
            .input
            .as_ref()
            .filter(|input| input.field == Field::Annotation)
        else {
            return;
        };
        let Some(document) = self.editor().and_then(|editor| editor.document.as_ref()) else {
            return;
        };
        let Some(cursor) = document.text_cursor_at(
            input.annotation_item,
            input.annotation.unwrap_or_default(),
            &input.value,
            &self.style,
            fit.unclamped_image_point(position),
        ) else {
            return;
        };
        let input = self.input.as_mut().unwrap();
        if extend {
            input.anchor.get_or_insert(input.cursor);
        } else {
            input.anchor = Some(cursor);
        }
        input.replace = false;
        input.cursor = cursor;
        self.refresh_editor_preview(window, cx);
    }

    pub fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .input
            .as_ref()
            .is_some_and(|input| input.field == Field::Annotation)
        {
            let inside_text = self
                .fit
                .zip(
                    self.input
                        .as_ref()
                        .and_then(|input| input.annotation_bounds),
                )
                .is_some_and(|(fit, bounds)| fit.rect(bounds).contains(&event.position));
            if inside_text {
                self.position_text_cursor(event.position, event.modifiers.shift, window, cx);
                self.text_selecting = true;
                window.focus(&self.focus, cx);
                return;
            }
            self.submit_input(window, cx);
            return;
        }
        if self.busy || self.dialog.is_some() || self.input.is_some() {
            return;
        }
        self.menu = None;
        window.focus(&self.focus, cx);
        let Some(fit) = self.fit else { return };
        let p = fit.image_point(event.position);
        if self.video().is_some_and(|v| !v.draw_blur) {
            return;
        }
        let controls = self
            .editor()
            .and_then(|editor| editor.document.as_ref())
            .and_then(Document::selection_controls);
        let handle = controls.and_then(|controls| {
            interaction::hit_handle(
                controls,
                fit.unclamped_image_point(event.position),
                f64::from(fit.scale),
            )
        });
        if handle.is_none()
            && self.video().is_none()
            && (self.tool == Tool::Text || (self.tool == Tool::Select && event.click_count >= 2))
        {
            let text = self
                .editor_mut()
                .and_then(|editor| editor.document.as_mut())
                .and_then(|document| {
                    document.select_at_with_tolerance(p, 6. / f64::from(fit.scale.max(0.001)));
                    document.selected_text()
                });
            if text.is_some() {
                self.begin_text(p, true, window, cx);
                return;
            }
        }
        let mut adjustment = None;
        if self.video().is_none() {
            if let Some(document) = self
                .editor_mut()
                .and_then(|editor| editor.document.as_mut())
            {
                if handle.is_none() {
                    document.select_at_with_tolerance(p, 6. / f64::from(fit.scale.max(0.001)));
                }
                if let Some(bounds) = document.selection_bounds() {
                    adjustment = Some(SelectionGesture {
                        handle,
                        start: fit.unclamped_image_point(event.position),
                        bounds,
                        rotation: document.selection_rotation(),
                        controls,
                    });
                }
            }
            self.sync_selection_style();
        }
        if adjustment.is_none() && !fit.bounds.contains(&event.position) {
            return;
        }
        let video_adjustment = self.video_mut().and_then(|active| {
            let tolerance = 7. / f64::from(fit.scale.max(0.001));
            let (index, blur) = active
                .draft
                .current()
                .redactions
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, blur)| active.position >= blur.start && active.position <= blur.end)
                .find(|(_, blur)| {
                    p[0] >= blur.x as f64
                        && p[0] <= (blur.x + blur.w) as f64 + tolerance
                        && p[1] >= blur.y as f64
                        && p[1] <= (blur.y + blur.h) as f64 + tolerance
                })?;
            let orig = [blur.x as f64, blur.y as f64, blur.w as f64, blur.h as f64];
            let resizing = (p[0] - (orig[0] + orig[2])).abs() < tolerance
                && (p[1] - (orig[1] + orig[3])).abs() < tolerance;
            active.selected_blur = Some(index);
            Some(VideoAdjustment {
                index,
                original: orig,
                resizing,
            })
        });
        self.selection_preview_epoch = self.selection_preview_epoch.wrapping_add(1);
        self.selection_preview_pending = None;
        self.selection_drag_bounds = None;
        self.selection_drag_controls = None;
        self.drag = Some(Drag {
            points: vec![p],
            adjustment,
            video_adjustment,
            selection_preview: adjustment
                .and_then(|_| {
                    self.editor()
                        .and_then(|editor| editor.document.as_ref())
                        .and_then(Document::selection_drag_preview)
                })
                .map(Arc::new),
        });
        cx.notify();
    }

    pub fn video_selection_bounds(&self) -> Option<[f64; 4]> {
        let video = self.video()?;
        if !video.draw_blur {
            return None;
        }
        let blur = video.draft.current().redactions.get(video.selected_blur?)?;
        if video.position < blur.start || video.position > blur.end {
            return None;
        }
        self.selection_drag_bounds.or(Some([
            blur.x as f64,
            blur.y as f64,
            blur.w as f64,
            blur.h as f64,
        ]))
    }

    pub fn zoom_at(&mut self, position: gpui::Point<Pixels>, ratio: f32, cx: &mut Context<Self>) {
        let (Some(fit), Some(bounds)) = (self.fit, self.canvas_bounds) else {
            return;
        };
        if self.video().is_some() {
            return;
        }
        let source = fit.unclamped_image_point(position);
        let scale = (fit.scale * ratio).clamp(0.05, 12.);
        let centered = Fit::new(bounds, fit.dims, Some(scale), point(px(0.), px(0.)));
        self.pan = position
            - point(px(source[0] as f32 * scale), px(source[1] as f32 * scale))
            - centered.bounds.origin;
        self.zoom = Some(scale);
        cx.notify();
    }

    pub fn mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_selecting {
            self.position_text_cursor(event.position, true, window, cx);
            return;
        }
        if let Some((origin, pan)) = self.panning {
            self.pan = pan + (event.position - origin);
            cx.notify();
        }
        let hover = self.fit.and_then(|fit| {
            self.editor()
                .and_then(|editor| editor.document.as_ref())
                .and_then(Document::selection_controls)
                .and_then(|controls| {
                    interaction::hit_handle(
                        controls,
                        fit.unclamped_image_point(event.position),
                        f64::from(fit.scale),
                    )
                })
        });
        let hover = hover.or_else(|| {
            let bounds = self.video_selection_bounds()?;
            let fit = self.fit?;
            let point = fit.unclamped_image_point(event.position);
            ((point[0] - bounds[0] - bounds[2]).abs() * f64::from(fit.scale) <= 8.
                && (point[1] - bounds[1] - bounds[3]).abs() * f64::from(fit.scale) <= 8.)
                .then_some(Handle::Corner(3))
        });
        if self.hover_handle != hover {
            self.hover_handle = hover;
            cx.notify();
        }
        let mut request = None;
        if let (Some(drag), Some(fit)) = (&mut self.drag, self.fit) {
            let p = fit.unclamped_image_point(event.position);
            if drag.points.last() != Some(&p) {
                drag.points.push(p);
                if let (Some(gesture), Some(snapshot)) = (drag.adjustment, &drag.selection_preview)
                {
                    request = Some(SelectionPreviewRequest {
                        source: PreviewSource::Image(
                            snapshot.clone(),
                            gesture.edit(p, event.modifiers.shift),
                        ),
                        epoch: self.selection_preview_epoch,
                    });
                }
                cx.notify();
            }
        }
        if let (Some(drag), Some(fit), Some(video)) = (&self.drag, self.fit, self.video()) {
            if let Some(adjustment) = drag.video_adjustment {
                let start = drag.points[0];
                let end = *drag.points.last().unwrap();
                let bounds = adjustment.bounds(start, end, fit.dims);
                let mut draft = video.draft.current().clone();
                if let Some(blur) = draft.redactions.get_mut(adjustment.index) {
                    (blur.x, blur.y, blur.w, blur.h) = (
                        bounds[0].round() as i64,
                        bounds[1].round() as i64,
                        bounds[2].round() as i64,
                        bounds[3].round() as i64,
                    );
                    request = Some(SelectionPreviewRequest {
                        source: PreviewSource::Video {
                            path: video.path.clone(),
                            position: video.position,
                            draft,
                            bounds,
                        },
                        epoch: self.selection_preview_epoch,
                    });
                }
            }
        }
        if let Some(request) = request {
            self.selection_preview_pending = Some(request);
            self.start_selection_preview(window, cx);
        }
    }

    pub fn mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.text_selecting) {
            return;
        }
        let (Some(mut drag), Some(fit)) = (self.drag.take(), self.fit) else {
            return;
        };
        let start = drag.points[0];
        let end = fit.image_point(event.position);
        if drag.points.last() != Some(&end) {
            drag.points.push(end);
        }
        let rect = normalized_rect(start, end);
        if let Some(gesture) = drag.adjustment {
            self.selection_preview_epoch = self.selection_preview_epoch.wrapping_add(1);
            self.selection_preview_pending = None;
            let edit = gesture.edit(
                fit.unclamped_image_point(event.position),
                event.modifiers.shift,
            );
            self.edit(window, cx, |document| {
                Ok(document.apply_selection_edit(edit))
            });
            cx.notify();
            return;
        }
        if drag.video_adjustment.is_some() {
            self.selection_preview_epoch = self.selection_preview_epoch.wrapping_add(1);
            self.selection_preview_pending = None;
            self.selection_drag_bounds = None;
        }
        if let Some(active) = self.video_mut() {
            if let Some(adjustment) = drag.video_adjustment {
                let [x, y, w, h] = adjustment.bounds(start, end, fit.dims);
                let mut draft = active.draft.current().clone();
                if let Some(blur) = draft.redactions.get_mut(adjustment.index) {
                    (blur.x, blur.y, blur.w, blur.h) = (
                        x.round() as i64,
                        y.round() as i64,
                        w.round() as i64,
                        h.round() as i64,
                    );
                }
                if let Err(error) = active.draft.replace_and_save(&active.path, draft) {
                    self.report(error, cx);
                }
            } else {
                self.add_video_blur(rect, cx);
            }
            self.refresh_video_frame(window, cx);
            cx.notify();
            return;
        }
        let tool = self.tool;
        match tool {
            Tool::Select => {
                let delta = [end[0] - start[0], end[1] - start[1]];
                if delta.iter().any(|v| v.abs() >= 1.) {
                    self.edit(window, cx, |document| {
                        Ok(document.translate_selection(delta))
                    });
                }
            }
            Tool::Crop => {
                if rect[2] >= 1. && rect[3] >= 1. {
                    self.edit(window, cx, |document| document.crop(rect).map(|()| true));
                }
            }
            Tool::CutoutVertical | Tool::CutoutHorizontal => {
                let horizontal = tool == Tool::CutoutHorizontal;
                let axis = usize::from(horizontal);
                if rect[axis + 2] >= 1. {
                    self.edit(window, cx, |document| {
                        document
                            .cutout(
                                rect[axis] as u32,
                                (rect[axis] + rect[axis + 2]) as u32,
                                horizontal,
                            )
                            .map(|()| true)
                    });
                }
            }
            Tool::Text => self.begin_text(start, false, window, cx),
            _ => self.add_annotation(tool, drag.points, self.style.clone(), window, cx),
        }
        cx.notify();
    }

    fn ai(&mut self, tool: AiTool, window: &mut Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        let Some(editor) = self.editor() else { return };
        let path = editor.path.clone();
        let settings = self.settings.clone();
        let label = match tool {
            AiTool::Redact => "Finding sensitive text…",
            AiTool::Simplify => "Simplifying…",
            AiTool::RemoveBackground => "Removing background…",
        };
        self.job(
            label,
            window,
            cx,
            move || services.edit_with_ai(tool, &path, &settings),
            |app, output, window, cx| {
                app.edit(window, cx, |document| match output {
                    AiOutput::Redactions(items) => {
                        let changed = !items.is_empty();
                        for rect in items {
                            document.add_annotation(
                                Tool::Pixelate,
                                &points_for_ai(rect),
                                &EditStyle::default(),
                            )?;
                        }
                        Ok(changed)
                    }
                    AiOutput::Simplified(items) => {
                        let changed = !items.is_empty();
                        for item in items {
                            let style = EditStyle {
                                color: item.stroke,
                                fill: Some(item.fill),
                                width: 1,
                                ..Default::default()
                            };
                            document.add_annotation(
                                Tool::Box,
                                &points_for_ai(item.rect),
                                &style,
                            )?;
                        }
                        Ok(changed)
                    }
                    AiOutput::BackgroundRemoved(image) => {
                        document.replace_base(image);
                        Ok(true)
                    }
                })
            },
        );
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let paths: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| self.selected.contains(&entry.capture.path))
            .map(|entry| entry.capture.path.clone())
            .collect();
        if paths.is_empty() {
            self.path().map(Path::to_path_buf).into_iter().collect()
        } else {
            paths
        }
    }

    fn output(&self) -> Option<Output> {
        match &self.active {
            Some(Active::Image(editor)) if !editor.save_error => {
                Some(Output::Disk(editor.path.clone()))
            }
            Some(Active::Video(video)) => Some(Output::Video(
                video.path.clone(),
                video.draft.current().clone(),
                self.settings.library_dir.clone(),
            )),
            _ => None,
        }
    }

    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected_paths();
        let output = self.output();
        if output.is_none()
            && (selected.len() <= 1
                || self
                    .path()
                    .is_some_and(|path| selected.iter().any(|p| p == path)))
        {
            self.report("Save the current edits before copying", cx);
            return;
        }
        let active_path = self.path().map(Path::to_path_buf);
        let library = self.settings.library_dir.clone();
        let sink = self.clipboard_sink.clone();
        self.job(
            "Copying…",
            window,
            cx,
            move || {
                if selected.len() > 1 {
                    let mut active = output;
                    let mut prepared = Vec::with_capacity(selected.len());
                    for path in selected {
                        let output = if active_path.as_ref() == Some(&path) {
                            active
                                .take()
                                .ok_or("Save the current edits before copying")?
                        } else {
                            Output::for_path(path, library.clone())?
                        };
                        prepared.push(output.prepare()?);
                    }
                    return sink(&prepared, false);
                }
                let path = output.expect("available output").prepare()?;
                if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(wondershot_core::library::is_image_ext)
                {
                    sink(&[path], true)
                } else {
                    sink(&[path], false)
                }
            },
            |app, clipboard, _, _| {
                app.clipboard = clipboard;
                app.status = Some(("Copied to clipboard".into(), false));
            },
        );
    }

    fn save_as(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(output) = self.output() else {
            self.report("Save the current edits before exporting", cx);
            return;
        };
        let Some(path) = self.path() else { return };
        let directory = path.parent().unwrap_or(Path::new("."));
        let name = path.file_name().and_then(|name| name.to_str());
        let picker = cx.prompt_for_new_path(directory, name);
        cx.spawn_in(window, async move |entity, cx| {
            let result = picker.await;
            let _ = entity.update_in(cx, |app, window, cx| match result {
                Ok(Ok(Some(dest))) => app.job(
                    "Saving a copy…",
                    window,
                    cx,
                    move || {
                        let source = output.prepare()?;
                        if dest == source {
                            return Ok(());
                        }
                        fs::copy(source, dest)
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    },
                    |app, _, _, _| app.status = Some(("Saved copy".into(), false)),
                ),
                Ok(Ok(None)) => {}
                Ok(Err(error)) => app.report(error.to_string(), cx),
                Err(error) => app.report(error.to_string(), cx),
            });
        })
        .detach();
    }

    fn share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(output) = self.output() else { return };
        self.share_output(output, window, cx);
    }

    fn share_output(&mut self, output: Output, window: &Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        let settings = self.settings.clone();
        let provider = services.default_provider(&settings);
        if provider.is_empty() {
            self.resume_share = Some(output);
            self.open_settings(SettingsTab::Sharing);
            cx.notify();
            return;
        }
        self.job(
            "Uploading…",
            window,
            cx,
            move || {
                let path = output.prepare()?;
                services.share_file(&settings, &path.to_string_lossy(), &provider)
            },
            |app, link, _, cx| app.copy_share_link(link, cx),
        );
    }

    fn auto_share_capture(&mut self, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        let settings = self.settings.clone();
        if !settings
            .extra
            .get("auto_share_after_capture")
            .is_some_and(|value| value == "true")
        {
            return;
        }
        let task = cx.background_executor().spawn(async move {
            let provider = services.default_provider(&settings);
            services.share_file(&settings, &path.to_string_lossy(), &provider)
        });
        cx.spawn_in(window, async move |entity, cx| {
            let result = task.await;
            let _ = entity.update_in(cx, |app, _, cx| match result {
                Ok(link) => app.copy_share_link(link, cx),
                Err(error) => app.report(format!("Automatic sharing failed: {error}"), cx),
            });
        })
        .detach();
    }

    fn copy_share_link(&mut self, link: String, cx: &mut Context<Self>) {
        if !self.integrations.copy_text(&link) {
            cx.write_to_clipboard(ClipboardItem::new_string(link));
        }
        self.status = Some(("Link copied".into(), false));
        cx.notify();
    }

    fn connect_graph(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.graph_attempt = self.graph_attempt.wrapping_add(1);
        let attempt = self.graph_attempt;
        self.graph_code = None;
        let auth = integration::begin_graph_interactive_auth(self.ui_settings());
        cx.open_url(&auth.authorize_url());
        self.graph_auth = Some(auth);
        self.settings_message = Some(("Complete Microsoft sign-in in your browser.".into(), false));
        let timer = cx.background_executor().timer(Duration::from_secs(10 * 60));
        cx.spawn_in(window, async move |entity, cx| {
            timer.await;
            let _ = entity.update_in(cx, |app, _, cx| {
                if app.graph_attempt == attempt && app.graph_auth.take().is_some() {
                    app.settings_message = Some(("Microsoft sign-in timed out.".into(), true));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn receive_graph_callback(&mut self, url: String, window: &Window, cx: &mut Context<Self>) {
        if !self
            .graph_auth
            .as_ref()
            .is_some_and(|auth| auth.accept_callback(&url).is_ok())
        {
            return;
        }
        let Some(auth) = self.graph_auth.take() else {
            return;
        };
        let attempt = self.graph_attempt;
        let services = self.integrations.clone();
        let task = cx
            .background_executor()
            .spawn(async move { services.finish_graph_auth(&auth, &url) });
        cx.spawn_in(window, async move |entity, cx| {
            let result = task.await;
            let _ = entity.update_in(cx, |app, window, cx| {
                if app.graph_attempt == attempt {
                    match result.and_then(|connection| connection.save()) {
                        Ok(account) => {
                            app.graph_account = Some(account);
                            app.settings_message =
                                Some(("Microsoft account connected.".into(), false));
                        }
                        Err(error) => app.settings_message = Some((error, true)),
                    }
                    window.activate_window();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn connect_graph_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        let requester = services.clone();
        let client = integration::graph_client_id(self.ui_settings());
        let request_client = client.clone();
        self.graph_auth = None;
        self.graph_code = None;
        self.graph_attempt = self.graph_attempt.wrapping_add(1);
        let attempt = self.graph_attempt;
        self.job(
            "Connecting to Microsoft…",
            window,
            cx,
            move || requester.graph_device_code(&request_client),
            move |app, response, window, cx| {
                let pair = response["device_code"]
                    .as_str()
                    .zip(response["user_code"].as_str());
                let Some((device_code, user_code)) = pair else {
                    app.report("Microsoft did not return a sign-in code", cx);
                    return;
                };
                if let Some(uri) = response["verification_uri"]
                    .as_str()
                    .filter(|uri| uri.starts_with("https://"))
                {
                    cx.open_url(uri);
                }
                app.graph_code = Some(user_code.to_owned());
                let device_code = device_code.to_owned();
                let interval =
                    Duration::from_secs(response["interval"].as_u64().unwrap_or(5).max(5));
                let timeout = std::time::Instant::now()
                    + Duration::from_secs(response["expires_in"].as_u64().unwrap_or(600).min(900));
                let executor = cx.background_executor().clone();
                cx.spawn_in(window, async move |entity, cx| {
                    while std::time::Instant::now() < timeout {
                        executor.timer(interval).await;
                        if !entity
                            .update_in(cx, |app, _, _| app.graph_attempt == attempt)
                            .unwrap_or(false)
                        {
                            return;
                        }
                        let auth_client = client.clone();
                        let auth_code = device_code.clone();
                        let polling = services.clone();
                        let result = executor
                            .spawn(async move { polling.graph_poll(&auth_client, &auth_code) })
                            .await;
                        match result {
                            Ok(None) => {}
                            result => {
                                let _ = entity.update_in(cx, |app, _, cx| {
                                    if app.graph_attempt != attempt {
                                        return;
                                    }
                                    app.graph_code = None;
                                    match result {
                                        Ok(Some((tokens, account))) => {
                                            match services
                                                .graph_save_tokens(&tokens, &client, &account)
                                            {
                                                Ok(()) => app.graph_account = Some(account),
                                                Err(error) => app.report(error, cx),
                                            }
                                        }
                                        Err(error) => app.report(error, cx),
                                        Ok(None) => {}
                                    }
                                    cx.notify();
                                });
                                return;
                            }
                        }
                    }
                    let _ = entity.update_in(cx, |app, _, cx| {
                        if app.graph_attempt == attempt {
                            app.graph_code = None;
                            app.report("Microsoft sign-in expired. Try connecting again.", cx);
                        }
                    });
                })
                .detach();
            },
        );
    }

    fn pin(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(path) = self.path().map(Path::to_path_buf) else {
            return;
        };
        let mut pins = self.pins.clone();
        if pins.contains(&path) {
            pins.retain(|p| *p != path);
        } else {
            pins.push(path);
        }
        if let Err(error) = media::set_pins(&self.settings_path, &pins) {
            self.report(error, cx);
        } else {
            self.pins = pins;
            self.reload(window, cx);
        }
    }

    fn trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        let paths = self.selected_paths();
        self.job(
            "Moving to Trash…",
            window,
            cx,
            move || {
                services.trash(&paths)?;
                Ok(paths)
            },
            |app, paths, window, cx| {
                if app
                    .path()
                    .is_some_and(|path| paths.iter().any(|p| p == path))
                {
                    app.close_active(window, cx);
                }
                for path in paths {
                    app.selected.remove(&path);
                }
                app.reload(window, cx);
            },
        );
    }

    fn open_video(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let default_blur = i64::from(self.settings.video_blur_strength.clamp(1, 60));
        self.job(
            "Opening video…",
            window,
            cx,
            move || {
                let session = video::VideoSession::open(path.clone())?;
                let draft = video::VideoDraftHistory::new(
                    video::VideoDraft::load(&path)?.unwrap_or_else(|| video::VideoDraft {
                        blur: default_blur,
                        ..Default::default()
                    }),
                );
                let frame = session
                    .decode_frame_at(0.0)
                    .ok()
                    .map(|frame| video_preview(frame, draft.current()));
                Ok(PlayingVideo {
                    path,
                    session,
                    frame,
                    playing: false,
                    position: 0.0,
                    seek_generation: 0,
                    range: None,
                    gif: None,
                    draw_blur: false,
                    draft,
                    selected_blur: None,
                })
            },
            |app, video, window, cx| app.install(Active::Video(Box::new(video)), window, cx),
        );
    }

    fn toggle_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(video) = self.video_mut() else {
            return;
        };
        video.seek_generation = video.seek_generation.wrapping_add(1);
        video.playing = !video.playing;
        if !video.playing {
            video.session.pause();
            return;
        }
        video.session.play();
        video.position = video.session.position_secs();
        self.play_frames(window, cx);
    }

    fn play_frames(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(video) = self.video() else {
            return;
        };
        let generation = video.seek_generation;
        let path = video.path.clone();
        let start = video
            .position
            .min((video.session.metadata().duration_secs - 0.01).max(0.0));
        let metadata = video.session.metadata().clone();
        let draft = video.draft.current().clone();
        let frame_time = Duration::from_secs_f64(1.0 / metadata.fps.clamp(1.0, 60.0));
        let duration = metadata.duration_secs;
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |entity, cx| {
            let source = path.clone();
            let result = executor
                .spawn(async move { video::VideoFrameStream::open(&source, &metadata, start) })
                .await;
            let mut stream = match result {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = entity.update_in(cx, |app, _, cx| app.report(error, cx));
                    return;
                }
            };
            loop {
                let began = std::time::Instant::now();
                let draft = draft.clone();
                let (returned, decoded) = executor
                    .spawn(async move {
                        let result = stream.next_frame();
                        (
                            stream,
                            result.map(|frame| {
                                frame.map(|frame| {
                                    (frame.position_secs, video_preview(frame, &draft))
                                })
                            }),
                        )
                    })
                    .await;
                stream = returned;
                let keep_going = entity
                    .update_in(cx, |app, window, cx| {
                        let Some(active) = app.video_mut() else {
                            return false;
                        };
                        if !active.playing
                            || active.seek_generation != generation
                            || active.path != path
                        {
                            return false;
                        }
                        match decoded {
                            Ok(Some((seconds, image))) => {
                                active.position = seconds;
                                if let Some(old) = active.frame.replace(image) {
                                    cx.drop_image(old, Some(window));
                                }
                                cx.notify();
                                true
                            }
                            end => {
                                active.playing = false;
                                active.session.pause();
                                if end.is_ok() {
                                    active.position = duration;
                                }
                                if let Err(error) = end {
                                    app.report(error, cx);
                                }
                                cx.notify();
                                false
                            }
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
                executor
                    .timer(frame_time.saturating_sub(began.elapsed()))
                    .await;
            }
        })
        .detach();
    }

    fn seek(&mut self, fraction: f64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.video_mut() else {
            return;
        };
        let duration = active.session.metadata().duration_secs;
        let position = (fraction * duration).clamp(0.0, duration);
        active.position = position;
        active.session.seek(position);
        active.seek_generation = active.seek_generation.wrapping_add(1);
        if active.playing {
            self.play_frames(window, cx);
            return;
        }
        let generation = active.seek_generation;
        let draft = active.draft.current().clone();
        let source = active.path.clone();
        let path = source.clone();
        let work = cx.background_executor().spawn(async move {
            let session = video::VideoSession::open(source)?;
            session
                .decode_frame_at(position.min((duration - 0.01).max(0.0)))
                .map(|frame| video_preview(frame, &draft))
        });
        cx.spawn_in(window, async move |entity, cx| {
            let result = work.await;
            let _ = entity.update_in(cx, |app, window, cx| {
                let Some(active) = app.video_mut() else {
                    return;
                };
                if active.seek_generation != generation || active.path != path {
                    return;
                }
                match result {
                    Ok(image) => {
                        if let Some(old) = active.frame.replace(image) {
                            cx.drop_image(old, Some(window));
                        }
                    }
                    Err(error) => app.report(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn timeline_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds) = self.timeline_bounds else {
            return;
        };
        let viewport_width = f64::from(f32::from(bounds.size.width)).max(1.);
        let fraction = (f64::from(f32::from(event.position.x - bounds.origin.x)) / viewport_width)
            .clamp(0., 1.);
        if let Some(active) = self.video()
            && let Some((start, end)) = active.range
        {
            let duration = active.session.metadata().duration_secs.max(0.001);
            let at = fraction * duration;
            let (from_start, from_end) = ((at - start).abs(), (at - end).abs());
            self.timeline_drag = Some(
                if from_start.min(from_end) / duration * viewport_width <= 12. {
                    TimelineDrag::Edge(if from_start <= from_end {
                        TimelineEdge::Start
                    } else {
                        TimelineEdge::End
                    })
                } else {
                    TimelineDrag::Selection(at)
                },
            );
            self.timeline_move(event.position.x, cx);
            return;
        }
        self.command(Command::Seek(fraction), window, cx);
    }

    pub fn timeline_move(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let (Some(bounds), Some(drag)) = (self.timeline_bounds, self.timeline_drag) else {
            return;
        };
        let Some(active) = self.video_mut() else {
            return;
        };
        let Some((start, end)) = active.range else {
            return;
        };
        let duration = active.session.metadata().duration_secs;
        let fraction = f64::from(f32::from(x - bounds.origin.x))
            / f64::from(f32::from(bounds.size.width)).max(1.);
        let position = (fraction * duration).clamp(0., duration);
        active.range = Some(match drag {
            TimelineDrag::Edge(edge) => adjust_range((start, end), edge, position, duration),
            TimelineDrag::Selection(anchor) => selection_range(anchor, position, duration),
        });
        cx.notify();
    }

    pub fn timeline_release(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        self.timeline_move(x, cx);
        if self.timeline_drag.take().is_some()
            && let Some(bounds) = self.timeline_bounds
        {
            let fraction = f64::from(f32::from(
                (x - bounds.origin.x) / bounds.size.width.max(px(1.)),
            ));
            self.seek(fraction.clamp(0., 1.), window, cx);
        }
    }

    pub fn blur_span_press(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(bounds) = self.blur_span_bounds else {
            return;
        };
        let Some(active) = self.video_mut() else {
            return;
        };
        let duration = active.session.metadata().duration_secs;
        let width = f64::from(f32::from(bounds.size.width)).max(1.);
        let at = (f64::from(f32::from(x - bounds.origin.x)) / width).clamp(0., 1.) * duration;
        let tolerance = duration * 7. / width;
        let redactions = &active.draft.current().redactions;
        let order = || {
            active
                .selected_blur
                .into_iter()
                .chain((0..redactions.len()).filter(|index| Some(*index) != active.selected_blur))
        };
        let hit = order()
            .filter_map(|index| {
                let blur = redactions.get(index)?;
                let (start, end) = ((blur.start - at).abs(), (blur.end - at).abs());
                (start.min(end) <= tolerance).then_some((
                    index,
                    BlurSpanMode::Edge(if start <= end {
                        TimelineEdge::Start
                    } else {
                        TimelineEdge::End
                    }),
                ))
            })
            .next()
            .or_else(|| {
                order().find_map(|index| {
                    let blur = redactions.get(index)?;
                    (at >= blur.start && at <= blur.end)
                        .then_some((index, BlurSpanMode::Move(at - blur.start)))
                })
            })
            .or_else(|| {
                order()
                    .next()
                    .map(|index| (index, BlurSpanMode::Define(at)))
            });
        let Some((index, mode)) = hit else {
            return;
        };
        let Some(blur) = redactions.get(index) else {
            return;
        };
        let original = (blur.start, blur.end);
        active.selected_blur = Some(index);
        active.playing = false;
        active.session.pause();
        self.blur_span_drag = Some(BlurSpanDrag {
            index,
            mode,
            original,
            range: original,
            position: at,
        });
        self.blur_span_move(x, cx);
    }

    pub fn blur_span_move(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let (Some(bounds), Some(active)) = (self.blur_span_bounds, self.video()) else {
            return;
        };
        let duration = active.session.metadata().duration_secs;
        let Some(drag) = &mut self.blur_span_drag else {
            return;
        };
        let at = (f64::from(f32::from(x - bounds.origin.x))
            / f64::from(f32::from(bounds.size.width)).max(1.))
        .clamp(0., 1.)
            * duration;
        drag.position = at;
        drag.range = match drag.mode {
            BlurSpanMode::Edge(edge) => adjust_range(drag.original, edge, at, duration),
            BlurSpanMode::Move(grab) => {
                let length = (drag.original.1 - drag.original.0).clamp(0., duration);
                let start = (at - grab).clamp(0., duration - length);
                (start, start + length)
            }
            BlurSpanMode::Define(anchor) => selection_range(anchor, at, duration),
        };
        cx.notify();
    }

    pub fn blur_span_release(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        self.blur_span_move(x, cx);
        let Some(drag) = self.blur_span_drag.take() else {
            return;
        };
        let Some(active) = self.video_mut() else {
            return;
        };
        let duration = active.session.metadata().duration_secs.max(0.001);
        let mut draft = active.draft.current().clone();
        if let Some(blur) = draft.redactions.get_mut(drag.index) {
            (blur.start, blur.end) = drag.range;
            if let Err(error) = active.draft.replace_and_save(&active.path, draft) {
                self.report(error, cx);
            }
        }
        self.seek(drag.position / duration, window, cx);
        cx.notify();
    }

    fn refresh_video_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.video() {
            let fraction = active.position / active.session.metadata().duration_secs.max(0.001);
            self.seek(fraction, window, cx);
        }
    }

    fn add_video_blur(&mut self, rect: [f64; 4], cx: &mut Context<Self>) {
        let [x, y, w, h] = rect;
        if w < 2. || h < 2. {
            cx.notify();
            return;
        }
        let Some(active) = self.video_mut() else {
            return;
        };
        let duration = active.session.metadata().duration_secs;
        let start = active.position.min((duration - 0.05).max(0.0));
        let (start, end) = active.range.unwrap_or((start, (start + 1.0).min(duration)));
        let mut draft = active.draft.current().clone();
        draft.redactions.push(video::VideoRedaction {
            x: x.round() as i64,
            y: y.round() as i64,
            w: w.round() as i64,
            h: h.round() as i64,
            start,
            end,
            blur: Some(draft.blur),
        });
        let index = draft.redactions.len() - 1;
        match active.draft.replace_and_save(&active.path, draft) {
            Ok(_) => active.selected_blur = Some(index),
            Err(error) => self.report(error, cx),
        }
        cx.notify();
    }

    fn video_operation(&mut self, operation: Command, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.video() else {
            return;
        };
        let source = active.path.clone();
        let draft = active.draft.current().clone();
        let at = active.position;
        let gif = active.gif.as_ref().map(|options| {
            (
                options.fps,
                options.width,
                options.use_range.then_some((options.start, options.end)),
            )
        });
        let range = active
            .range
            .unwrap_or((0.0, active.session.metadata().duration_secs));
        let dir = self.settings.library_dir.clone();
        self.job(
            "Rendering video…",
            window,
            cx,
            move || {
                let editor = video::VideoEditor::new(&dir);
                if matches!(operation, Command::ApplyBlur) {
                    return editor.apply_blur(&source, &draft.redactions, draft.blur);
                }
                let source = Output::Video(source, draft, dir).prepare()?;
                match operation {
                    Command::Trim => editor.trim(&source, range.0, range.1, true),
                    Command::Cut => editor.cut(&source, range.0, range.1),
                    Command::ExportGif => {
                        let (fps, width, range) =
                            gif.ok_or("Open the GIF export settings first")?;
                        editor.export_gif(
                            &source,
                            fps,
                            width,
                            range.map(|range| range.0),
                            range.map(|range| range.1),
                        )
                    }
                    Command::Frame => editor.grab_frame(&source, at),
                    _ => unreachable!(),
                }
            },
            |app, path, window, cx| {
                app.reload(window, cx);
                app.open(path, window, cx);
            },
        );
    }

    pub fn effects(&self) -> wondershot_core::editor::Effects {
        self.editor()
            .and_then(|editor| editor.document.as_ref())
            .map(|document| document.effects().clone())
            .unwrap_or_default()
    }

    pub fn value(&self, number: Number) -> i64 {
        let settings = self.ui_settings();
        match number {
            Number::Stroke => self.style.width,
            Number::TextSize => self.style.point_size,
            Number::CornerRadius => self.effects().corner_radius,
            Number::FadeHeight => self.effects().fade_height,
            Number::CaptureDelay => i64::from(settings.capture_delay),
            Number::Countdown => i64::from(settings.record_countdown),
            Number::QuickTimeout => i64::from(settings.quick_bar_timeout),
            Number::GifFps => i64::from(settings.gif_fps),
            Number::GifWidth => i64::from(settings.gif_max_width),
            Number::DefaultStroke => i64::from(settings.stroke_width),
            Number::DefaultTextSize => i64::from(settings.font_size),
            Number::DefaultCornerRadius => i64::from(settings.effect_corner_radius),
            Number::DefaultFadeHeight => i64::from(settings.effect_fade_height),
            Number::DefaultVideoBlurStrength => i64::from(settings.video_blur_strength),
            Number::ExportGifFps => self
                .video()
                .and_then(|video| video.gif.as_ref())
                .map_or(12, |gif| gif.fps),
            Number::ExportGifWidth => self
                .video()
                .and_then(|video| video.gif.as_ref())
                .map_or(720, |gif| gif.width),
            Number::VideoBlurStrength => self
                .video()
                .map_or(i64::from(self.settings.video_blur_strength), |video| {
                    video.draft.current().blur
                }),
        }
    }

    fn set_number(
        &mut self,
        number: Number,
        value: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match number {
            Number::Stroke => {
                self.style.width = value.clamp(1, 64);
                self.apply_style(window, cx);
            }
            Number::TextSize => {
                self.style.point_size = value.clamp(6, 96);
                self.apply_style(window, cx);
            }
            Number::CornerRadius | Number::FadeHeight => {
                let mut effects = self.effects();
                if number == Number::CornerRadius {
                    effects.corner_radius = value.clamp(2, 64);
                } else {
                    effects.fade_height = value.clamp(8, 512);
                }
                self.edit(window, cx, |doc| {
                    doc.set_effects(effects);
                    Ok(true)
                });
            }
            Number::CaptureDelay => {
                self.ui_settings_mut().capture_delay = value.clamp(0, 10) as u32
            }
            Number::Countdown => {
                self.ui_settings_mut().record_countdown = value.clamp(0, 10) as u32
            }
            Number::QuickTimeout => {
                self.ui_settings_mut().quick_bar_timeout = value.clamp(2, 60) as u32
            }
            Number::GifFps => self.ui_settings_mut().gif_fps = value.clamp(1, 30) as u32,
            Number::GifWidth => self.ui_settings_mut().gif_max_width = value.clamp(64, 1920) as u32,
            Number::DefaultStroke => {
                self.ui_settings_mut().stroke_width = value.clamp(1, 32) as u32
            }
            Number::DefaultTextSize => self.ui_settings_mut().font_size = value.clamp(6, 96) as u32,
            Number::DefaultCornerRadius => {
                self.ui_settings_mut().effect_corner_radius = value.clamp(2, 64) as u32
            }
            Number::DefaultFadeHeight => {
                self.ui_settings_mut().effect_fade_height = value.clamp(8, 512) as u32
            }
            Number::DefaultVideoBlurStrength => {
                self.ui_settings_mut().video_blur_strength = value.clamp(1, 60) as u32
            }
            Number::ExportGifFps | Number::ExportGifWidth => {
                if let Some(gif) = self.video_mut().and_then(|video| video.gif.as_mut()) {
                    if number == Number::ExportGifFps {
                        gif.fps = value.clamp(4, 30);
                    } else {
                        gif.width = value.clamp(160, 1920);
                    }
                }
            }
            Number::VideoBlurStrength => {
                let value = value.clamp(1, 60);
                self.settings.video_blur_strength = value as u32;
                if let Some(video) = self.video_mut() {
                    let mut draft = video.draft.current().clone();
                    draft.blur = value;
                    if let Some(index) = video.selected_blur
                        && let Some(redaction) = draft.redactions.get_mut(index)
                    {
                        redaction.blur = Some(value);
                    }
                    if let Err(error) = video.draft.replace_and_save(&video.path, draft) {
                        self.report(error, cx);
                    }
                }
            }
        }
        if matches!(
            number,
            Number::CaptureDelay
                | Number::Countdown
                | Number::QuickTimeout
                | Number::GifFps
                | Number::GifWidth
                | Number::VideoBlurStrength
        ) {
            self.persist_settings(cx);
        }
    }

    fn sync_selection_style(&mut self) {
        if let Some(document) = self.editor().and_then(|editor| editor.document.as_ref()) {
            self.style = document.selection_style(&self.style);
        }
    }

    fn apply_style(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let style = self.style.clone();
        self.edit(window, cx, |document| {
            Ok(document.set_selection_style(&style))
        });
    }

    pub fn ui_settings(&self) -> &Settings {
        self.settings_draft.as_ref().unwrap_or(&self.settings)
    }

    fn ui_settings_mut(&mut self) -> &mut Settings {
        self.settings_draft.as_mut().unwrap_or(&mut self.settings)
    }

    fn write_settings(&self, settings: &Settings) -> std::io::Result<()> {
        use std::io::Write;
        let dir = self.settings_path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(settings.to_conf_str().as_bytes())?;
        file.persist(&self.settings_path)?;
        Ok(())
    }

    fn persist_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_draft.is_none()
            && let Err(error) = self.write_settings(&self.settings)
        {
            self.report(error.to_string(), cx);
        }
    }

    fn open_settings(&mut self, tab: SettingsTab) {
        self.settings_draft
            .get_or_insert_with(|| self.settings.clone());
        self.settings_choice = None;
        self.settings_message = None;
        self.dialog = Some(Dialog::Settings(tab));
        if tab == SettingsTab::Sharing {
            self.graph_account = Some(self.integrations.graph_account());
            self.sharepoint_mode = self
                .ui_settings()
                .extra
                .get("graph_drive_id")
                .is_some_and(|id| !id.is_empty());
        }
    }

    fn load_devices(&mut self, window: &Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        let task = cx
            .background_executor()
            .spawn(async move { services.media_devices() });
        cx.spawn_in(window, async move |entity, cx| {
            let result = task.await;
            let _ = entity.update_in(cx, |app, _, cx| {
                app.devices = Some(result);
                cx.notify();
            });
        })
        .detach();
    }

    fn find_sharepoint_sites(&mut self, window: &Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        let query = self.sharepoint_query.trim().to_owned();
        if query.is_empty() {
            self.settings_message = Some(("Enter a SharePoint site name.".into(), true));
            return;
        }
        self.sharepoint_sites.clear();
        self.sharepoint_drives.clear();
        self.sharepoint_site = None;
        self.settings_message = Some(("Searching SharePoint…".into(), false));
        self.job(
            "Searching SharePoint…",
            window,
            cx,
            move || Ok(services.sharepoint_sites(&query)),
            |app, result, _, _| match result {
                Ok(sites) => {
                    app.settings_message =
                        sites.is_empty().then(|| ("No sites found.".into(), false));
                    app.sharepoint_sites = sites;
                }
                Err(error) => app.settings_message = Some((error, true)),
            },
        );
    }

    fn choose_sharepoint_site(&mut self, site: String, window: &Window, cx: &mut Context<Self>) {
        let services = self.integrations.clone();
        self.sharepoint_site = Some(site.clone());
        self.sharepoint_drives.clear();
        self.settings_message = Some(("Loading document libraries…".into(), false));
        self.job(
            "Loading document libraries…",
            window,
            cx,
            move || Ok(services.sharepoint_site_drives(&site)),
            |app, result, _, _| match result {
                Ok(drives) => {
                    app.settings_message = drives
                        .is_empty()
                        .then(|| ("No document libraries found.".into(), false));
                    app.sharepoint_drives = drives;
                }
                Err(error) => app.settings_message = Some((error, true)),
            },
        );
    }

    fn close_dialog(&mut self) {
        self.input = None;
        self.dialog = None;
        self.settings_draft = None;
        self.settings_choice = None;
        self.settings_message = None;
        self.resume_share = None;
        self.permission_retry = None;
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_message = None;
        self.submit_input(window, cx);
        let Some(draft) = self.settings_draft.as_ref() else {
            return;
        };
        if self
            .settings_message
            .as_ref()
            .is_some_and(|(_, error)| *error)
        {
            return;
        }
        if draft.library_dir.trim().is_empty() {
            self.settings_message = Some(("Choose a capture folder".into(), true));
            return;
        }
        if self.resume_share.is_some() && self.integrations.default_provider(draft).is_empty() {
            self.settings_message =
                Some(("Complete the settings for a sharing provider.".into(), true));
            return;
        }
        let draft = draft.clone();
        if draft.library_dir != self.settings.library_dir
            && let Err(error) = fs::create_dir_all(&draft.library_dir)
        {
            self.settings_message =
                Some((format!("Could not open the capture folder: {error}"), true));
            return;
        }
        let shortcut_changed = draft.hotkey_capture != self.settings.hotkey_capture;
        if shortcut_changed
            && let desktop::HotkeyStatus::Rejected(reason) =
                self.desktop.update_capture_hotkey(&draft.hotkey_capture)
        {
            self.settings_message = Some((reason, true));
            return;
        }
        if let Err(error) = self.write_settings(&draft) {
            if shortcut_changed {
                self.desktop
                    .update_capture_hotkey(&self.settings.hotkey_capture);
            }
            self.settings_message = Some((error.to_string(), true));
            return;
        }
        let previous = std::mem::replace(&mut self.settings, draft);
        let share = self.resume_share.take();
        self.close_dialog();
        self.theme = if self.setting(Setting::DarkTheme) {
            Theme::DARK
        } else {
            Theme::LIGHT
        };
        if previous.library_dirs() != self.settings.library_dirs() {
            if previous.library_dir != self.settings.library_dir {
                if self.recording.is_none() {
                    self.capture = Self::capture_service(&self.settings);
                    self.watch_capture(window, cx);
                } else {
                    self.capture_library_pending = true;
                }
            }
            self.watch_library(window, cx);
            self.reload(window, cx);
        }
        if previous.camera_device != self.settings.camera_device
            && self.recording.is_none()
            && self.camera.is_some()
        {
            self.toggle_camera(window, cx);
            self.toggle_camera(window, cx);
        }
        if previous.stroke_width != self.settings.stroke_width {
            self.style.width = i64::from(self.settings.stroke_width);
        }
        if previous.font_size != self.settings.font_size {
            self.style.point_size = i64::from(self.settings.font_size);
        }
        if previous.tool_color != self.settings.tool_color {
            self.style.color = format!("{}ff", self.settings.tool_color);
        }
        if let Some(output) = share {
            self.share_output(output, window, cx);
        }
    }

    pub fn setting(&self, setting: Setting) -> bool {
        let settings = self.ui_settings();
        match setting {
            Setting::Cursor => settings.capture_cursor,
            Setting::CopyAfterCapture => settings.copy_after_capture,
            Setting::ShowAfterCapture => settings.show_gallery_after_capture,
            Setting::QuickActions => settings.quick_bar_enabled,
            Setting::Mic => settings.mic_enabled,
            Setting::NoiseSuppression => settings.noise_suppression,
            Setting::CursorHalo => settings.record_cursor_halo,
            Setting::PinOnTop => settings.pin_on_top,
            Setting::AutoShare => settings
                .extra
                .get("auto_share_after_capture")
                .is_some_and(|value| value == "true"),
            Setting::DefaultRounded => settings.effect_rounded,
            Setting::DefaultFade => settings.effect_fade,
            Setting::DarkTheme => {
                settings.extra.get("gpui_theme").map(String::as_str) != Some("light")
            }
        }
    }

    pub fn setting_supported(setting: Setting) -> bool {
        !matches!(setting, Setting::PinOnTop)
            && !(cfg!(target_os = "macos")
                && matches!(setting, Setting::CursorHalo | Setting::NoiseSuppression))
    }

    fn toggle_setting(&mut self, setting: Setting, cx: &mut Context<Self>) {
        if !Self::setting_supported(setting) {
            self.settings_message = Some((
                "This setting is not supported on this platform".into(),
                true,
            ));
            cx.notify();
            return;
        }

        let value = !self.setting(setting);
        let settings = self.ui_settings_mut();
        match setting {
            Setting::Cursor => settings.capture_cursor = value,
            Setting::CopyAfterCapture => settings.copy_after_capture = value,
            Setting::ShowAfterCapture => settings.show_gallery_after_capture = value,
            Setting::QuickActions => settings.quick_bar_enabled = value,
            Setting::Mic => settings.mic_enabled = value,
            Setting::NoiseSuppression => settings.noise_suppression = value,
            Setting::CursorHalo => settings.record_cursor_halo = value,
            Setting::PinOnTop => settings.pin_on_top = value,
            Setting::DefaultRounded => settings.effect_rounded = value,
            Setting::DefaultFade => settings.effect_fade = value,
            Setting::AutoShare => {
                settings
                    .extra
                    .insert("auto_share_after_capture".into(), value.to_string());
            }
            Setting::DarkTheme => {
                settings.extra.insert(
                    "gpui_theme".into(),
                    if value { "dark" } else { "light" }.into(),
                );
            }
        }
        self.persist_settings(cx);
    }

    pub fn field(&self, field: Field) -> String {
        match field {
            Field::Hotkey => self.ui_settings().hotkey_capture.clone(),
            Field::Library => self.ui_settings().library_dir.clone(),
            Field::DefaultColor => self.ui_settings().tool_color.clone(),
            Field::SharePointQuery => self.sharepoint_query.clone(),
            Field::Color => self.style.color.chars().take(7).collect(),
            Field::Extra(key) => self
                .ui_settings()
                .extra
                .get(key)
                .cloned()
                .unwrap_or_default(),
            Field::EditStart => self
                .video()
                .and_then(|video| video.range.map(|range| format!("{:.2}", range.0)))
                .unwrap_or_default(),
            Field::EditEnd => self
                .video()
                .and_then(|video| video.range.map(|range| format!("{:.2}", range.1)))
                .unwrap_or_default(),
            Field::ExportGifStart | Field::ExportGifEnd => self
                .video()
                .and_then(|active| active.gif.as_ref())
                .map(|gif| {
                    format!(
                        "{:.2}",
                        if field == Field::ExportGifStart {
                            gif.start
                        } else {
                            gif.end
                        }
                    )
                })
                .unwrap_or_default(),
            Field::BlurStart
            | Field::BlurEnd
            | Field::BlurX
            | Field::BlurY
            | Field::BlurWidth
            | Field::BlurHeight => self
                .video()
                .and_then(|active| {
                    active
                        .selected_blur
                        .and_then(|i| active.draft.current().redactions.get(i))
                })
                .map(|blur| match field {
                    Field::BlurStart => format!("{:.2}", blur.start),
                    Field::BlurEnd => format!("{:.2}", blur.end),
                    Field::BlurX => blur.x.to_string(),
                    Field::BlurY => blur.y.to_string(),
                    Field::BlurWidth => blur.w.to_string(),
                    Field::BlurHeight => blur.h.to_string(),
                    _ => unreachable!(),
                })
                .unwrap_or_default(),
            _ => number_field(field)
                .map(|number| self.value(number).to_string())
                .unwrap_or_default(),
        }
    }

    fn edit_field(
        &mut self,
        field: Field,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_input(window, cx);
        let value = self.field(field);
        self.input = Some(TextInput {
            field,
            title,
            cursor: value.len(),
            anchor: None,
            value,
            replace: true,
            annotation: None,
            annotation_item: None,
            annotation_bounds: None,
        });
        self.menu = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn submit_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.take() else {
            return;
        };
        if let Some(number) = number_field(input.field) {
            if let Ok(value) = input.value.parse() {
                self.set_number(number, value, window, cx);
            } else {
                self.report("Enter a number", cx);
            }
        } else {
            match input.field {
                Field::Annotation => {
                    if let Some(index) = input.annotation_item {
                        self.edit(window, cx, |document| {
                            Ok(document.set_text(index, input.value))
                        });
                    } else if let Some(at) = input.annotation
                        && !input.value.trim().is_empty()
                    {
                        self.add_annotation(
                            Tool::Text,
                            vec![at],
                            EditStyle {
                                text: input.value,
                                ..self.style.clone()
                            },
                            window,
                            cx,
                        );
                    } else {
                        self.refresh_editor_preview(window, cx);
                    }
                }
                Field::Hotkey => self.ui_settings_mut().hotkey_capture = input.value,
                Field::Library => self.ui_settings_mut().library_dir = input.value,
                Field::SharePointQuery => self.sharepoint_query = input.value,
                Field::DefaultColor => {
                    let color = input.value.trim().trim_start_matches('#');
                    if color.len() == 6 && u32::from_str_radix(color, 16).is_ok() {
                        self.ui_settings_mut().tool_color = format!("#{color}");
                    } else {
                        self.settings_message =
                            Some(("Enter a hex color, such as #ff3b30".into(), true));
                    }
                }
                Field::Color => {
                    let color = input.value.trim().trim_start_matches('#');
                    if color.len() == 6
                        && let Ok(color) = u32::from_str_radix(color, 16)
                    {
                        self.command(Command::SetColor(color), window, cx);
                    } else {
                        self.report("Enter a hex color, such as #ff3b30", cx);
                    }
                }
                Field::Extra(key) => {
                    self.ui_settings_mut().extra.insert(key.into(), input.value);
                }
                Field::EditStart | Field::EditEnd => {
                    if let Some(active) = self.video_mut()
                        && let Ok(value) = input.value.parse::<f64>()
                        && value.is_finite()
                    {
                        let duration = active.session.metadata().duration_secs;
                        let edge = if input.field == Field::EditStart {
                            TimelineEdge::Start
                        } else {
                            TimelineEdge::End
                        };
                        active.range = Some(adjust_range(
                            active.range.unwrap_or((0., duration)),
                            edge,
                            value,
                            duration,
                        ));
                    }
                }
                Field::ExportGifStart | Field::ExportGifEnd => {
                    if let Some(active) = self.video_mut()
                        && let Some(gif) = &mut active.gif
                        && let Ok(value) = input.value.parse::<f64>()
                        && value.is_finite()
                    {
                        let duration = active.session.metadata().duration_secs;
                        let edge = if input.field == Field::ExportGifStart {
                            TimelineEdge::Start
                        } else {
                            TimelineEdge::End
                        };
                        (gif.start, gif.end) =
                            adjust_range((gif.start, gif.end), edge, value, duration);
                    }
                }
                Field::BlurStart
                | Field::BlurEnd
                | Field::BlurX
                | Field::BlurY
                | Field::BlurWidth
                | Field::BlurHeight => {
                    if let Some(active) = self.video_mut()
                        && let Some(index) = active.selected_blur
                        && let Ok(value) = input.value.parse::<f64>()
                        && value.is_finite()
                    {
                        let mut draft = active.draft.current().clone();
                        if let Some(blur) = draft.redactions.get_mut(index) {
                            let meta = active.session.metadata();
                            let width = i64::from(meta.width);
                            let height = i64::from(meta.height);
                            let pixels = value.round() as i64;
                            match input.field {
                                Field::BlurStart | Field::BlurEnd => {
                                    let edge = if input.field == Field::BlurStart {
                                        TimelineEdge::Start
                                    } else {
                                        TimelineEdge::End
                                    };
                                    (blur.start, blur.end) = adjust_range(
                                        (blur.start, blur.end),
                                        edge,
                                        value,
                                        meta.duration_secs,
                                    );
                                }
                                Field::BlurX => blur.x = pixels.clamp(0, (width - blur.w).max(0)),
                                Field::BlurY => blur.y = pixels.clamp(0, (height - blur.h).max(0)),
                                Field::BlurWidth => {
                                    blur.w = pixels.clamp(2, (width - blur.x).max(2))
                                }
                                Field::BlurHeight => {
                                    blur.h = pixels.clamp(2, (height - blur.y).max(2))
                                }
                                _ => unreachable!(),
                            }
                        }
                        if let Err(error) = active.draft.replace_and_save(&active.path, draft) {
                            self.report(error, cx);
                        }
                    }
                    self.refresh_video_frame(window, cx);
                }
                _ => {}
            }
        }
        if matches!(input.field, Field::Hotkey | Field::Extra(_)) {
            self.persist_settings(cx);
        }
        cx.notify();
    }

    fn choose_library(&mut self, append: bool, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a library folder".into()),
        });
        cx.spawn_in(window, async move |entity, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = entity.update_in(cx, |app, _, cx| {
                    if app.settings_draft.is_none() {
                        return;
                    }
                    let dir = dir.to_string_lossy().into_owned();
                    let settings = app.ui_settings_mut();
                    if append {
                        if !settings.extra_dirs.contains(&dir) {
                            settings.extra_dirs.push(dir);
                        }
                    } else {
                        settings.library_dir = dir;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn toggle_camera(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.camera.take() {
            if handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
            {
                return;
            }
        }
        let label = self.settings.camera_device.clone();
        let services = self.integrations.clone();
        let origin = window.window_bounds().get_bounds().origin + point(px(28.), px(110.));
        let options = WindowOptions {
            titlebar: None,
            kind: WindowKind::PopUp,
            window_background: WindowBackgroundAppearance::Transparent,
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: size(px(220.), px(220.)),
            })),
            is_resizable: true,
            is_minimizable: false,
            ..Default::default()
        };
        match cx.open_window(options, |window, cx| {
            cx.new(|cx| Camera::open(label, services, window, cx))
        }) {
            Ok(handle) => self.camera = Some(handle.into()),
            Err(error) => self.report(error.to_string(), cx),
        }
    }

    pub fn command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .input
            .as_ref()
            .is_some_and(|input| input.field == Field::Annotation)
        {
            self.after_text = Some(AfterText::Command(command));
            self.submit_input(window, cx);
            self.finish_text_action(window, cx);
            return;
        }
        if self.editor().is_some_and(|editor| editor.save_error)
            && matches!(
                command,
                Command::CloseWindow
                    | Command::Quit
                    | Command::Trash
                    | Command::Import
                    | Command::Capture(_)
                    | Command::Record(_)
                    | Command::RecordToggle
                    | Command::Ai(_)
            )
        {
            self.report(
                "Edits have not been saved. Retry save before continuing.",
                cx,
            );
            return;
        }
        if self.busy && !matches!(command, Command::CloseDialog | Command::More) {
            self.deferred.push_back(DeferredAction::Command(command));
            return;
        }
        if !matches!(command, Command::More | Command::ColorMenu) {
            self.menu = None;
        }
        match command {
            Command::CaptureMenu => self.dialog = Some(Dialog::Capture),
            Command::Capture(target) => self.take_capture(target, window, cx),
            Command::RequestCapturePermission | Command::RefreshCapturePermission => {
                let permission = if matches!(command, Command::RequestCapturePermission) {
                    self.capture.request_permission()
                } else {
                    self.capture.permission()
                };
                if permission.granted
                    && let Some(retry) = self.permission_retry.take()
                {
                    self.dialog = None;
                    self.command(retry, window, cx);
                } else {
                    self.report("Enable WonderShot in Screen Recording, then try again.", cx);
                }
            }
            Command::OpenCapturePermissionSettings => {
                if let Err(error) = self.capture.open_permission_settings() {
                    self.report(error.to_string(), cx);
                }
            }
            Command::Record(target) => self.record(target, window, cx),
            Command::RecordToggle => {
                if let Some(countdown) = self.countdown.take() {
                    let _ = countdown.update(cx, |_, window, _| window.remove_window());
                } else if self.recording.is_some() {
                    self.command(Command::RecordStop, window, cx);
                } else {
                    self.record(capture::RecordingTarget::Screen, window, cx);
                }
            }
            Command::RecordPause => {
                let result = if self
                    .recording
                    .as_ref()
                    .is_some_and(|recording| recording.paused)
                {
                    self.capture.resume_recording()
                } else {
                    self.capture.pause_recording()
                };
                if let Err(error) = result {
                    self.report(error.to_string(), cx);
                }
            }
            Command::RecordStop => {
                let capture = self.capture.clone();
                self.job(
                    "Finishing recording…",
                    window,
                    cx,
                    move || capture.stop_recording().map_err(|e| e.to_string()),
                    |app, _, window, cx| {
                        app.reload(window, cx);
                        if let Some(path) = app.recorded_while_busy.take() {
                            app.open(path, window, cx);
                        }
                    },
                );
            }
            Command::Import => self.choose_import(window, cx),
            Command::Settings => self.open_settings(SettingsTab::General),
            Command::SettingsTab(tab) => {
                self.submit_input(window, cx);
                self.open_settings(tab);
                if tab == SettingsTab::Recording {
                    self.load_devices(window, cx);
                }
            }
            Command::SaveSettings => self.save_settings(window, cx),
            Command::ChooseSetting(choice) => {
                self.submit_input(window, cx);
                self.settings_choice = (self.settings_choice != Some(choice)).then_some(choice);
            }
            Command::SetChoice(choice, value) => {
                let settings = self.ui_settings_mut();
                match choice {
                    SettingsChoice::Microphone => settings.mic_device = value,
                    SettingsChoice::Camera => settings.camera_device = value,
                    SettingsChoice::ShareProvider => {
                        settings.extra.insert("share_provider".into(), value);
                    }
                }
                self.settings_choice = None;
            }
            Command::CloseDialog => self.close_dialog(),
            Command::Camera => self.toggle_camera(window, cx),
            Command::Share => self.share(window, cx),
            Command::Tool(tool) => {
                self.cancel_selection_preview(window, cx);
                self.tool = tool;
                self.drag = None;
                window.focus(&self.focus, cx);
            }
            Command::Undo | Command::Redo => {
                let undo = matches!(command, Command::Undo);
                if let Some(active) = self.video_mut() {
                    let result = if undo {
                        active.draft.undo_and_save(&active.path)
                    } else {
                        active.draft.redo_and_save(&active.path)
                    };
                    active.selected_blur = None;
                    if let Err(error) = result {
                        self.report(error, cx);
                    }
                    self.refresh_video_frame(window, cx);
                } else {
                    self.edit(window, cx, |doc| {
                        Ok(if undo { doc.undo() } else { doc.redo() })
                    });
                }
            }
            Command::Ai(tool) => self.ai(tool, window, cx),
            Command::More => {
                self.menu = if matches!(self.menu, Some(Menu::Toolbar(_))) {
                    None
                } else {
                    Some(Menu::Toolbar(self.overflow_tools(window)))
                };
            }
            Command::ColorMenu => {
                self.menu = if matches!(self.menu, Some(Menu::Colors)) {
                    None
                } else {
                    Some(Menu::Colors)
                };
            }
            Command::SetColor(color) => {
                self.style.color = format!("#{color:06x}ff");
                self.apply_style(window, cx);
            }
            Command::Nudge(number, delta) => {
                self.set_number(number, self.value(number) + delta, window, cx)
            }
            Command::EditNumber(number) => {
                self.edit_field(field_for_number(number), number_title(number), window, cx)
            }
            Command::Rounded | Command::Fade => {
                let mut effects = self.effects();
                if matches!(command, Command::Rounded) {
                    effects.rounded = !effects.rounded;
                    if effects.corner_radius <= 0 {
                        effects.corner_radius = 16;
                    }
                } else {
                    effects.fade = !effects.fade;
                    if effects.fade_height <= 0 {
                        effects.fade_height = 96;
                    }
                }
                self.edit(window, cx, |doc| {
                    doc.set_effects(effects);
                    Ok(true)
                });
            }
            Command::Align(align) => {
                self.style.align = align.into();
                self.apply_style(window, cx);
            }
            Command::Fit | Command::Actual => {
                self.pan = point(px(0.), px(0.));
                self.zoom = matches!(command, Command::Actual).then_some(1.0);
            }
            Command::ZoomIn | Command::ZoomOut => {
                let base = self.fit.map_or(1.0, |fit| fit.scale);
                let ratio = if matches!(command, Command::ZoomIn) {
                    1.25
                } else {
                    0.8
                };
                self.zoom = Some((base * ratio).clamp(0.05, 12.));
            }
            Command::Copy => self.copy(window, cx),
            Command::SaveAs => self.save_as(window, cx),
            Command::RetrySave => self.edit(window, cx, |_| Ok(true)),
            Command::DismissQuick => self.quick_actions = None,
            Command::ConnectGraph => {
                self.submit_input(window, cx);
                self.connect_graph(window, cx);
            }
            Command::ConnectGraphDevice => {
                self.submit_input(window, cx);
                self.connect_graph_device(window, cx);
            }
            Command::DisconnectGraph => {
                self.graph_attempt = self.graph_attempt.wrapping_add(1);
                self.graph_auth = None;
                self.graph_code = None;
                self.integrations.graph_disconnect();
                self.graph_account = Some(String::new());
            }
            Command::CopyGraphCode => {
                if let Some(code) = &self.graph_code {
                    cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                }
            }
            Command::TestAiConnection => {
                self.submit_input(window, cx);
                let settings = self.ui_settings().clone();
                let services = self.integrations.clone();
                self.settings_message = Some(("Testing connection…".into(), false));
                self.job(
                    "Testing connection…",
                    window,
                    cx,
                    move || Ok(services.test_ai_connection(&settings)),
                    |app, result, _, _| {
                        app.settings_message = Some(match result {
                            Ok(message) => (message, false),
                            Err(error) => (error, true),
                        })
                    },
                );
            }
            Command::FindSharePointSites => {
                self.submit_input(window, cx);
                self.find_sharepoint_sites(window, cx);
            }
            Command::ChooseSharePointSite(site) => self.choose_sharepoint_site(site, window, cx),
            Command::ChooseSharePointDrive(id, label) => {
                let settings = self.ui_settings_mut();
                settings.extra.insert("graph_drive_id".into(), id);
                settings.extra.insert("graph_drive_label".into(), label);
            }
            Command::UseOneDrive => {
                self.sharepoint_mode = false;
                let settings = self.ui_settings_mut();
                settings.extra.remove("graph_drive_id");
                settings.extra.remove("graph_drive_label");
            }
            Command::UseSharePoint => self.sharepoint_mode = true,
            Command::Reveal => {
                if let Some(path) = self.path() {
                    if let Err(error) = self.integrations.reveal(path) {
                        self.report(error, cx);
                    }
                }
            }
            Command::Pin => self.pin(window, cx),
            Command::Trash => self.trash(window, cx),
            Command::ShowShortcuts => {
                #[cfg(target_os = "linux")]
                {
                    let result = std::process::Command::new("systemsettings")
                        .arg("kcm_keys")
                        .spawn()
                        .or_else(|_| {
                            std::process::Command::new("kcmshell6")
                                .arg("kcm_keys")
                                .spawn()
                        });
                    if let Err(error) = result {
                        self.report(
                            format!("Could not open desktop shortcut settings. {error}"),
                            cx,
                        );
                    }
                }
            }
            Command::EditField(field, title) => self.edit_field(field, title, window, cx),
            Command::Toggle(setting) => self.toggle_setting(setting, cx),
            Command::LibraryFolder => self.choose_library(false, window, cx),
            Command::AddLibraryFolder => self.choose_library(true, window, cx),
            Command::RemoveLibraryFolder(index) => {
                let settings = self.ui_settings_mut();
                if index < settings.extra_dirs.len() {
                    settings.extra_dirs.remove(index);
                }
            }
            Command::Play => self.toggle_playback(window, cx),
            Command::Seek(value) => self.seek(value, window, cx),
            Command::Range => {
                if let Some(video) = self.video_mut() {
                    video.range = if video.range.is_some() {
                        None
                    } else {
                        Some((
                            video
                                .position
                                .min((video.session.metadata().duration_secs - 0.05).max(0.)),
                            video.session.metadata().duration_secs,
                        ))
                    };
                }
            }
            Command::Gif => {
                let fps = i64::from(self.settings.gif_fps).clamp(4, 30);
                let width = i64::from(self.settings.gif_max_width).clamp(160, 1920);
                if let Some(video) = self.video_mut() {
                    video.gif = if video.gif.is_some() {
                        None
                    } else {
                        let duration = video.session.metadata().duration_secs;
                        let start = video.position.min((duration - 0.05).max(0.));
                        Some(GifOptions {
                            fps,
                            width,
                            use_range: false,
                            start,
                            end: duration,
                        })
                    };
                }
            }
            Command::GifRange => {
                if let Some(gif) = self.video_mut().and_then(|video| video.gif.as_mut()) {
                    gif.use_range = !gif.use_range;
                }
            }
            Command::AdjustTrim(edge, value) => {
                if let Some(video) = self.video_mut()
                    && let Some(range) = video.range
                {
                    let duration = video.session.metadata().duration_secs.max(0.001);
                    let range = adjust_range(range, edge, value, duration);
                    video.range = Some(range);
                    let position = match edge {
                        TimelineEdge::Start => range.0,
                        TimelineEdge::End => range.1,
                    };
                    self.seek(position / duration, window, cx);
                }
            }
            Command::Trim
            | Command::Cut
            | Command::Frame
            | Command::ExportGif
            | Command::ApplyBlur => self.video_operation(command, window, cx),
            Command::VideoBlur => {
                if let Some(video) = self.video_mut() {
                    video.draw_blur = !video.draw_blur;
                    if video.playing {
                        self.toggle_playback(window, cx);
                    }
                }
            }
            Command::ClearBlur | Command::DeleteBlur => {
                if let Some(active) = self.video_mut() {
                    let mut draft = active.draft.current().clone();
                    if matches!(command, Command::ClearBlur) {
                        draft.redactions.clear();
                    } else if let Some(index) = active.selected_blur
                        && index < draft.redactions.len()
                    {
                        draft.redactions.remove(index);
                    }
                    active.selected_blur = None;
                    if let Err(error) = active.draft.replace_and_save(&active.path, draft) {
                        self.report(error, cx);
                    }
                }
                self.refresh_video_frame(window, cx);
            }
            Command::SelectBlur(index) => {
                if let Some(active) = self.video_mut()
                    && let Some(blur) = active.draft.current().redactions.get(index).copied()
                {
                    active.selected_blur = Some(index);
                    active.playing = false;
                    active.session.pause();
                    let duration = active.session.metadata().duration_secs.max(0.001);
                    self.seek(blur.start / duration, window, cx);
                }
            }
            Command::CloseWindow | Command::Quit => {
                if matches!(command, Command::CloseWindow) && self.tray_is_usable() {
                    if cfg!(target_os = "macos") {
                        cx.hide();
                    } else {
                        Self::minimize_window(window);
                    }
                } else if self.recording.is_none() {
                    if let Some(countdown) = self.countdown.take() {
                        let _ = countdown.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some(camera) = self.camera.take() {
                        let _ = camera.update(cx, |_, window, _| window.remove_window());
                    }
                    self.integrations.quit(cx);
                } else {
                    self.report("Stop the recording before closing WonderShot", cx);
                }
            }
        }
        cx.notify();
    }

    fn tray_is_usable(&self) -> bool {
        self.tray
            .as_ref()
            .is_some_and(crate::tray::TrayMount::is_available)
    }

    pub fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let command = if cfg!(target_os = "macos") {
            stroke.modifiers.platform
        } else {
            stroke.modifiers.control
        };
        if self.input.is_some() {
            let annotation_editing = self
                .input
                .as_ref()
                .is_some_and(|input| input.field == Field::Annotation);
            match key {
                "escape" => {
                    self.input = None;
                    self.text_selecting = false;
                }
                "enter"
                    if self
                        .input
                        .as_ref()
                        .is_some_and(|input| input.field == Field::Annotation)
                        && !command =>
                {
                    self.input.as_mut().unwrap().insert("\n")
                }
                "enter" if !stroke.modifiers.shift => self.submit_input(window, cx),
                "tab" if matches!(self.dialog, Some(Dialog::Settings(_))) => {
                    self.submit_input(window, cx);
                    if stroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
                _ => {
                    let input = self.input.as_mut().expect("input dialog");
                    match (command, key) {
                        (true, "a") => {
                            input.replace = true;
                            input.anchor = Some(0);
                            input.cursor = input.value.len();
                        }
                        (true, "c" | "x")
                            if input.selection_range().is_some() && !input.field.secret() =>
                        {
                            let range = input.selection_range().unwrap();
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                input.value[range].to_string(),
                            ));
                            if key == "x" {
                                input.delete(true);
                            }
                        }
                        (true, "v") => {
                            if let Some(paste) =
                                cx.read_from_clipboard().and_then(|item| item.text())
                            {
                                if input.field == Field::Annotation {
                                    input.insert(paste.trim_end_matches(['\n', '\r']));
                                } else {
                                    input.insert(&paste.replace(['\n', '\r'], ""));
                                }
                            }
                        }
                        (_, "left" | "right" | "home" | "end" | "up" | "down") => {
                            input.navigate(
                                key,
                                stroke.modifiers.alt
                                    || (!cfg!(target_os = "macos") && stroke.modifiers.control),
                                command,
                                stroke.modifiers.shift,
                            );
                        }
                        (_, "backspace" | "delete") => input.delete(key == "backspace"),
                        (false, "enter") if input.field == Field::Annotation => input.insert("\n"),
                        (false, _) if !stroke.modifiers.alt => {
                            if let Some(text) = &stroke.key_char
                                && !text.chars().any(char::is_control)
                            {
                                input.insert(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if annotation_editing && !self.busy {
                self.refresh_editor_preview(window, cx);
            }
            self.finish_text_action(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key == "escape" {
            self.menu = None;
            self.close_dialog();
            self.cancel_selection_preview(window, cx);
            self.drag = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        if key == "tab" {
            if stroke.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        let action = if command {
            match key {
                "o" => Some(Command::Import),
                "c" => Some(Command::Copy),
                "s" if stroke.modifiers.shift => {
                    Some(Command::Capture(capture::CaptureTarget::Region))
                }
                "s" => Some(Command::SaveAs),
                "z" if stroke.modifiers.shift => Some(Command::Redo),
                "z" => Some(Command::Undo),
                "y" => Some(Command::Redo),
                "," => Some(Command::Settings),
                "=" | "+" => Some(Command::ZoomIn),
                "-" => Some(Command::ZoomOut),
                "0" => Some(Command::Actual),
                "9" => Some(Command::Fit),
                _ => None,
            }
        } else {
            match key {
                "left" | "right" if !stroke.modifiers.alt => {
                    self.step_filmstrip(if key == "left" { -1 } else { 1 }, window, cx);
                    cx.stop_propagation();
                    None
                }
                "delete" | "backspace" if self.gallery_focus.contains_focused(window, cx) => {
                    Some(Command::Trash)
                }
                "delete" | "backspace" => {
                    if self.video().is_some() {
                        self.command(Command::DeleteBlur, window, cx);
                    } else {
                        self.edit(window, cx, |doc| Ok(doc.delete_selection()));
                    }
                    cx.stop_propagation();
                    None
                }
                "space" if self.video().is_some() && self.focus.is_focused(window) => {
                    Some(Command::Play)
                }
                _ if self.editor().is_some() && !stroke.modifiers.alt => {
                    tool_key(key, stroke.modifiers.shift).map(Command::Tool)
                }
                _ => None,
            }
        };
        if let Some(action) = action {
            self.command(action, window, cx);
            cx.stop_propagation();
        }
    }
}

fn source_revision(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

enum Output {
    Disk(PathBuf),
    Video(PathBuf, video::VideoDraft, String),
}

impl Output {
    fn for_path(path: PathBuf, library: String) -> Result<Self, String> {
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(wondershot_core::library::is_video_ext)
        {
            let draft = video::VideoDraft::load(&path)?.unwrap_or_default();
            Ok(Self::Video(path, draft, library))
        } else {
            Ok(Self::Disk(path))
        }
    }
    fn prepare(self) -> Result<PathBuf, String> {
        match self {
            Output::Video(path, draft, library) if !draft.redactions.is_empty() => {
                video::VideoEditor::new(library).apply_blur(&path, &draft.redactions, draft.blur)
            }
            Output::Disk(path) | Output::Video(path, _, _) => Ok(path),
        }
    }
}

fn tool_key(key: &str, shift: bool) -> Option<Tool> {
    Some(match key {
        "v" => Tool::Select,
        "a" => Tool::Arrow,
        "l" => Tool::Line,
        "r" => Tool::Box,
        "e" => Tool::Ellipse,
        "p" => Tool::Pen,
        "h" => Tool::Highlight,
        "t" => Tool::Text,
        "n" => Tool::Step,
        "x" => Tool::Pixelate,
        "b" => Tool::Blur,
        "c" => Tool::Crop,
        "u" if shift => Tool::CutoutHorizontal,
        "u" => Tool::CutoutVertical,
        _ => return None,
    })
}

pub fn tool_shortcut(tool: Tool) -> &'static str {
    match tool {
        Tool::Select => "V",
        Tool::Arrow => "A",
        Tool::Line => "L",
        Tool::Box => "R",
        Tool::Ellipse => "E",
        Tool::Pen => "P",
        Tool::Highlight => "H",
        Tool::Text => "T",
        Tool::Step => "N",
        Tool::Pixelate => "X",
        Tool::Blur => "B",
        Tool::Crop => "C",
        Tool::CutoutHorizontal => "Shift+U",
        Tool::CutoutVertical => "U",
    }
}

fn selection_range(anchor: f64, at: f64, duration: f64) -> (f64, f64) {
    let minimum = duration.min(0.05);
    let start = anchor.min(at).clamp(0., duration - minimum);
    (start, anchor.max(at).clamp(start + minimum, duration))
}

fn adjust_range(
    (start, end): (f64, f64),
    edge: TimelineEdge,
    at: f64,
    duration: f64,
) -> (f64, f64) {
    let minimum = duration.min(0.05);
    match edge {
        TimelineEdge::Start => {
            let end = end.clamp(minimum, duration);
            (at.clamp(0., end - minimum), end)
        }
        TimelineEdge::End => {
            let start = start.clamp(0., duration - minimum);
            (start, at.clamp((start + minimum).min(duration), duration))
        }
    }
}

pub fn number_title(number: Number) -> &'static str {
    match number {
        Number::Stroke => "Stroke",
        Number::TextSize => "Text size",
        Number::CornerRadius => "Radius",
        Number::FadeHeight => "Fade height",
        Number::CaptureDelay => "Capture delay (s)",
        Number::Countdown => "Countdown (s)",
        Number::QuickTimeout => "Quick bar timeout (s)",
        Number::GifFps => "GIF frame rate",
        Number::GifWidth => "GIF width",
        Number::ExportGifFps => "Frame rate",
        Number::ExportGifWidth => "Width (px)",
        Number::DefaultStroke => "Editor stroke width",
        Number::DefaultTextSize => "Editor font size",
        Number::DefaultCornerRadius => "Corner radius",
        Number::DefaultFadeHeight => "Fade height",
        Number::DefaultVideoBlurStrength => "Video blur strength",
        Number::VideoBlurStrength => "Blur strength",
    }
}

fn field_for_number(number: Number) -> Field {
    match number {
        Number::Stroke => Field::Stroke,
        Number::TextSize => Field::TextSize,
        Number::CornerRadius => Field::CornerRadius,
        Number::FadeHeight => Field::FadeHeight,
        Number::CaptureDelay => Field::CaptureDelay,
        Number::Countdown => Field::Countdown,
        Number::QuickTimeout => Field::QuickTimeout,
        Number::GifFps => Field::GifFps,
        Number::GifWidth => Field::GifWidth,
        Number::ExportGifFps => Field::ExportGifFps,
        Number::ExportGifWidth => Field::ExportGifWidth,
        Number::DefaultStroke => Field::DefaultStroke,
        Number::DefaultTextSize => Field::DefaultTextSize,
        Number::DefaultCornerRadius => Field::DefaultCornerRadius,
        Number::DefaultFadeHeight => Field::DefaultFadeHeight,
        Number::DefaultVideoBlurStrength => Field::DefaultVideoBlurStrength,
        Number::VideoBlurStrength => Field::VideoBlurStrength,
    }
}

fn number_field(field: Field) -> Option<Number> {
    Some(match field {
        Field::Stroke => Number::Stroke,
        Field::TextSize => Number::TextSize,
        Field::CornerRadius => Number::CornerRadius,
        Field::FadeHeight => Number::FadeHeight,
        Field::CaptureDelay => Number::CaptureDelay,
        Field::Countdown => Number::Countdown,
        Field::QuickTimeout => Number::QuickTimeout,
        Field::GifFps => Number::GifFps,
        Field::GifWidth => Number::GifWidth,
        Field::ExportGifFps => Number::ExportGifFps,
        Field::ExportGifWidth => Number::ExportGifWidth,
        Field::DefaultStroke => Number::DefaultStroke,
        Field::DefaultTextSize => Number::DefaultTextSize,
        Field::DefaultCornerRadius => Number::DefaultCornerRadius,
        Field::DefaultFadeHeight => Number::DefaultFadeHeight,
        Field::DefaultVideoBlurStrength => Number::DefaultVideoBlurStrength,
        Field::VideoBlurStrength => Number::VideoBlurStrength,
        _ => return None,
    })
}

pub fn is_number_field(field: Field) -> bool {
    number_field(field).is_some()
}

pub fn normalized_rect(start: ImagePoint, end: ImagePoint) -> [f64; 4] {
    [
        start[0].min(end[0]),
        start[1].min(end[1]),
        (start[0] - end[0]).abs(),
        (start[1] - end[1]).abs(),
    ]
}

fn points_for_ai(rect: wondershot_core::ai::RectPx) -> [ImagePoint; 2] {
    [
        [f64::from(rect.x), f64::from(rect.y)],
        [f64::from(rect.x + rect.w), f64::from(rect.y + rect.h)],
    ]
}

fn video_preview(mut frame: video::DecodedFrame, draft: &video::VideoDraft) -> Arc<RenderImage> {
    for blur in draft
        .redactions
        .iter()
        .filter(|blur| frame.position_secs >= blur.start && frame.position_secs < blur.end)
    {
        let (width, height) = frame.image.dimensions();
        let x = blur.x.clamp(0, i64::from(width)) as u32;
        let y = blur.y.clamp(0, i64::from(height)) as u32;
        let w = blur.w.clamp(0, i64::from(width - x)) as u32;
        let h = blur.h.clamp(0, i64::from(height - y)) as u32;
        if w == 0 || h == 0 {
            continue;
        }
        let radius = blur.blur.unwrap_or(draft.blur).clamp(1, 60) as u32;
        let patch = wondershot_core::imageops::blurred_patch(&frame.image, (x, y, w, h), radius);
        image::imageops::replace(&mut frame.image, &patch, i64::from(x), i64::from(y));
    }
    media::preview(frame.image)
}

struct Camera {
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
}

impl Camera {
    fn open(
        label: String,
        services: Arc<dyn integration::IntegrationBackend>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |entity, cx| {
            let open = executor
                .spawn(async move { services.open_camera(&label) })
                .await;
            let mut stream = match open {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = entity.update_in(cx, |view, _, cx| {
                        view.error = Some(error);
                        cx.notify();
                    });
                    return;
                }
            };
            loop {
                let (returned, frame) = executor
                    .spawn(async move {
                        let frame = stream
                            .next_frame(300)
                            .and_then(|jpeg| image::load_from_memory(&jpeg).ok())
                            .map(|image| {
                                media::render_image(image.thumbnail(440, 440).into_rgba8())
                            });
                        (stream, frame)
                    })
                    .await;
                stream = returned;
                if entity
                    .update_in(cx, |view, window, cx| {
                        if let Some(frame) = frame {
                            if let Some(old) = view.frame.replace(frame) {
                                cx.drop_image(old, Some(window));
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                executor.timer(Duration::from_millis(25)).await;
            }
        })
        .detach();
        Self {
            frame: None,
            error: None,
        }
    }
}

impl Render for Camera {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .rounded_full()
            .bg(rgb(0x08090b))
            .text_color(rgb(0xf7f9fb))
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .on_mouse_down(MouseButton::Right, |_, window, _| window.remove_window())
            .when_some(self.frame.clone(), |bubble, frame| {
                bubble.child(
                    img(frame)
                        .absolute()
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
            })
            .when(self.frame.is_none(), |bubble| {
                bubble.child(
                    self.error
                        .as_deref()
                        .unwrap_or("Opening camera…")
                        .to_string(),
                )
            })
    }
}

#[cfg(test)]
#[path = "acceptance_tests.rs"]
mod acceptance_tests;
