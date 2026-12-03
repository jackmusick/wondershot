use std::path::PathBuf;

use chrono::{DateTime, Local, Utc};
use gpui::{prelude::*, *};
use wondershot_core::library::CaptureKind;

use crate::{
    app::{
        Active, Command, Dialog, Field, Fit, Gallery, Menu, Number, Setting, SettingsChoice,
        SettingsTab, TimelineEdge, normalized_rect, number_title,
    },
    capture::{CaptureTarget, RecordingTarget},
    document::{SelectionControls, Tool},
    integration::{self, AiTool},
    interaction::{self, Handle},
    theme::{self, Theme},
};

#[derive(Clone, Debug)]
pub struct ToolButton {
    command: Command,
    glyph: &'static str,
    pub(crate) label: &'static str,
    width: f32,
    active: bool,
    enabled: bool,
    separated: bool,
}

impl ToolButton {
    fn new(command: Command, glyph: &'static str, label: &'static str, width: f32) -> Self {
        Self {
            command,
            glyph,
            label,
            width,
            active: false,
            enabled: true,
            separated: false,
        }
    }

    fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    fn separated(mut self) -> Self {
        self.separated = true;
        self
    }

    fn extent(&self) -> f32 {
        self.width + if self.separated { 13. } else { 2. }
    }
}

impl Gallery {
    fn editor_tools(&self) -> Vec<ToolButton> {
        let editing = !self.busy;
        if let Some(video) = self.video() {
            let range = video.range.is_some();
            let mut tools = vec![
                ToolButton::new(Command::Range, "trim", "Trim", 52.).active(range),
                ToolButton::new(Command::Frame, "screenshot", "Screenshot", 78.),
                ToolButton::new(Command::VideoBlur, "blur", "Blur", 52.).active(video.draw_blur),
                ToolButton::new(Command::Gif, "gif", "Export GIF…", 77.)
                    .active(video.gif.is_some()),
            ];
            if range {
                tools.push(ToolButton::new(Command::Trim, "save", "Save trim", 72.).separated());
                tools.push(ToolButton::new(
                    Command::Cut,
                    "cut",
                    "Remove selection",
                    112.,
                ));
            }
            if video.draw_blur || !video.draft.current().redactions.is_empty() {
                tools.push(
                    ToolButton::new(Command::ApplyBlur, "apply", "Apply blur", 70.)
                        .separated()
                        .enabled(!video.draft.current().redactions.is_empty()),
                );
                tools.push(
                    ToolButton::new(Command::ClearBlur, "delete", "Clear blur", 70.)
                        .enabled(!video.draft.current().redactions.is_empty()),
                );
            }
            tools.push(
                ToolButton::new(Command::Undo, "undo", "Undo", 52.)
                    .separated()
                    .enabled(video.draft.can_undo()),
            );
            tools.push(
                ToolButton::new(Command::Redo, "redo", "Redo", 52.).enabled(video.draft.can_redo()),
            );
            return tools
                .into_iter()
                .map(|tool| {
                    let enabled = tool.enabled;
                    tool.enabled(editing && enabled)
                })
                .collect();
        }
        let Some(editor) = self.editor() else {
            return Vec::new();
        };
        let document_editable = editor
            .document
            .as_ref()
            .is_none_or(|document| document.write_block_reason().is_none());
        let editing = editing && document_editable;
        let mut buttons: Vec<_> = [
            (Tool::Select, "select", "Select", 52., false),
            (Tool::Arrow, "arrow", "Arrow", 52., true),
            (Tool::Line, "line", "Line", 52., false),
            (Tool::Box, "rect", "Box", 52., false),
            (Tool::Ellipse, "ellipse", "Ellipse", 52., false),
            (Tool::Pen, "freehand", "Pen", 52., false),
            (Tool::Highlight, "highlight", "Highlight", 64., false),
            (Tool::Text, "text", "Text", 52., true),
            (Tool::Step, "step", "Step", 52., false),
            (Tool::Pixelate, "pixelate", "Pixelate", 58., true),
            (Tool::Blur, "blur", "Blur", 52., false),
            (Tool::Crop, "crop", "Crop", 52., true),
            (Tool::CutoutVertical, "cutout-v", "Cut |", 52., false),
            (Tool::CutoutHorizontal, "cutout-h", "Cut —", 52., false),
        ]
        .into_iter()
        .map(|(tool, glyph, label, width, separated)| {
            let button = ToolButton::new(Command::Tool(tool), glyph, label, width)
                .active(self.tool == tool)
                .enabled(editing);
            if separated {
                button.separated()
            } else {
                button
            }
        })
        .collect();
        buttons.extend([
            ToolButton::new(Command::Undo, "undo", "Undo", 52.)
                .enabled(editing && editor.can_undo)
                .separated(),
            ToolButton::new(Command::Redo, "redo", "Redo", 52.).enabled(editing && editor.can_redo),
        ]);
        let ai = editing && integration::ai_configured(&self.settings);
        buttons.extend([
            ToolButton::new(Command::Ai(AiTool::Redact), "sparkle", "Redact", 58.)
                .enabled(ai)
                .separated(),
            ToolButton::new(Command::Ai(AiTool::Simplify), "sparkle", "Simplify", 64.).enabled(ai),
            ToolButton::new(
                Command::Ai(AiTool::RemoveBackground),
                "sparkle",
                "Remove BG",
                82.,
            )
            .enabled(editing && cfg!(feature = "bgremove")),
        ]);
        buttons
    }

    fn toolbar_split(&self, window: &Window) -> (Vec<ToolButton>, Vec<ToolButton>) {
        let mut tools = self.editor_tools();
        let mut width = f32::from(window.viewport_size().width)
            - if cfg!(target_os = "macos") {
                326.
            } else {
                390.
            }
            - if self.recording.is_some() { 145. } else { 0. };
        let count = tools
            .iter()
            .take_while(|tool| {
                width -= tool.extent();
                width >= 0.
            })
            .count();
        let rest = tools.split_off(count);
        (tools, rest)
    }

    pub fn overflow_tools(&self, window: &Window) -> Vec<ToolButton> {
        self.toolbar_split(window).1
    }

    fn tool_control(&self, button: ToolButton, cx: &Context<Self>) -> Stateful<Div> {
        let command = button.command;
        let tip = tool_tip(button.label, &command);
        let theme = self.theme;
        theme::toolbar_button(
            theme,
            button.label,
            button.glyph,
            button.label,
            button.width,
            button.active,
            button.glyph == "capture",
            button.enabled,
            cx.listener(move |app, _, window, cx| app.command(command.clone(), window, cx)),
        )
        .tooltip(move |_, cx| cx.new(|_| ToolTip(tip.clone(), theme)).into())
    }

    fn toolbar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let theme = self.theme;
        let (visible, hidden) = self.toolbar_split(window);
        let capture = self
            .tool_control(
                ToolButton::new(
                    Command::Capture(CaptureTarget::Region),
                    "capture",
                    "Capture",
                    58.,
                )
                .enabled(!self.busy),
                cx,
            )
            .h_full()
            .rounded(px(0.))
            .border_color(transparent_black());
        let modes = self
            .action_control(
                "capture-modes",
                theme::icon("chevron-down", 13., theme.accent),
                Command::CaptureMenu,
                false,
                !self.busy,
                cx,
            )
            .w(px(20.))
            .min_w(px(20.))
            .h_full()
            .px_0()
            .border_color(transparent_black())
            .rounded(px(0.))
            .bg(rgb(theme.selection))
            .aria_label("Capture and recording modes")
            .tooltip(move |_, cx| {
                cx.new(|_| ToolTip("Capture and recording modes".into(), theme))
                    .into()
            });
        let mut globals = vec![ToolButton::new(Command::Import, "import", "Import", 51.)];
        if let Some(recording) = &self.recording {
            globals.push(ToolButton::new(Command::RecordStop, "record", "Stop", 46.).active(true));
            globals.push(if recording.paused {
                ToolButton::new(Command::RecordPause, "play", "Resume", 56.)
            } else {
                ToolButton::new(Command::RecordPause, "pause", "Pause", 52.)
            });
        }
        globals.push(
            ToolButton::new(Command::Camera, "camera", "Camera", 57.).active(self.camera.is_some()),
        );
        if !cfg!(target_os = "macos") {
            globals.push(ToolButton::new(
                Command::Settings,
                "settings",
                "Settings",
                62.,
            ));
        }
        let elapsed = self
            .recording
            .as_ref()
            .map(|recording| format_time(recording.elapsed.as_secs_f64()));
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(px(theme::TOOLBAR_HEIGHT))
            .px(px(12.))
            .gap(px(4.))
            .bg(rgb(theme.toolbar))
            .border_b_1()
            .border_color(rgb(theme.line))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(50.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(theme.line_strong))
                    .bg(rgb(theme.selection))
                    .overflow_hidden()
                    .child(capture)
                    .child(
                        div()
                            .flex_none()
                            .w(px(1.))
                            .h(px(24.))
                            .bg(rgb(theme.line_strong)),
                    )
                    .child(modes),
            )
            .children(
                globals
                    .into_iter()
                    .map(|item| self.tool_control(item.enabled(!self.busy), cx)),
            )
            .when_some(elapsed, |bar, elapsed| {
                bar.child(
                    div()
                        .text_size(px(12.))
                        .font_family("JetBrains Mono")
                        .text_color(rgb(theme.danger))
                        .child(elapsed),
                )
            })
            .child(theme::separator(theme))
            .child(
                div()
                    .flex()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .items_center()
                    .gap(px(2.))
                    .children(visible.into_iter().map(|button| {
                        let separator = button.separated;
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(separator, |row| row.child(theme::separator(theme)))
                            .child(self.tool_control(button, cx))
                    })),
            )
            .when(!hidden.is_empty(), |row| {
                row.child(
                    div()
                        .id("toolbar-overflow")
                        .w(px(36.))
                        .h(px(44.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(theme.muted))
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(rgb(theme.ink)))
                        .focus(move |s| s.text_color(rgb(theme.accent)))
                        .on_click(
                            cx.listener(|app, _, window, cx| {
                                app.command(Command::More, window, cx)
                            }),
                        )
                        .child(theme::icon("more", 18., theme.muted)),
                )
            })
            .child(div().flex_1())
            .child(
                self.tool_control(
                    ToolButton::new(Command::Share, "share", "Share", 48.)
                        .enabled(self.active.is_some() && !self.busy),
                    cx,
                ),
            )
    }

    fn canvas(&self, cx: &Context<Self>) -> Div {
        let canvas_shadow = rgba(self.theme.canvas_shadow);
        let surface = div()
            .debug_selector(|| "editor-canvas".to_string())
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .relative()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .p(px(10.))
            .bg(rgb(self.theme.canvas));
        let Some(active) = &self.active else {
            return surface.child(div().text_color(rgb(self.theme.muted)).child(
                if self.refreshing {
                    "Loading captures…"
                } else {
                    "Select a capture or take a screenshot"
                },
            ));
        };
        let (image, dims, selection, redactions) = match active {
            Active::Image(editor) => (
                Some(editor.preview.clone()),
                editor.dims,
                editor
                    .document
                    .as_ref()
                    .and_then(|document| document.selection_bounds()),
                Vec::new(),
            ),
            Active::Video(video) => (
                video.frame.clone(),
                (
                    video.session.metadata().width,
                    video.session.metadata().height,
                ),
                None,
                video
                    .draft
                    .current()
                    .redactions
                    .iter()
                    .filter(|blur| video.position >= blur.start && video.position <= blur.end)
                    .map(|blur| [blur.x as f64, blur.y as f64, blur.w as f64, blur.h as f64])
                    .collect(),
            ),
        };
        let inline = self
            .input
            .as_ref()
            .filter(|input| input.field == Field::Annotation);
        let inline_paint = inline.and_then(|input| {
            self.editor()?
                .document
                .as_ref()?
                .text_draft_geometry(
                    input.annotation_item,
                    input.annotation?,
                    &input.value,
                    input.cursor,
                    &self.style,
                )
                .ok()
                .map(|(bounds, caret, height)| {
                    (
                        bounds,
                        caret,
                        height,
                        self.editor()
                            .and_then(|editor| editor.document.as_ref())
                            .map_or(0., |doc| doc.selection_rotation()),
                    )
                })
        });
        let selection_paint = inline
            .and_then(|input| {
                self.editor()?
                    .document
                    .as_ref()?
                    .text_selection_quads(
                        input.annotation_item,
                        input.annotation.unwrap_or_default(),
                        &input.value,
                        input.selection_range()?,
                        &self.style,
                    )
                    .ok()
            })
            .unwrap_or_default();
        let selection = if inline.is_some() {
            None
        } else {
            self.selection_drag_bounds.or(selection)
        };
        let controls = if inline.is_some() {
            None
        } else {
            self.selection_drag_controls.or_else(|| {
                self.editor()
                    .and_then(|editor| editor.document.as_ref())
                    .and_then(|document| document.selection_controls())
            })
        };
        let video_selection = self.video_selection_bounds();
        let hover_handle = self.hover_handle;
        let dragging = self.drag.as_ref().and_then(|drag| drag.adjustment);
        let zoom = if self.video().is_some() {
            None
        } else {
            self.zoom
        };
        let pan = self.pan;
        let drag = self
            .drag
            .as_ref()
            .filter(|drag| drag.adjustment.is_none())
            .map(|drag| (drag.points.clone(), drag.video_adjustment));
        let accent = self.theme.accent;
        let tool = self.tool;
        let color = u32::from_str_radix(self.style.color.get(1..7).unwrap_or("ff3b30"), 16)
            .unwrap_or(0xff3b30);
        let width = self.style.width;
        let view = cx.weak_entity();
        let is_blur = self.video().is_some_and(|video| video.draw_blur);
        let surface = surface
            .cursor(
                match dragging.and_then(|gesture| gesture.handle).or(hover_handle) {
                    Some(Handle::Corner(0 | 3)) => CursorStyle::ResizeUpLeftDownRight,
                    Some(Handle::Corner(_)) => CursorStyle::ResizeUpRightDownLeft,
                    Some(Handle::Rotation) => CursorStyle::ClosedHand,
                    Some(Handle::Endpoint(_)) => CursorStyle::Crosshair,
                    None if inline.is_some() => CursorStyle::IBeam,
                    None if dragging.is_some() => CursorStyle::ClosedHand,
                    None if self.video().is_some() && !is_blur || tool == Tool::Select => {
                        CursorStyle::Arrow
                    }
                    None => CursorStyle::Crosshair,
                },
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|app, event: &MouseDownEvent, _, cx| {
                    app.panning = Some((event.position, app.pan));
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|app, _, _, cx| {
                    app.panning = None;
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Middle,
                cx.listener(|app, _, _, cx| {
                    app.panning = None;
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|app, event: &ScrollWheelEvent, _, cx| {
                if event.modifiers.control || event.modifiers.platform {
                    let delta = event.delta.pixel_delta(px(16.)).y;
                    app.zoom_at(event.position, if delta >= px(0.) { 1.25 } else { 0.8 }, cx);
                }
            }));
        surface
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let fit = Fit::new(bounds, dims, zoom, pan);
                        let _ = view.update(cx, |app, _| {
                            app.fit = Some(fit);
                            app.canvas_bounds = Some(bounds);
                        });
                        fit
                    },
                    move |_, fit, window, _| {
                        if fit.scale <= 0. {
                            return;
                        }
                        if let Some(image) = image {
                            window.paint_drop_shadows(
                                fit.bounds,
                                Corners::default(),
                                &[BoxShadow {
                                    inset: false,
                                    color: canvas_shadow.into(),
                                    offset: point(px(0.), px(8.)),
                                    blur_radius: px(20.),
                                    spread_radius: px(1.),
                                }],
                            );
                            let _ = window.paint_image(
                                fit.bounds,
                                fit.bounds,
                                Corners::default(),
                                image,
                                0,
                                false,
                            );
                        }
                        for quad in selection_paint {
                            let mut path = PathBuilder::fill();
                            path.move_to(fit.screen_point(quad[0]));
                            for i in [1, 3, 2] {
                                path.line_to(fit.screen_point(quad[i]));
                            }
                            path.close();
                            if let Ok(path) = path.build() {
                                window.paint_path(path, rgba((accent << 8) | 0x55));
                            }
                        }
                        if let Some((mut bounds, caret, height, rotation)) = inline_paint {
                            bounds[2] = bounds[2].max(height * 0.6);
                            bounds[3] = bounds[3].max(height * 1.2);
                            outline(window, fit.rect(bounds), rgb(accent), 1.);
                            let radians = rotation.to_radians();
                            let end = [
                                caret[0] - radians.sin() * height,
                                caret[1] + radians.cos() * height,
                            ];
                            let mut path = PathBuilder::stroke(px(1.5));
                            path.move_to(fit.screen_point(caret));
                            path.line_to(fit.screen_point(end));
                            if let Ok(path) = path.build() {
                                window.paint_path(path, rgb(accent));
                            }
                        }
                        for redaction in redactions {
                            let rect = fit.rect(redaction);
                            window.paint_quad(fill(rect, rgba(0x00000044)));
                            outline(window, rect, rgb(accent), 1.);
                        }
                        if let Some(bounds) = video_selection {
                            let rect = fit.rect(bounds);
                            outline(window, rect, rgb(accent), 1.);
                            let center = rect.bottom_right();
                            let radius = if hover_handle == Some(Handle::Corner(3)) {
                                6.
                            } else {
                                4.5
                            };
                            window.paint_quad(quad(
                                Bounds {
                                    origin: center - point(px(radius), px(radius)),
                                    size: size(px(radius * 2.), px(radius * 2.)),
                                },
                                px(1.),
                                rgb(0xffffff),
                                px(1.5),
                                rgb(accent),
                                BorderStyle::Solid,
                            ));
                        }
                        if let Some(bounds) = selection {
                            if !matches!(
                                controls,
                                Some(
                                    SelectionControls::Endpoints(_)
                                        | SelectionControls::Quad { .. }
                                )
                            ) {
                                outline(window, fit.rect(bounds), rgb(accent), 1.);
                            }
                        }
                        if let Some(controls) = controls {
                            let handles = interaction::handles(controls, f64::from(fit.scale));
                            let corners = match controls {
                                SelectionControls::Quad { corners, .. } => Some(corners),
                                SelectionControls::Box(bounds) => {
                                    Some(interaction::corners(bounds))
                                }
                                _ => None,
                            };
                            if let Some(corners) = corners {
                                if matches!(controls, SelectionControls::Quad { .. }) {
                                    let mut border = PathBuilder::stroke(px(1.));
                                    for (i, index) in [0, 1, 3, 2, 0].into_iter().enumerate() {
                                        if i == 0 {
                                            border.move_to(fit.screen_point(corners[index]));
                                        } else {
                                            border.line_to(fit.screen_point(corners[index]));
                                        }
                                    }
                                    if let Ok(border) = border.build() {
                                        window.paint_path(border, rgb(accent));
                                    }
                                }
                                if let Some((_, rotation)) = handles
                                    .iter()
                                    .find(|(handle, _)| *handle == Handle::Rotation)
                                {
                                    let top = [
                                        (corners[0][0] + corners[1][0]) / 2.,
                                        (corners[0][1] + corners[1][1]) / 2.,
                                    ];
                                    let mut stem = PathBuilder::stroke(px(1.));
                                    stem.move_to(fit.screen_point(top));
                                    stem.line_to(fit.screen_point(*rotation));
                                    if let Ok(stem) = stem.build() {
                                        window.paint_path(stem, rgb(accent));
                                    }
                                }
                            }
                            for (handle, point) in handles {
                                let center = fit.screen_point(point);
                                let hovered = hover_handle == Some(handle)
                                    || dragging
                                        .is_some_and(|gesture| gesture.handle == Some(handle));
                                let radius = if hovered { 6. } else { 4.5 };
                                window.paint_quad(quad(
                                    Bounds {
                                        origin: center - gpui::point(px(radius), px(radius)),
                                        size: size(px(radius * 2.), px(radius * 2.)),
                                    },
                                    px(
                                        if matches!(handle, Handle::Rotation | Handle::Endpoint(_))
                                        {
                                            radius
                                        } else {
                                            1.
                                        },
                                    ),
                                    rgb(if hovered { accent } else { 0xffffff }),
                                    px(1.5),
                                    rgb(accent),
                                    BorderStyle::Solid,
                                ));
                            }
                        }
                        if let Some((points, video_adjustment)) = drag
                            && let (Some(start), Some(end)) = (points.first(), points.last())
                        {
                            if matches!(tool, Tool::Arrow | Tool::Line | Tool::Pen) && !is_blur {
                                let mut path =
                                    PathBuilder::stroke(px((width as f32 * fit.scale).max(1.)));
                                path.move_to(fit.screen_point(*start));
                                if tool == Tool::Pen {
                                    for point in points.iter().skip(1) {
                                        path.line_to(fit.screen_point(*point));
                                    }
                                } else {
                                    path.line_to(fit.screen_point(*end));
                                }
                                if let Ok(path) = path.build() {
                                    window.paint_path(path, rgb(color));
                                }
                                if tool == Tool::Arrow {
                                    let [left, right] =
                                        interaction::arrow_head(*start, *end, width as f64);
                                    let mut head = PathBuilder::fill();
                                    head.move_to(fit.screen_point(*end));
                                    head.line_to(fit.screen_point(left));
                                    head.line_to(fit.screen_point(right));
                                    head.close();
                                    if let Ok(head) = head.build() {
                                        window.paint_path(head, rgb(color));
                                    }
                                }
                            } else if tool != Tool::Select || is_blur {
                                let geometry = video_adjustment.map_or_else(
                                    || normalized_rect(*start, *end),
                                    |adjustment| adjustment.bounds(*start, *end, dims),
                                );
                                let geometry = match tool {
                                    Tool::CutoutVertical => {
                                        interaction::cut_preview(geometry, false, dims)
                                    }
                                    Tool::CutoutHorizontal => {
                                        interaction::cut_preview(geometry, true, dims)
                                    }
                                    _ => geometry,
                                };
                                let rect = fit.rect(geometry);
                                if tool == Tool::Highlight {
                                    window.paint_quad(fill(rect, rgba((color << 8) | 0x59)));
                                } else if tool == Tool::Ellipse {
                                    let mut ellipse =
                                        PathBuilder::stroke(px((width as f32 * fit.scale).max(1.)));
                                    for (index, p) in interaction::ellipse_points(geometry)
                                        .into_iter()
                                        .enumerate()
                                    {
                                        if index == 0 {
                                            ellipse.move_to(fit.screen_point(p));
                                        } else {
                                            ellipse.line_to(fit.screen_point(p));
                                        }
                                    }
                                    if let Ok(path) = ellipse.build() {
                                        window.paint_path(path, rgb(color));
                                    }
                                } else {
                                    outline(
                                        window,
                                        rect,
                                        rgb(if tool == Tool::Box { color } else { accent }),
                                        2.,
                                    );
                                }
                            }
                        }
                    },
                )
                .size_full(),
            )
            .when_some(inline, |surface, input| {
                surface.child(
                    div()
                        .id("annotation-input")
                        .role(Role::TextInput)
                        .aria_label("Annotation text")
                        .aria_value(input.value.clone())
                        .absolute()
                        .inset_0()
                        .cursor_text(),
                )
            })
    }

    fn sidebar(&self, cx: &Context<Self>) -> AnyElement {
        let theme = self.theme;
        let base = div()
            .id("properties")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(theme::INSPECTOR_WIDTH))
            .gap(px(12.))
            .p(px(16.))
            .bg(rgb(theme.paper))
            .border_l_1()
            .border_color(rgb(theme.line))
            .overflow_y_scroll()
            .text_size(px(13.));
        let enabled = !self.busy;
        if let Some(video) = self.video() {
            if let Some(gif) = &video.gif {
                return base
                    .child(div().font_weight(FontWeight::BOLD).child("Export GIF"))
                    .child(self.number_row(Number::ExportGifFps, enabled, cx))
                    .child(self.number_row(Number::ExportGifWidth, enabled, cx))
                    .child(self.check(
                        "gif-range",
                        "Use time range",
                        gif.use_range,
                        enabled,
                        Command::GifRange,
                        cx,
                    ))
                    .when(gif.use_range, |panel| {
                        panel
                            .child(self.settings_field(Field::ExportGifStart, "Start (s)", cx))
                            .child(self.settings_field(Field::ExportGifEnd, "End (s)", cx))
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.action_control(
                                "gif-cancel",
                                "Cancel",
                                Command::Gif,
                                false,
                                enabled,
                                cx,
                            ))
                            .child(self.action_control(
                                "gif-save",
                                "Export GIF",
                                Command::ExportGif,
                                true,
                                enabled,
                                cx,
                            )),
                    )
                    .into_any_element();
            }
            if !video.draw_blur {
                return div().into_any_element();
            }
            return base
                .child(div().font_weight(FontWeight::BOLD).child("Blur"))
                .child(self.number_row(Number::VideoBlurStrength, enabled, cx))
                .child(
                    div()
                        .text_color(rgb(theme.muted))
                        .text_size(px(12.))
                        .child("Drag a box on the video to add a blur layer."),
                )
                .children(video.draft.current().redactions.iter().enumerate().map(
                    |(index, blur)| {
                        let selected = video.selected_blur == Some(index);
                        self.menu_item(
                            ("blur-layer", index),
                            format!(
                                "Blur {}    {}–{}",
                                index + 1,
                                format_time(blur.start),
                                format_time(blur.end)
                            ),
                            Some("blur"),
                            Command::SelectBlur(index),
                            enabled,
                            false,
                            cx,
                        )
                        .when(selected, |row| row.text_color(rgb(theme.accent)))
                    },
                ))
                .when(video.selected_blur.is_some(), |panel| {
                    panel
                        .child(self.settings_field(Field::BlurStart, "Start (s)", cx))
                        .child(self.settings_field(Field::BlurEnd, "End (s)", cx))
                        .child(self.settings_field(Field::BlurX, "X", cx))
                        .child(self.settings_field(Field::BlurY, "Y", cx))
                        .child(self.settings_field(Field::BlurWidth, "Width", cx))
                        .child(self.settings_field(Field::BlurHeight, "Height", cx))
                        .child(self.action_control(
                            "delete-blur",
                            "Delete blur",
                            Command::DeleteBlur,
                            false,
                            true,
                            cx,
                        ))
                })
                .into_any_element();
        }
        if self.editor().is_none() {
            return div().into_any_element();
        }
        let color = u32::from_str_radix(self.style.color.get(1..7).unwrap_or("ff3b30"), 16)
            .unwrap_or(0xff3b30);
        let effects = self.effects();
        let is_text = self.tool == Tool::Text;
        base.child(
            self.property_row(
                "Color",
                div()
                    .id("stroke-color")
                    .w(px(64.))
                    .h(px(32.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(theme.line_strong))
                    .bg(rgb(color))
                    .tab_index(0)
                    .cursor_pointer()
                    .focus(move |s| s.border_color(rgb(theme.accent)))
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.command(Command::ColorMenu, window, cx)
                    })),
            ),
        )
        .child(self.number_row(Number::Stroke, enabled, cx))
        .child(self.number_row(Number::TextSize, enabled && is_text, cx))
        .child(
            self.property_row(
                "Align",
                div().flex().gap(px(2.)).children(
                    [
                        ("left", "align-left"),
                        ("center", "align-center"),
                        ("right", "align-right"),
                    ]
                    .into_iter()
                    .map(|(kind, glyph)| {
                        theme::control(
                            theme,
                            glyph,
                            theme::icon(
                                glyph,
                                14.,
                                if self.style.align == kind {
                                    theme.accent
                                } else {
                                    theme.muted
                                },
                            ),
                            self.style.align == kind,
                            enabled && is_text,
                            cx.listener(move |app, _, window, cx| {
                                app.command(Command::Align(kind), window, cx)
                            }),
                        )
                        .w(px(32.))
                        .h(px(32.))
                        .px_0()
                    }),
                ),
            ),
        )
        .child(
            div()
                .mt(px(6.))
                .font_weight(FontWeight::BOLD)
                .child("Effects"),
        )
        .child(self.check(
            "round",
            "Rounded corners",
            effects.rounded,
            enabled,
            Command::Rounded,
            cx,
        ))
        .child(
            self.number_row(Number::CornerRadius, enabled && effects.rounded, cx)
                .pl(px(4.)),
        )
        .child(self.check(
            "fade",
            "Bottom fade",
            effects.fade,
            enabled,
            Command::Fade,
            cx,
        ))
        .child(
            self.number_row(Number::FadeHeight, enabled && effects.fade, cx)
                .pl(px(4.)),
        )
        .child(
            div()
                .mt(px(8.))
                .text_color(rgb(theme.muted))
                .text_size(px(12.))
                .child("Applies to the selection and to new objects"),
        )
        .into_any_element()
    }

    fn property_row(&self, title: &'static str, control: impl IntoElement) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_1()
                    .text_color(rgb(self.theme.muted))
                    .child(title),
            )
            .child(control)
    }

    fn number_row(&self, number: Number, enabled: bool, cx: &Context<Self>) -> Div {
        let theme = self.theme;
        let value = match (number, self.value(number)) {
            (Number::CornerRadius, 0) => 16,
            (Number::FadeHeight, 0) => 96,
            (_, value) => value,
        };
        let title = number_title(number);
        let spin = |direction, glyph| {
            div()
                .id((title, direction as usize))
                .relative()
                .w(px(17.))
                .h(px(11.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(2.))
                .bg(rgb(theme.muted_surface))
                .text_color(rgb(theme.muted))
                .text_size(px(8.))
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .hover(move |s| s.text_color(rgb(theme.ink)))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.command(Command::Nudge(number, direction), window, cx)
                        }))
                })
                .child(glyph)
        };
        self.property_row(
            title,
            div()
                .flex()
                .items_center()
                .h(px(32.))
                .w(px(64.))
                .px(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(theme.line))
                .text_size(px(12.))
                .when(!enabled, |field| field.opacity(0.4))
                .child(
                    div()
                        .id(title)
                        .flex()
                        .flex_1()
                        .h_full()
                        .items_center()
                        .when(enabled, |field| {
                            field
                                .tab_index(0)
                                .cursor_pointer()
                                .focus(move |s| s.text_color(rgb(theme.accent)))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.command(Command::EditNumber(number), window, cx)
                                }))
                        })
                        .child(value.to_string()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(spin(1, "▴"))
                        .child(spin(-1, "▾")),
                ),
        )
    }

    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        enabled: bool,
        command: Command,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = self.theme;
        div()
            .id(id)
            .role(Role::CheckBox)
            .aria_label(label)
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(13.))
            .when(enabled, |row| {
                row.tab_index(0)
                    .cursor_pointer()
                    .focus(move |s| s.text_color(rgb(theme.accent)))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.command(command.clone(), window, cx)
                    }))
            })
            .when(!enabled, |row| row.opacity(0.4))
            .child(
                div()
                    .size(px(12.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(rgb(if checked {
                        theme.accent
                    } else {
                        theme.line_strong
                    }))
                    .when(checked, |checkbox| {
                        checkbox
                            .bg(rgb(theme.accent))
                            .text_color(rgb(theme.accent_text))
                            .child(theme::icon("check", 10., theme.accent_text))
                    }),
            )
            .child(label)
    }

    fn statusbar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let theme = self.theme;
        let dims = self
            .editor()
            .map(|editor| format!("{} × {}", editor.dims.0, editor.dims.1))
            .unwrap_or_default();
        let percent = self
            .zoom
            .or_else(|| {
                self.editor().map(|editor| {
                    let size = window.viewport_size();
                    let title = if cfg!(target_os = "linux") {
                        theme::TITLE_HEIGHT
                    } else {
                        0.
                    };
                    let available_width = f32::from(size.width) - theme::INSPECTOR_WIDTH - 20.;
                    let available_height = f32::from(size.height)
                        - title
                        - theme::TOOLBAR_HEIGHT
                        - theme::STATUS_HEIGHT
                        - theme::FILMSTRIP_HEIGHT
                        - 20.;
                    (available_width / editor.dims.0 as f32)
                        .min(available_height / editor.dims.1 as f32)
                        .clamp(0., 1.)
                })
            })
            .unwrap_or(1.0);
        let enabled = self.editor().is_some();
        div()
            .flex()
            .items_center()
            .flex_none()
            .gap(px(6.))
            .h(px(theme::STATUS_HEIGHT))
            .px(px(12.))
            .border_t_1()
            .border_color(rgb(theme.line))
            .bg(rgb(theme.shelf))
            .child(
                div()
                    .font_family("JetBrains Mono")
                    .text_size(px(12.))
                    .text_color(rgb(theme.muted))
                    .child(dims),
            )
            .child(div().flex_1())
            .when_some(self.status.clone(), |row, (message, error)| {
                row.child(
                    div()
                        .max_w(px(410.))
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(12.))
                        .text_color(rgb(if error { theme.danger } else { theme.muted }))
                        .child(message),
                )
            })
            .when(
                self.editor().is_some_and(|editor| editor.save_error),
                |row| {
                    row.child(
                        self.action_control(
                            "retry-save",
                            "Retry save",
                            Command::RetrySave,
                            false,
                            !self.busy,
                            cx,
                        )
                        .debug_selector(|| "retry-save".to_string()),
                    )
                },
            )
            .when(self.video().is_none(), |row| {
                row.child(
                    div()
                        .flex()
                        .gap(px(2.))
                        .child(self.action_control(
                            "zoom-out",
                            "−",
                            Command::ZoomOut,
                            false,
                            enabled,
                            cx,
                        ))
                        .child(self.action_control(
                            "zoom-fit",
                            "Fit",
                            Command::Fit,
                            false,
                            enabled,
                            cx,
                        ))
                        .child(
                            self.action_control(
                                "zoom-actual",
                                format!("{:.0}%", percent * 100.),
                                Command::Actual,
                                false,
                                enabled,
                                cx,
                            )
                            .min_w(px(46.)),
                        )
                        .child(self.action_control(
                            "zoom-in",
                            "+",
                            Command::ZoomIn,
                            false,
                            enabled,
                            cx,
                        )),
                )
            })
            .child(
                div()
                    .ml(px(8.))
                    .text_size(px(12.))
                    .text_color(rgb(theme.muted))
                    .flex_none()
                    .child(format!(
                        "{} {}",
                        self.entries.len(),
                        if self.entries.len() == 1 {
                            "shot"
                        } else {
                            "shots"
                        }
                    )),
            )
    }

    fn action_control(
        &self,
        id: impl Into<ElementId>,
        content: impl IntoElement,
        command: Command,
        active: bool,
        enabled: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        theme::control(
            self.theme,
            id,
            content,
            active,
            enabled,
            cx.listener(move |app, _, window, cx| app.command(command.clone(), window, cx)),
        )
    }

    fn filmstrip(&self, cx: &Context<Self>) -> Stateful<Div> {
        let theme = self.theme;
        div()
            .id("filmstrip")
            .track_focus(&self.gallery_focus)
            .flex()
            .items_center()
            .flex_none()
            .px(px(12.))
            .gap(px(12.))
            .h(px(theme::FILMSTRIP_HEIGHT))
            .overflow_x_scroll()
            .border_t_1()
            .border_color(rgb(theme.line))
            .bg(rgb(theme.shelf))
            .when(self.entries.is_empty(), |strip| {
                strip.child(
                    div()
                        .px(px(8.))
                        .text_size(px(12.))
                        .text_color(rgb(theme.muted))
                        .child("No captures yet"),
                )
            })
            .children(self.entries.iter().enumerate().map(|(index, entry)| {
                let path = entry.capture.path.clone();
                let select_path = path.clone();
                let menu_path = path.clone();
                let gallery = cx.weak_entity();
                let external_gallery = gallery.clone();
                let selected = self.selected.contains(&path);
                let pinned = self.pins.contains(&path);
                let (date, time) = date_labels(entry.capture.created_at);
                let video = entry.capture.kind == CaptureKind::Video;
                div()
                    .id(("capture", index))
                    .role(Role::Button)
                    .aria_label(entry.capture.title.clone())
                    .aria_selected(selected)
                    .group("capture-card")
                    .relative()
                    .flex_none()
                    .w(px(theme::CARD_WIDTH))
                    .h(px(theme::CARD_HEIGHT))
                    .rounded(px(4.))
                    .overflow_hidden()
                    .bg(rgb(theme.paper))
                    .border_1()
                    .border_color(rgb(if selected || pinned {
                        theme.accent
                    } else {
                        theme.line
                    }))
                    .when(selected, |card| {
                        card.shadow(vec![BoxShadow {
                            inset: false,
                            color: rgb(theme.accent).into(),
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(0.),
                            spread_radius: px(1.),
                        }])
                    })
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| style.border_color(rgb(theme.muted)))
                    .focus(move |style| style.border_color(rgb(theme.accent)))
                    .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                        app.select_entry(select_path.clone(), event.modifiers(), window, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                            app.gallery_menu(menu_path.clone(), event.position, window, cx);
                        }),
                    )
                    .on_drag(path.clone(), move |path: &PathBuf, _, window, cx| {
                        let _ =
                            gallery.update(cx, |app, cx| app.drag_out(path.clone(), window, cx));
                        cx.new(|_| {
                            FileDragPreview(
                                path.file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned(),
                                theme,
                            )
                        })
                    })
                    .external_drag_payload(move |path: &PathBuf, window, cx| {
                        external_gallery
                            .update(cx, |app, cx| app.wayland_file_payload(path, window, cx))
                            .ok()
                            .flatten()
                    })
                    .when_some(entry.thumbnail.clone(), |tile, image| {
                        tile.child(
                            img(image)
                                .absolute()
                                .size_full()
                                .object_fit(ObjectFit::Cover),
                        )
                    })
                    .when(video, |tile| {
                        tile.child(
                            div()
                                .absolute()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(rgb(0xffffff))
                                .child(theme::icon("play", 24., 0xffffff)),
                        )
                    })
                    .when(pinned, |tile| {
                        tile.child(
                            div()
                                .absolute()
                                .left(px(4.))
                                .top(px(4.))
                                .size(px(20.))
                                .flex()
                                .justify_center()
                                .items_center()
                                .rounded_full()
                                .bg(rgb(theme.accent))
                                .text_color(rgb(theme.accent_text))
                                .child(theme::icon("pin", 12., theme.accent_text)),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .flex()
                            .justify_between()
                            .items_end()
                            .px(px(6.))
                            .pb(px(3.))
                            .h(px(26.))
                            .text_size(px(12.))
                            .text_color(rgb(0xffffff))
                            .bg(linear_gradient(
                                0.,
                                linear_color_stop(rgba(0x000000b3), 0.),
                                linear_color_stop(rgba(0x00000000), 1.),
                            ))
                            .child(date)
                            .child(time),
                    )
            }))
    }

    fn blur_timing(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let entity = cx.weak_entity();
        let bands = self
            .video()
            .map(|video| {
                let duration = video.session.metadata().duration_secs.max(0.001);
                video
                    .draft
                    .current()
                    .redactions
                    .iter()
                    .enumerate()
                    .map(|(index, blur)| {
                        let (start, end) = self
                            .blur_span_drag
                            .filter(|drag| drag.index == index)
                            .map_or((blur.start, blur.end), |drag| drag.range);
                        let selected = video.selected_blur == Some(index);
                        let palette = [0x14cdd1, 0xfca744, 0x849dff, 0xe385ed, 0x62cf83];
                        let color = palette[index % palette.len()];
                        let left = (start / duration).clamp(0., 1.) as f32;
                        let width =
                            ((end - start) / duration).clamp(0., 1. - f64::from(left)) as f32;
                        div()
                            .absolute()
                            .top(px(3.))
                            .h(px(14.))
                            .left(relative(left))
                            .w(relative(width))
                            .min_w(px(4.))
                            .rounded(px(3.))
                            .bg(rgba((color << 8) | if selected { 0x80 } else { 0x40 }))
                            .border_1()
                            .border_color(rgba((color << 8) | if selected { 0xff } else { 0x8c }))
                            .when(selected, |band| {
                                band.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .top_0()
                                        .bottom_0()
                                        .w(px(2.))
                                        .bg(rgb(color)),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .right_0()
                                        .top_0()
                                        .bottom_0()
                                        .w(px(2.))
                                        .bg(rgb(color)),
                                )
                            })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        div()
            .id("blur-timing")
            .relative()
            .h(px(20.))
            .bg(rgb(theme.muted_surface))
            .rounded(px(4.))
            .cursor(CursorStyle::Crosshair)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &MouseDownEvent, _, cx| {
                    app.blur_span_press(event.position.x, cx);
                }),
            )
            .on_mouse_move(cx.listener(|app, event: &MouseMoveEvent, _, cx| {
                app.blur_span_move(event.position.x, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, event: &MouseUpEvent, window, cx| {
                    app.blur_span_release(event.position.x, window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|app, event: &MouseUpEvent, window, cx| {
                    app.blur_span_release(event.position.x, window, cx);
                }),
            )
            .tooltip(move |_, cx| {
                cx.new(|_| {
                    ToolTip(
                        "Drag a band to move it or drag its edges to change the timing".into(),
                        theme,
                    )
                })
                .into()
            })
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let _ = entity.update(cx, |app, _| app.blur_span_bounds = Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .size_full(),
            )
            .children(bands)
    }

    fn video_controls(&self, cx: &Context<Self>) -> AnyElement {
        let Some(video) = self.video() else {
            return div().into_any_element();
        };
        let theme = self.theme;
        let duration = video.session.metadata().duration_secs.max(0.001);
        let fraction = (video.position / duration).clamp(0., 1.) as f32;
        let range = video.range;
        let trim_handles = range
            .into_iter()
            .flat_map(|(start, end)| {
                [
                    (
                        "trim-start-handle",
                        "Trim start",
                        TimelineEdge::Start,
                        start,
                    ),
                    ("trim-end-handle", "Trim end", TimelineEdge::End, end),
                ]
            })
            .map(|(id, title, edge, value)| {
                div()
                    .id(id)
                    .role(Role::Slider)
                    .aria_label(title)
                    .aria_value(format!("{value:.2} seconds"))
                    .absolute()
                    .left(relative((value / duration).clamp(0., 1.) as f32))
                    .top(px(5.))
                    .ml(px(-4.))
                    .w(px(8.))
                    .h(px(18.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(rgb(theme.accent))
                    .bg(rgb(theme.accent))
                    .when(!self.busy, |handle| {
                        handle
                            .tab_index(0)
                            .focus(move |style| style.border_color(rgb(theme.ink)))
                            .on_key_down(cx.listener(
                                move |app, event: &KeyDownEvent, window, cx| {
                                    let delta = if event.keystroke.modifiers.shift {
                                        1.
                                    } else {
                                        0.1
                                    };
                                    let value = match event.keystroke.key.as_str() {
                                        "left" => value - delta,
                                        "right" => value + delta,
                                        "home" => 0.,
                                        "end" => duration,
                                        _ => return,
                                    };
                                    app.command(Command::AdjustTrim(edge, value), window, cx);
                                    cx.stop_propagation();
                                },
                            ))
                    })
                    .tooltip(move |_, cx| cx.new(|_| ToolTip(title.into(), theme)).into())
            });
        let entity = cx.weak_entity();
        let track = div()
            .id("timeline")
            .role(Role::Slider)
            .aria_label("Seek video")
            .debug_selector(|| "seek-video".to_string())
            .tab_index(0)
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                let current = app.video().map_or(0., |video| video.position);
                let delta = if event.keystroke.modifiers.shift {
                    1.
                } else {
                    0.1
                };
                let position = match event.keystroke.key.as_str() {
                    "left" => current - delta,
                    "right" => current + delta,
                    "home" => 0.,
                    "end" => duration,
                    _ => return,
                };
                app.command(
                    Command::Seek((position / duration).clamp(0., 1.)),
                    window,
                    cx,
                );
                cx.stop_propagation();
            }))
            .aria_value(format!("{:.2} seconds", video.position))
            .relative()
            .flex_1()
            .min_w(px(80.))
            .h(px(28.))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::timeline_press))
            .on_mouse_move(cx.listener(|app, event: &MouseMoveEvent, _, cx| {
                app.timeline_move(event.position.x, cx)
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, event: &MouseUpEvent, window, cx| {
                    app.timeline_release(event.position.x, window, cx)
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|app, event: &MouseUpEvent, window, cx| {
                    app.timeline_release(event.position.x, window, cx)
                }),
            )
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let _ = entity.update(cx, |app, _| app.timeline_bounds = Some(bounds));
                    },
                    move |bounds, _, window, _| {
                        let origin = point(bounds.origin.x, bounds.center().y - px(2.));
                        let width = bounds.size.width;
                        window.paint_quad(fill(
                            Bounds {
                                origin,
                                size: size(width, px(4.)),
                            },
                            rgb(theme.line_strong),
                        ));
                        let filled = if let Some((start, end)) = range {
                            let offset = width * (start / duration) as f32;
                            let width = width * ((end - start) / duration).max(0.) as f32;
                            Bounds {
                                origin: point(origin.x + offset, origin.y),
                                size: size(width, px(4.)),
                            }
                        } else {
                            Bounds {
                                origin,
                                size: size(width * fraction, px(4.)),
                            }
                        };
                        window.paint_quad(fill(filled, rgb(theme.accent)));
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(
                                    origin.x + width * fraction - px(4.),
                                    origin.y - px(3.),
                                ),
                                size: size(px(8.), px(10.)),
                            },
                            rgb(theme.accent),
                        ));
                    },
                )
                .size_full(),
            )
            .children(trim_handles);
        let bar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(px(10.))
            .px(px(12.))
            .h(px(44.))
            .bg(rgb(theme.paper))
            .border_t_1()
            .border_color(rgb(theme.line))
            .child(self.action_control(
                "play-pause",
                theme::icon(if video.playing { "pause" } else { "play" }, 14., theme.ink),
                Command::Play,
                false,
                !self.busy,
                cx,
            ))
            .child(
                div()
                    .font_family("JetBrains Mono")
                    .text_size(px(12.))
                    .text_color(rgb(theme.muted))
                    .child(format!(
                        "{} / {}",
                        format_time(video.position),
                        format_time(duration)
                    )),
            )
            .child(track)
            .when_some(range, |bar, (start, end)| {
                bar.child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(self.action_control(
                            "range-start",
                            format!("{start:.2}"),
                            Command::EditField(Field::EditStart, "Start time"),
                            false,
                            true,
                            cx,
                        ))
                        .child(div().items_center().text_color(rgb(theme.muted)).child("–"))
                        .child(self.action_control(
                            "range-end",
                            format!("{end:.2}"),
                            Command::EditField(Field::EditEnd, "End time"),
                            false,
                            true,
                            cx,
                        )),
                )
            });
        div()
            .flex_none()
            .bg(rgb(theme.paper))
            .child(bar)
            .when(
                video.draw_blur && !video.draft.current().redactions.is_empty(),
                |controls| controls.child(div().px(px(12.)).pb(px(8.)).child(self.blur_timing(cx))),
            )
            .into_any_element()
    }

    fn menu_item(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        icon: Option<&'static str>,
        command: Command,
        enabled: bool,
        danger: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        theme::menu_item(
            self.theme,
            id,
            label,
            icon,
            enabled,
            danger,
            cx.listener(move |app, _, window, cx| app.command(command.clone(), window, cx)),
        )
    }

    fn menu(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(menu) = &self.menu else {
            return div().into_any_element();
        };
        let theme = self.theme;
        let panel = theme::menu_panel(theme);
        let content = match menu {
            Menu::Toolbar(hidden) => panel
                .absolute()
                .right(px(54.))
                .top(px(if cfg!(target_os = "linux") { 82. } else { 50. }))
                .children(hidden.iter().enumerate().map(|(i, tool)| {
                    self.menu_item(
                        ("overflow", i),
                        tool.label,
                        Some(tool.glyph),
                        tool.command.clone(),
                        tool.enabled,
                        false,
                        cx,
                    )
                    .when(tool.active, |row| row.text_color(rgb(theme.accent)))
                })),
            Menu::Gallery { position } => {
                let viewport = window.viewport_size();
                let left = position.x.min(viewport.width - px(210.)).max(px(4.));
                let top = position.y.min(viewport.height - px(192.)).max(px(4.));
                let selected = self.selected.len();
                let single = selected <= 1;
                let pinned = self
                    .path()
                    .is_some_and(|path| self.pins.iter().any(|pin| pin == path));
                let copy = if selected > 1 {
                    format!("Copy {selected} files")
                } else if self.video().is_some() {
                    "Copy file".into()
                } else {
                    "Copy image".into()
                };
                panel
                    .absolute()
                    .left(left)
                    .top(top)
                    .child(self.menu_item("copy", copy, None, Command::Copy, true, false, cx))
                    .when(single, |menu| {
                        menu.child(self.menu_item(
                            "save-as",
                            "Save as…",
                            None,
                            Command::SaveAs,
                            true,
                            false,
                            cx,
                        ))
                        .child(self.menu_item(
                            "reveal",
                            "Show in folder",
                            None,
                            Command::Reveal,
                            true,
                            false,
                            cx,
                        ))
                        .child(self.menu_item(
                            "pin",
                            if pinned { "Unpin" } else { "Pin" },
                            None,
                            Command::Pin,
                            true,
                            false,
                            cx,
                        ))
                    })
                    .child(div().h(px(1.)).mx(px(6.)).my(px(4.)).bg(rgb(theme.line)))
                    .child(self.menu_item(
                        "trash",
                        if single {
                            "Move to trash".into()
                        } else {
                            format!("Move {selected} items to trash")
                        },
                        None,
                        Command::Trash,
                        true,
                        true,
                        cx,
                    ))
            }
            Menu::Colors => panel
                .absolute()
                .right(px(16.))
                .top(px(144.))
                .p_2()
                .w(px(176.))
                .child(
                    div().flex().flex_wrap().gap(px(4.)).children(
                        [
                            0xff3b30, 0xff9500, 0xffcc00, 0x34c759, 0x2fd4d4, 0x007aff, 0x5856d6,
                            0xaf52de, 0x000000, 0x596879, 0xaaaaaa, 0xffffff,
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, color)| {
                            div()
                                .id(("color", i))
                                .size(px(22.))
                                .rounded(px(4.))
                                .bg(rgb(color))
                                .border_1()
                                .border_color(rgb(theme.line_strong))
                                .tab_index(0)
                                .cursor_pointer()
                                .focus(move |s| s.border_color(rgb(theme.accent)))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.command(Command::SetColor(color), window, cx)
                                }))
                        }),
                    ),
                )
                .child(self.menu_item(
                    "custom-color",
                    "Custom color…",
                    None,
                    Command::EditField(Field::Color, "Stroke color"),
                    true,
                    false,
                    cx,
                )),
        };
        div()
            .absolute()
            .inset_0()
            .child(div().absolute().inset_0().on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, _, cx| {
                    app.menu = None;
                    cx.notify();
                }),
            ))
            .child(content)
            .into_any_element()
    }

    fn capture_dialog(&self, cx: &Context<Self>) -> Div {
        use CaptureTarget::{Region, Screen, Window as CaptureWindow};
        use RecordingTarget::{
            Region as RecordRegion, Screen as RecordScreen, Window as RecordWindow,
        };
        let theme = self.theme;
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(16.))
                    .child("Capture"),
            )
            .child(
                div()
                    .flex()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap_1()
                            .child(
                                div()
                                    .px_2()
                                    .text_color(rgb(theme.muted))
                                    .child("Screenshot"),
                            )
                            .children(
                                [
                                    ("Region", Region),
                                    ("Window", CaptureWindow),
                                    ("Full Screen", Screen),
                                ]
                                .into_iter()
                                .map(|(label, target)| {
                                    self.menu_item(
                                        label,
                                        label,
                                        Some("capture"),
                                        Command::Capture(target),
                                        !self.busy,
                                        false,
                                        cx,
                                    )
                                }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap_1()
                            .child(div().px_2().text_color(rgb(theme.muted)).child("Recording"))
                            .children(
                                [
                                    ("Record Region", RecordRegion),
                                    ("Record Window", RecordWindow),
                                    ("Record Full Screen", RecordScreen),
                                ]
                                .into_iter()
                                .map(|(label, target)| {
                                    self.menu_item(
                                        label,
                                        label,
                                        Some("record"),
                                        Command::Record(target),
                                        self.recording.is_none() && !self.busy,
                                        false,
                                        cx,
                                    )
                                }),
                            ),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(theme.line)))
            .child(self.check(
                "capture-cursor",
                "Include cursor",
                self.settings.capture_cursor,
                true,
                Command::Toggle(Setting::Cursor),
                cx,
            ))
            .child(self.number_row(Number::CaptureDelay, true, cx))
    }

    fn settings_field(&self, field: Field, label: &'static str, cx: &Context<Self>) -> Div {
        if matches!(self.dialog, Some(Dialog::Settings(_))) {
            return div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(self.theme.muted))
                        .child(label),
                )
                .child(self.settings_input(field, label, cx));
        }
        self.property_row(
            label,
            self.action_control(
                label,
                self.field(field),
                Command::EditField(field, label),
                false,
                !self.busy,
                cx,
            )
            .min_w(px(58.))
            .h(px(28.)),
        )
    }

    fn settings_input(
        &self,
        field: Field,
        label: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = self.theme;
        let editing = self.input.as_ref().filter(|input| input.field == field);
        let value = editing.map_or_else(|| self.field(field), |input| input.value.clone());
        let text = if field.secret() && !value.is_empty() {
            "••••••••".to_owned()
        } else {
            value
        };
        let content = if let Some(input) = editing.filter(|input| !input.replace) {
            let split = if field.secret() {
                text.len()
            } else {
                input.cursor
            };
            let (left, right) = text.split_at(split);
            div()
                .flex()
                .items_center()
                .overflow_hidden()
                .child(div().truncate().child(left.to_owned()))
                .child(div().flex_none().w(px(1.)).h(px(14.)).bg(rgb(theme.accent)))
                .child(div().truncate().child(right.to_owned()))
        } else {
            div()
                .truncate()
                .child(text)
                .when(editing.is_some(), |text| text.bg(rgb(theme.muted_surface)))
        };
        self.action_control(
            SharedString::from(format!("settings-input-{label}")),
            content.w_full().min_w_0().text_color(rgb(theme.ink)),
            Command::EditField(field, label),
            editing.is_some(),
            !self.busy,
            cx,
        )
        .w_full()
        .role(Role::TextInput)
        .aria_label(label)
        .min_w_0()
        .h(px(30.))
        .justify_start()
        .px(px(9.))
        .bg(rgb(theme.canvas))
        .border_color(rgb(if editing.is_some() {
            theme.accent
        } else {
            theme.line
        }))
        .cursor_text()
        .tooltip(move |_, cx| cx.new(|_| ToolTip(label.into(), theme)).into())
    }

    fn settings_choice(
        &self,
        label: &'static str,
        choice: SettingsChoice,
        value: &str,
        options: Vec<(String, String)>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let expanded = self.settings_choice == Some(choice);
        let shown = options
            .iter()
            .find(|(id, _)| id == value)
            .map_or_else(|| value.to_owned(), |(_, name)| name.clone());
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme.muted))
                    .child(label),
            )
            .child(
                self.action_control(
                    SharedString::from(format!("settings-choice-{label}")),
                    div()
                        .w_full()
                        .flex()
                        .justify_between()
                        .child(div().truncate().child(shown))
                        .child(div().text_color(rgb(theme.muted)).child(if expanded {
                            "▴"
                        } else {
                            "▾"
                        })),
                    Command::ChooseSetting(choice),
                    expanded,
                    !self.busy,
                    cx,
                )
                .w_full()
                .aria_label(label)
                .aria_expanded(expanded)
                .h(px(30.))
                .justify_start()
                .bg(rgb(theme.canvas)),
            )
            .when(expanded, |row| {
                row.child(
                    theme::menu_panel(theme)
                        .id(SharedString::from(format!("settings-choice-list-{label}")))
                        .w_full()
                        .min_w_0()
                        .max_h(px(168.))
                        .overflow_y_scroll()
                        .children(options.into_iter().enumerate().map(|(index, (id, name))| {
                            let selected = id == value;
                            self.menu_item(
                                (label, index),
                                name,
                                None,
                                Command::SetChoice(choice, id),
                                true,
                                false,
                                cx,
                            )
                            .when(selected, |item| item.text_color(rgb(theme.accent)))
                        })),
                )
            })
    }

    fn settings_dialog(&self, tab: SettingsTab, cx: &Context<Self>) -> Div {
        use SettingsTab::*;
        let theme = self.theme;
        let settings_check = |id, label, setting| {
            self.check(
                id,
                label,
                self.setting(setting),
                Self::setting_supported(setting),
                Command::Toggle(setting),
                cx,
            )
            .when(!Self::setting_supported(setting), |control| {
                control.tooltip(move |_, cx| {
                    cx.new(|_| ToolTip("Not supported on this platform".into(), theme))
                        .into()
                })
            })
        };
        let settings = self.ui_settings();
        let devices = |choice: SettingsChoice| {
            let default = match choice {
                SettingsChoice::Microphone => "Default",
                _ => "None / default",
            };
            let names = self
                .devices
                .as_ref()
                .and_then(|result| result.as_ref().ok());
            let names = match choice {
                SettingsChoice::Microphone => names.map(|devices| &devices.microphone),
                _ => names.map(|devices| &devices.camera),
            };
            std::iter::once((String::new(), default.to_owned()))
                .chain(
                    names
                        .into_iter()
                        .flatten()
                        .map(|name| (name.clone(), name.clone())),
                )
                .collect::<Vec<_>>()
        };
        let fields = match tab {
            General => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(theme.muted))
                                .child("Library folder"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().min_w_0().child(self.settings_input(
                                    Field::Library,
                                    "Library folder",
                                    cx,
                                )))
                                .child(
                                    self.action_control(
                                        "library-folder",
                                        "Browse…",
                                        Command::LibraryFolder,
                                        false,
                                        true,
                                        cx,
                                    )
                                    .h(px(30.)),
                                ),
                        ),
                )
                .child(self.property_row(
                    "Additional folders",
                    self.action_control(
                        "add-library-folder",
                        "Add…",
                        Command::AddLibraryFolder,
                        false,
                        true,
                        cx,
                    ),
                ))
                .children(settings.extra_dirs.iter().enumerate().map(|(idx, dir)| {
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(div().truncate().child(dir.clone()))
                        .child(self.action_control(
                            ("remove-folder", idx),
                            "Remove",
                            Command::RemoveLibraryFolder(idx),
                            false,
                            true,
                            cx,
                        ))
                }))
                .child(self.settings_field(Field::Hotkey, "Capture shortcut", cx))
                .when(cfg!(target_os = "linux"), |fields| {
                    fields.child(self.action_control(
                        "show-shortcuts",
                        "Open desktop shortcuts",
                        Command::ShowShortcuts,
                        false,
                        true,
                        cx,
                    ))
                })
                .child(settings_check(
                    "copy-after-capture",
                    "Copy to clipboard after capture",
                    Setting::CopyAfterCapture,
                ))
                .child(settings_check(
                    "show-after-capture",
                    "Show gallery after capture",
                    Setting::ShowAfterCapture,
                ))
                .child(settings_check(
                    "quick-actions",
                    "Enable quick bar",
                    Setting::QuickActions,
                ))
                .child(settings_check(
                    "pin-on-top",
                    "Pin window on top",
                    Setting::PinOnTop,
                ))
                .child(self.number_row(Number::QuickTimeout, settings.quick_bar_enabled, cx))
                .child(settings_check(
                    "dark",
                    "Dark appearance",
                    Setting::DarkTheme,
                )),
            Capture => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(settings_check("cursor", "Capture cursor", Setting::Cursor))
                .child(self.number_row(Number::CaptureDelay, true, cx)),
            Recording => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(settings_check(
                    "mic-enabled",
                    "Record microphone",
                    Setting::Mic,
                ))
                .child(self.settings_choice(
                    "Microphone device",
                    SettingsChoice::Microphone,
                    &settings.mic_device,
                    devices(SettingsChoice::Microphone),
                    cx,
                ))
                .child(settings_check(
                    "noise",
                    "Noise suppression",
                    Setting::NoiseSuppression,
                ))
                .child(self.number_row(Number::Countdown, true, cx))
                .child(self.settings_choice(
                    "Camera device",
                    SettingsChoice::Camera,
                    &settings.camera_device,
                    devices(SettingsChoice::Camera),
                    cx,
                ))
                .child(settings_check("halo", "Cursor halo", Setting::CursorHalo))
                .when_some(
                    self.devices
                        .as_ref()
                        .and_then(|result| result.as_ref().err()),
                    |panel, error| {
                        panel.child(div().text_color(rgb(theme.danger)).child(error.clone()))
                    },
                )
                .child(self.number_row(Number::DefaultVideoBlurStrength, true, cx))
                .child(self.number_row(Number::GifFps, true, cx))
                .child(self.number_row(Number::GifWidth, true, cx)),
            Output => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(settings_check(
                    "default-round",
                    "Rounded corners",
                    Setting::DefaultRounded,
                ))
                .child(self.number_row(Number::DefaultCornerRadius, settings.effect_rounded, cx))
                .child(settings_check(
                    "default-fade",
                    "Fade edges",
                    Setting::DefaultFade,
                ))
                .child(self.number_row(Number::DefaultFadeHeight, settings.effect_fade, cx))
                .child(self.number_row(Number::DefaultStroke, true, cx))
                .child(self.number_row(Number::DefaultTextSize, true, cx))
                .child(self.settings_field(Field::DefaultColor, "Default tool color", cx)),
            Sharing => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    div()
                        .text_color(rgb(theme.muted))
                        .child("Select a provider and configure its destination."),
                )
                .child(settings_check(
                    "auto-share",
                    "Share automatically after capture",
                    Setting::AutoShare,
                ))
                .child(
                    self.settings_choice(
                        "Default provider",
                        SettingsChoice::ShareProvider,
                        settings
                            .extra
                            .get("share_provider")
                            .map(String::as_str)
                            .unwrap_or("onedrive"),
                        [
                            ("onedrive", "OneDrive / SharePoint"),
                            ("s3", "S3-compatible"),
                            ("azure", "Azure Blob"),
                        ]
                        .into_iter()
                        .map(|(id, name)| (id.to_owned(), name.to_owned()))
                        .collect(),
                        cx,
                    ),
                )
                .child(self.settings_field(
                    Field::Extra("share_expiry_days"),
                    "Link expiry (days)",
                    cx,
                ))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("S3-compatible storage"),
                )
                .children(
                    [
                        ("s3_endpoint", "Endpoint"),
                        ("s3_bucket", "Bucket"),
                        ("s3_region", "Region"),
                        ("s3_access_key", "Access key"),
                        ("s3_secret_key", "Secret key"),
                    ]
                    .into_iter()
                    .map(|(key, label)| self.settings_field(Field::Extra(key), label, cx)),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Azure Blob Storage"),
                )
                .children(
                    [
                        ("azure_account", "Account"),
                        ("azure_container", "Container"),
                        ("azure_key", "Account key"),
                    ]
                    .into_iter()
                    .map(|(key, label)| self.settings_field(Field::Extra(key), label, cx)),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("OneDrive / SharePoint"),
                )
                .child(self.settings_field(Field::Extra("graph_client_id"), "Application ID", cx))
                .when_some(self.graph_code.clone(), |section, code| {
                    section.child(self.property_row(
                        "Microsoft sign-in code",
                        self.action_control(
                            "copy-graph-code",
                            code,
                            Command::CopyGraphCode,
                            false,
                            true,
                            cx,
                        ),
                    ))
                })
                .when_some(
                    self.graph_account
                        .as_deref()
                        .filter(|value| !value.is_empty()),
                    |section, account| {
                        section.child(self.property_row(
                            "Connected account",
                            div().truncate().child(account.to_owned()),
                        ))
                    },
                )
                .child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(self.action_control(
                            "connect-graph",
                            "Connect Microsoft account",
                            Command::ConnectGraph,
                            false,
                            self.graph_code.is_none() && !self.busy,
                            cx,
                        ))
                        .child(self.action_control(
                            "connect-graph-device",
                            "Use a device code",
                            Command::ConnectGraphDevice,
                            false,
                            self.graph_code.is_none() && !self.busy,
                            cx,
                        ))
                        .when(
                            self.graph_code.is_some()
                                || self
                                    .graph_account
                                    .as_ref()
                                    .is_some_and(|account| !account.is_empty()),
                            |actions| {
                                actions.child(self.action_control(
                                    "disconnect-graph",
                                    "Disconnect",
                                    Command::DisconnectGraph,
                                    false,
                                    true,
                                    cx,
                                ))
                            },
                        ),
                )
                .child(self.sharepoint_settings(cx)),
            Ai => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(self.settings_field(Field::Extra("ai_endpoint"), "AI endpoint", cx))
                .child(self.settings_field(Field::Extra("ai_model"), "Model", cx))
                .child(self.settings_field(Field::Extra("ai_api_key"), "API key", cx))
                .child(
                    self.action_control(
                        "test-ai",
                        "Test connection",
                        Command::TestAiConnection,
                        false,
                        !self.busy,
                        cx,
                    )
                    .h(px(30.))
                    .w(px(120.)),
                ),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .min_h(px(0.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(16.))
                            .child("Settings"),
                    )
                    .child(self.action_control(
                        "settings-close",
                        theme::icon("close", 14., theme.ink),
                        Command::CloseDialog,
                        false,
                        true,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(px(3.))
                    .border_b_1()
                    .border_color(rgb(theme.line))
                    .children(
                        [
                            (General, "General"),
                            (Capture, "Capture"),
                            (Recording, "Recording"),
                            (Output, "Output"),
                            (Sharing, "Sharing"),
                            (Ai, "AI"),
                        ]
                        .into_iter()
                        .map(|(value, label)| {
                            self.action_control(
                                label,
                                label,
                                Command::SettingsTab(value),
                                false,
                                !self.busy,
                                cx,
                            )
                            .rounded(px(0.))
                            .border_0()
                            .border_b_2()
                            .border_color(rgb(if tab == value {
                                theme.accent
                            } else {
                                theme.overlay
                            }))
                            .bg(rgb(theme.overlay))
                            .text_color(rgb(if tab == value {
                                theme.accent
                            } else {
                                theme.muted
                            }))
                            .h(px(34.))
                        }),
                    ),
            )
            .child(
                div()
                    .id("settings-fields")
                    .min_h(px(0.))
                    .h(px(362.))
                    .overflow_y_scroll()
                    .pr(px(4.))
                    .child(fields),
            )
            .when_some(self.settings_message.as_ref(), |panel, (message, error)| {
                panel.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(if *error { theme.danger } else { theme.muted }))
                        .child(message.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(rgb(theme.line))
                    .child(self.action_control(
                        "settings-cancel",
                        "Cancel",
                        Command::CloseDialog,
                        false,
                        true,
                        cx,
                    ))
                    .child(theme::primary_button(
                        theme,
                        "settings-save",
                        "Save",
                        !self.busy,
                        cx.listener(|app, _, window, cx| {
                            app.command(Command::SaveSettings, window, cx)
                        }),
                    )),
            )
    }

    fn sharepoint_settings(&self, cx: &Context<Self>) -> Div {
        let theme = self.theme;
        let connected = self
            .graph_account
            .as_ref()
            .is_some_and(|account| !account.is_empty());
        let list_label = |query: &serde_json::Value| {
            Some((
                query.get("id")?.as_str()?.to_owned(),
                query.get("name")?.as_str()?.to_owned(),
            ))
        };
        let settings = self.ui_settings();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                self.property_row(
                    "Save to",
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            self.action_control(
                                "save-to-onedrive",
                                "OneDrive",
                                Command::UseOneDrive,
                                !self.sharepoint_mode,
                                true,
                                cx,
                            )
                            .h(px(28.)),
                        )
                        .child(
                            self.action_control(
                                "save-to-sharepoint",
                                "SharePoint",
                                Command::UseSharePoint,
                                self.sharepoint_mode,
                                true,
                                cx,
                            )
                            .h(px(28.)),
                        ),
                ),
            )
            .when(self.sharepoint_mode, |section| {
                section
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.settings_field(
                                Field::SharePointQuery,
                                "SharePoint site",
                                cx,
                            )))
                            .child(
                                self.action_control(
                                    "find-sites",
                                    "Find",
                                    Command::FindSharePointSites,
                                    false,
                                    connected && !self.busy,
                                    cx,
                                )
                                .h(px(30.)),
                            ),
                    )
                    .children(
                        self.sharepoint_sites
                            .iter()
                            .filter_map(list_label)
                            .enumerate()
                            .map(|(index, (id, name))| {
                                let selected = self.sharepoint_site.as_deref() == Some(id.as_str());
                                self.menu_item(
                                    ("share-site", index),
                                    name,
                                    None,
                                    Command::ChooseSharePointSite(id),
                                    !self.busy,
                                    false,
                                    cx,
                                )
                                .when(selected, |item| item.text_color(rgb(theme.accent)))
                            }),
                    )
                    .children(
                        self.sharepoint_drives
                            .iter()
                            .filter_map(list_label)
                            .enumerate()
                            .map(|(index, (id, name))| {
                                let selected = settings.extra.get("graph_drive_id") == Some(&id);
                                self.menu_item(
                                    ("share-drive", index),
                                    name.clone(),
                                    None,
                                    Command::ChooseSharePointDrive(id, name),
                                    !self.busy,
                                    false,
                                    cx,
                                )
                                .when(selected, |item| item.text_color(rgb(theme.accent)))
                            }),
                    )
                    .when_some(settings.extra.get("graph_drive_label"), |section, name| {
                        section
                            .child(self.property_row("Document library", div().child(name.clone())))
                    })
            })
    }

    fn quick_bar(&self, cx: &Context<Self>) -> AnyElement {
        let Some(path) = &self.quick_actions else {
            return div().into_any_element();
        };
        if self.path() != Some(path.as_path()) || self.busy || self.dialog.is_some() {
            return div().into_any_element();
        }
        let theme = self.theme;
        div()
            .absolute()
            .bottom(px(208.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                theme::menu_panel(theme)
                    .flex_row()
                    .items_center()
                    .gap(px(2.))
                    .occlude()
                    .children(
                        [
                            ("Edit", "rect", Command::DismissQuick),
                            ("Copy", "save", Command::Copy),
                            ("Save as…", "save", Command::SaveAs),
                            ("Share", "share", Command::Share),
                            ("Trash", "delete", Command::Trash),
                        ]
                        .into_iter()
                        .map(|(label, glyph, command)| {
                            self.menu_item(
                                label,
                                label,
                                Some(glyph),
                                command,
                                true,
                                label == "Trash",
                                cx,
                            )
                        }),
                    ),
            )
            .into_any_element()
    }

    fn overlays(&self, cx: &Context<Self>) -> AnyElement {
        let theme = self.theme;
        if let Some(input) = self.input.as_ref().filter(|input| {
            input.field != Field::Annotation
                && (!matches!(self.dialog, Some(Dialog::Settings(_)))
                    || crate::app::is_number_field(input.field))
        }) {
            let value = if input.field.secret() {
                "•".repeat(input.value.chars().count())
            } else {
                input.value.clone()
            };
            return overlay_shell()
                .child(
                    dialog_card(theme, 440.)
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(16.))
                                .child(input.title),
                        )
                        .child(
                            div()
                                .min_h(px(36.))
                                .flex()
                                .items_center()
                                .px_2()
                                .py_2()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme.accent))
                                .bg(rgb(theme.paper))
                                .child(
                                    div()
                                        .when(input.replace, |label| {
                                            label.bg(rgb(theme.muted_surface))
                                        })
                                        .child(value),
                                )
                                .when(!input.replace, |field| {
                                    field.child(div().w(px(1.)).h(px(14.)).bg(rgb(theme.accent)))
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    theme::control(
                                        theme,
                                        "input-cancel",
                                        "Cancel",
                                        false,
                                        true,
                                        cx.listener(|app, _, _, cx| {
                                            app.input = None;
                                            cx.notify();
                                        }),
                                    )
                                    .h(px(32.)),
                                )
                                .child(
                                    theme::control(
                                        theme,
                                        "input-save",
                                        "Apply",
                                        true,
                                        true,
                                        cx.listener(|app, _, window, cx| {
                                            app.submit_input(window, cx)
                                        }),
                                    )
                                    .h(px(32.)),
                                ),
                        ),
                )
                .into_any_element();
        }
        match self.dialog {
            None => div().into_any_element(),
            Some(Dialog::Capture) => overlay_shell()
                .child(
                    dialog_card(theme, 430.)
                        .child(self.capture_dialog(cx))
                        .child(div().flex().justify_end().child(self.action_control(
                            "capture-close",
                            "Cancel",
                            Command::CloseDialog,
                            false,
                            true,
                            cx,
                        ))),
                )
                .into_any_element(),
            Some(Dialog::Settings(tab)) => overlay_shell()
                .child(dialog_card(theme, 620.).id("settings-dialog").role(Role::Dialog).aria_label("Settings").tab_group().child(self.settings_dialog(tab, cx)))
                .into_any_element(),
            Some(Dialog::CapturePermission) => overlay_shell().child(dialog_card(theme, 520.)
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD)
                    .child("Screen Recording permission required"))
                .child(div().text_color(rgb(theme.muted))
                    .child("Allow WonderShot in Privacy & Security to capture or record your screen."))
                .when_some(self.status.as_ref(), |panel, (message, _)| {
                    panel.child(div().text_color(rgb(theme.danger)).child(message.clone()))
                })
                .child(div().flex().gap_2().children([
                    ("capture-permission-request", "Request Permission", Command::RequestCapturePermission),
                    ("capture-permission-settings", "Open Settings", Command::OpenCapturePermissionSettings),
                    ("capture-permission-retry", "Try Again", Command::RefreshCapturePermission),
                    ("capture-permission-cancel", "Cancel", Command::CloseDialog),
                ].into_iter().map(|(id, label, command)| self.action_control(id, label, command, false, true, cx)))))
                .into_any_element(),
        }
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div()
            .id("wondershot")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme.canvas))
            .text_color(rgb(theme.ink))
            .font_family("Inter")
            .text_size(px(13.))
            .on_key_down(cx.listener(Self::key_down))
            .on_drop(cx.listener(Self::drop_files))
            .when(cfg!(target_os = "linux"), |root| {
                root.child(theme::window_titlebar(
                    theme,
                    Box::new(cx.listener(|app, _, window, cx| {
                        app.command(Command::CloseWindow, window, cx)
                    })),
                ))
            })
            .child(self.toolbar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .child(self.canvas(cx))
                            .child(self.video_controls(cx)),
                    )
                    .child(self.sidebar(cx)),
            )
            .child(self.statusbar(window, cx))
            .child(self.filmstrip(cx))
            .child(self.quick_bar(cx))
            .child(self.menu(window, cx))
            .child(self.overlays(cx))
    }
}

struct FileDragPreview(String, Theme);

struct ToolTip(SharedString, Theme);

impl Render for ToolTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        theme::menu_panel(self.1)
            .min_w(px(0.))
            .px_2()
            .py_1()
            .text_size(px(12.))
            .text_color(rgb(self.1.ink))
            .child(self.0.clone())
    }
}

fn tool_tip(label: &'static str, command: &Command) -> SharedString {
    let modifier = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };
    let shortcut = match command {
        Command::Capture(CaptureTarget::Region) => Some(format!("{modifier}Shift+S")),
        Command::Import => Some(format!("{modifier}O")),
        Command::Settings => Some(format!("{modifier},")),
        Command::Undo => Some(format!("{modifier}Z")),
        Command::Redo => Some(format!("{modifier}Shift+Z")),
        Command::Tool(tool) => Some(crate::app::tool_shortcut(*tool).into()),
        _ => None,
    };
    shortcut.map_or_else(
        || label.into(),
        |shortcut| format!("{label} ({shortcut})").into(),
    )
}

impl Render for FileDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(self.1.line_strong))
            .bg(rgb(self.1.paper))
            .text_color(rgb(self.1.ink))
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

fn overlay_shell() -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(rgba(0x08090b85))
        .flex()
        .items_center()
        .justify_center()
}

fn dialog_card(theme: Theme, width: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .w(px(width))
        .max_w_full()
        .max_h_full()
        .p(px(20.))
        .rounded(px(12.))
        .bg(rgb(theme.overlay))
        .border_1()
        .border_color(rgb(theme.line_strong))
        .shadow_xl()
}

fn outline(window: &mut Window, bounds: Bounds<Pixels>, color: Rgba, width: f32) {
    window.paint_quad(quad(
        bounds,
        Corners::default(),
        transparent_black(),
        px(width),
        color,
        BorderStyle::Solid,
    ));
}

fn date_labels(ms: u64) -> (String, String) {
    let Some(stamp) = DateTime::<Utc>::from_timestamp_millis(ms as i64) else {
        return (String::new(), String::new());
    };
    let local = stamp.with_timezone(&Local);
    let today = Local::now().date_naive();
    let day = local.date_naive();
    let date = if day == today {
        "Today".into()
    } else if today.pred_opt() == Some(day) {
        "Yesterday".into()
    } else {
        local.format("%-m/%-d").to_string()
    };
    (date, local.format("%-I:%M %p").to_string())
}

fn format_time(seconds: f64) -> String {
    let seconds = seconds.max(0.).floor() as u64;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}
