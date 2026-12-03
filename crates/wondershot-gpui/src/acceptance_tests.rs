//! Native acceptance tests. These exercise the production controller and pointer
//! handlers in GPUI's test platform, not the retired Svelte interface.
use super::{Active, Command, Editor, Gallery};
use crate::{
    desktop,
    document::{Document, EditStyle, Tool},
    interaction::Handle,
    media,
};
use gpui::{
    Context, Entity, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Window, point, px, size,
};
use gpui::{TestAppContext, VisualTestContext};
use image::{Rgba, RgbaImage};
use std::{sync::Arc, time::Duration};
use wondershot_core::{cli::CliAction, settings::Settings};

fn fixture(
    cx: &mut TestAppContext,
) -> (tempfile::TempDir, Entity<Gallery>, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.png");
    RgbaImage::from_fn(800, 500, |x, y| {
        let value = if (x / 3 + y / 3) % 2 == 0 { 0 } else { 255 };
        Rgba([value, value, value, 255])
    })
    .save(&path)
    .unwrap();
    let settings_path = dir.path().join("wondershot.conf");
    let settings = Settings {
        library_dir: dir.path().to_string_lossy().into_owned(),
        ..Settings::default()
    };
    let desktop = desktop::DesktopIntegration::for_test(&settings_path);
    let (_, actions) = std::sync::mpsc::channel();
    let (entity, cx) = cx.add_window_view(|window, cx| {
        Gallery::new(
            settings,
            settings_path,
            CliAction::Launch,
            desktop,
            actions,
            window,
            cx,
        )
    });
    with(&entity, cx, |app, window, cx| {
        app.integrations = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
        app.install(
            Active::Image(Box::new(Editor::open(path).unwrap())),
            window,
            cx,
        );
        cx.notify();
    });
    cx.run_until_parked();
    (dir, entity, cx)
}

fn with<R>(
    entity: &Entity<Gallery>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&mut Gallery, &mut Window, &mut Context<Gallery>) -> R,
) -> R {
    cx.update(|window, cx| entity.update(cx, |app, cx| f(app, window, cx)))
}

fn pointer(entity: &Entity<Gallery>, cx: &mut VisualTestContext, phase: &str, p: [f32; 2]) {
    let position = with(entity, cx, |app, _, _| {
        app.fit
            .unwrap()
            .screen_point([f64::from(p[0]), f64::from(p[1])])
    });
    with(entity, cx, |app, window, cx| match phase {
        "down" => app.mouse_down(
            &MouseDownEvent {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            },
            window,
            cx,
        ),
        "move" => app.mouse_move(
            &MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            },
            window,
            cx,
        ),
        "up" => app.mouse_up(
            &MouseUpEvent {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
            },
            window,
            cx,
        ),
        _ => panic!("unknown pointer phase"),
    });
}

fn annotate(entity: &Entity<Gallery>, cx: &mut VisualTestContext, tool: Tool) {
    with(entity, cx, |app, window, cx| {
        app.command(Command::Tool(tool), window, cx)
    });
    pointer(entity, cx, "down", [100., 100.]);
    for p in [[100.1, 100.2], [150., 130.], [240., 200.]] {
        pointer(entity, cx, "move", p);
    }
    pointer(entity, cx, "up", [240., 200.]);
    cx.run_until_parked();
}

#[gpui::test]
fn native_corner_drag_works_with_drawing_tool_active_and_previews_before_release(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    annotate(&entity, cx, Tool::Blur);
    let original = std::fs::read(dir.path().join("capture.png")).unwrap();
    let bounds = with(&entity, cx, |app, _, _| {
        app.editor()
            .unwrap()
            .document
            .as_ref()
            .unwrap()
            .selection_bounds()
            .unwrap()
    });
    pointer(
        &entity,
        cx,
        "down",
        [
            (bounds[0] + bounds[2]) as f32,
            (bounds[1] + bounds[3]) as f32,
        ],
    );
    pointer(&entity, cx, "move", [300., 250.]);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.tool, Tool::Blur);
        assert_eq!(app.selection_drag_bounds, Some([100., 100., 200., 150.]));
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .items()
                .len(),
            1
        );
    });
    with(&entity, cx, |app, _, _| {
        let doc = app.editor().unwrap().document.as_ref().unwrap();
        let expected = doc
            .selection_drag_preview()
            .unwrap()
            .render_edit(crate::document::SelectionEdit::Resize([
                100., 100., 200., 150.,
            ]))
            .unwrap()
            .0;
        assert_eq!(
            app.editor().unwrap().preview.as_bytes(0),
            media::preview(expected).as_bytes(0)
        );
    });
    assert_eq!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        original
    );
    pointer(&entity, cx, "up", [300., 250.]);
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .selection_bounds(),
            Some([100., 100., 200., 150.])
        );
        app.command(Command::Undo, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        original
    );
}

#[gpui::test]
fn native_handle_hover_and_escape_cancel_the_live_transform(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    annotate(&entity, cx, Tool::Blur);
    pointer(&entity, cx, "move", [240., 200.]);
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.hover_handle, Some(Handle::Corner(3)))
    });
    let original = std::fs::read(dir.path().join("capture.png")).unwrap();
    pointer(&entity, cx, "down", [240., 200.]);
    pointer(&entity, cx, "move", [300., 250.]);
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.key_down(
            &KeyDownEvent {
                keystroke: Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            },
            window,
            cx,
        )
    });
    pointer(&entity, cx, "up", [300., 250.]);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!(app.drag.is_none());
        assert!(app.selection_drag_bounds.is_none());
    });
    assert_eq!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        original
    );
}

#[gpui::test]
fn native_every_image_tool_creates_real_saved_pixels_and_undo_redo(cx: &mut TestAppContext) {
    let (_dir, entity, cx) = fixture(cx);
    for tool in [
        Tool::Arrow,
        Tool::Line,
        Tool::Box,
        Tool::Ellipse,
        Tool::Pen,
        Tool::Highlight,
        Tool::Step,
        Tool::Pixelate,
        Tool::Blur,
    ] {
        with(&entity, cx, |app, window, cx| {
            let path = app.path().unwrap().to_owned();
            let base = RgbaImage::from_fn(800, 500, |x, y| {
                Rgba([if (x / 3 + y / 3) % 2 == 0 { 0 } else { 255 }; 4])
            });
            app.install(
                Active::Image(Box::new(Editor {
                    document: Some(Document::from_image(path.clone(), base.clone())),
                    path,
                    preview: media::preview(base),
                    dims: (800, 500),
                    can_undo: false,
                    can_redo: false,
                    save_error: false,
                    disk_revision: None,
                })),
                window,
                cx,
            );
        });
        annotate(&entity, cx, tool);
        with(&entity, cx, |app, window, cx| {
            assert_eq!(
                app.editor()
                    .unwrap()
                    .document
                    .as_ref()
                    .unwrap()
                    .items()
                    .len(),
                1,
                "{tool:?}"
            );
            app.command(Command::Undo, window, cx);
        });
        cx.run_until_parked();
        with(&entity, cx, |app, window, cx| {
            assert!(
                app.editor()
                    .unwrap()
                    .document
                    .as_ref()
                    .unwrap()
                    .items()
                    .is_empty(),
                "{tool:?}"
            );
            app.command(Command::Redo, window, cx);
        });
        cx.run_until_parked();
        with(&entity, cx, |app, _, _| {
            assert_eq!(
                app.editor()
                    .unwrap()
                    .document
                    .as_ref()
                    .unwrap()
                    .items()
                    .len(),
                1,
                "{tool:?}"
            )
        });
    }
}

#[gpui::test]
fn native_immediate_undo_is_queued_until_autosave_finishes(cx: &mut TestAppContext) {
    let (_dir, entity, cx) = fixture(cx);
    with(&entity, cx, |app, window, cx| {
        app.edit(window, cx, |doc| {
            doc.add_annotation(
                Tool::Blur,
                &[[100., 100.], [240., 200.]],
                &EditStyle::default(),
            )
            .map(|index| index.is_some())
        });
        assert!(app.busy);
        app.command(Command::Undo, window, cx);
        assert_eq!(app.deferred.len(), 1);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!(!app.busy);
        assert!(app.deferred.is_empty());
        assert!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .items()
                .is_empty()
        );
    });
}

#[gpui::test]
fn native_toolbar_buttons_dispatch_their_tools_and_overflow_retains_controls(
    cx: &mut TestAppContext,
) {
    let (_dir, entity, cx) = fixture(cx);
    cx.simulate_resize(size(px(2400.), px(1000.)));
    cx.run_until_parked();
    for (label, tool) in [
        ("Select", Tool::Select),
        ("Arrow", Tool::Arrow),
        ("Line", Tool::Line),
        ("Box", Tool::Box),
        ("Ellipse", Tool::Ellipse),
        ("Pen", Tool::Pen),
        ("Highlight", Tool::Highlight),
        ("Text", Tool::Text),
        ("Step", Tool::Step),
        ("Pixelate", Tool::Pixelate),
        ("Blur", Tool::Blur),
        ("Crop", Tool::Crop),
        ("Cut |", Tool::CutoutVertical),
        ("Cut —", Tool::CutoutHorizontal),
    ] {
        let bounds = cx
            .debug_bounds(label)
            .unwrap_or_else(|| panic!("Missing visible {label} button"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
        with(&entity, cx, |app, _, _| {
            assert_eq!(app.tool, tool, "{label}")
        });
    }
    cx.simulate_resize(size(px(850.), px(750.)));
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        let overflow = app.overflow_tools(window);
        assert!(overflow.iter().any(|button| button.label == "Cut —"));
        app.command(Command::More, window, cx);
        assert!(matches!(app.menu, Some(super::Menu::Toolbar(_))));
    });
}

#[gpui::test]
fn native_property_changes_preserve_imported_color_fill_and_text_style(cx: &mut TestAppContext) {
    let (_dir, entity, cx) = fixture(cx);
    with(&entity, cx, |app, _, _| {
        let document = app.editor_mut().unwrap().document.as_mut().unwrap();
        document
            .add_annotation(
                Tool::Box,
                &[[100., 100.], [240., 200.]],
                &EditStyle {
                    color: "#0066ffff".into(),
                    fill: Some("#00aa00ff".into()),
                    width: 7,
                    ..EditStyle::default()
                },
            )
            .unwrap();
    });
    pointer(&entity, cx, "down", [150., 100.]);
    pointer(&entity, cx, "up", [150., 100.]);
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Nudge(super::Number::Stroke, 1), window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        let wondershot_core::editor::Item::Rect {
            color, fill, width, ..
        } = &app.editor().unwrap().document.as_ref().unwrap().items()[0]
        else {
            panic!()
        };
        assert_eq!(color, "#0066ffff");
        assert_eq!(fill.as_deref(), Some("#00aa00ff"));
        assert_eq!(*width, 8);
    });
}

#[gpui::test]
fn native_rotation_and_endpoints_preview_without_jumping_or_extra_history(cx: &mut TestAppContext) {
    let (_dir, entity, cx) = fixture(cx);
    annotate(&entity, cx, Tool::Box);
    let initial = with(&entity, cx, |app, _, _| {
        app.editor()
            .unwrap()
            .document
            .as_ref()
            .unwrap()
            .selection_bounds()
            .unwrap()
    });
    let center = [initial[0] + initial[2] / 2., initial[1] + initial[3] / 2.];
    let scale = with(&entity, cx, |app, _, _| app.fit.unwrap().scale);
    pointer(
        &entity,
        cx,
        "down",
        [
            center[0] as f32,
            (initial[1] - 24. / f64::from(scale)) as f32,
        ],
    );
    pointer(
        &entity,
        cx,
        "move",
        [(center[0] + 100.) as f32, center[1] as f32],
    );
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        let bounds = app.selection_drag_bounds.unwrap();
        assert!((bounds[0] + bounds[2] / 2. - center[0]).abs() < 0.01);
        assert!((bounds[1] + bounds[3] / 2. - center[1]).abs() < 0.01);
    });
    pointer(
        &entity,
        cx,
        "up",
        [(center[0] + 100.) as f32, center[1] as f32],
    );
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Undo, window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .selection_bounds(),
            Some(initial)
        )
    });
    // A fresh line must expose two endpoint grips, not a box transformer.
    with(&entity, cx, |app, _, _| {
        let doc = app.editor_mut().unwrap().document.as_mut().unwrap();
        doc.delete_selection();
        doc.add_annotation(
            Tool::Line,
            &[[300., 100.], [500., 200.]],
            &EditStyle::default(),
        )
        .unwrap();
    });
    pointer(&entity, cx, "down", [500., 200.]);
    pointer(&entity, cx, "move", [550., 250.]);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!(matches!(
            app.selection_drag_controls,
            Some(crate::document::SelectionControls::Endpoints([
                [300., 100.],
                [550., 250.]
            ]))
        ))
    });
    pointer(&entity, cx, "up", [550., 250.]);
    cx.run_until_parked();
}

#[gpui::test]
fn native_settings_tabs_save_cancel_and_every_platform_toggle(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let original = with(&entity, cx, |app, _, _| app.settings.clone());
    for tab in [
        super::SettingsTab::General,
        super::SettingsTab::Capture,
        super::SettingsTab::Recording,
        super::SettingsTab::Output,
        super::SettingsTab::Sharing,
        super::SettingsTab::Ai,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::Settings, window, cx);
            app.command(Command::SettingsTab(tab), window, cx);
            assert_eq!(app.dialog, Some(super::Dialog::Settings(tab)));
        });
    }
    for setting in [
        super::Setting::Cursor,
        super::Setting::CopyAfterCapture,
        super::Setting::ShowAfterCapture,
        super::Setting::QuickActions,
        super::Setting::Mic,
        super::Setting::NoiseSuppression,
        super::Setting::CursorHalo,
        super::Setting::DarkTheme,
        super::Setting::PinOnTop,
        super::Setting::AutoShare,
        super::Setting::DefaultRounded,
        super::Setting::DefaultFade,
    ] {
        with(&entity, cx, |app, window, cx| {
            let before = app.setting(setting);
            app.command(Command::Toggle(setting), window, cx);
            assert_eq!(
                app.setting(setting),
                if Gallery::setting_supported(setting) {
                    !before
                } else {
                    before
                },
                "{setting:?}"
            );
        });
    }
    with(&entity, cx, |app, window, cx| {
        app.command(Command::CloseDialog, window, cx);
        assert_eq!(app.settings.capture_cursor, original.capture_cursor);
        app.command(Command::Settings, window, cx);
        app.command(Command::Toggle(super::Setting::Cursor), window, cx);
        app.command(Command::SaveSettings, window, cx);
        assert_eq!(app.settings.capture_cursor, !original.capture_cursor);
    });
    let saved = Settings::from_conf_str(
        &std::fs::read_to_string(dir.path().join("wondershot.conf")).unwrap(),
    );
    assert_eq!(saved.capture_cursor, !original.capture_cursor);
}

#[gpui::test]
fn native_same_path_replacement_refreshes_canvas_and_gallery(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let path = dir.path().join("capture.png");
    RgbaImage::from_pixel(320, 240, Rgba([0, 255, 0, 255]))
        .save(&path)
        .unwrap();
    with(&entity, cx, |app, window, cx| app.reload(window, cx));
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.editor().unwrap().dims, (320, 240));
        assert_eq!(app.path(), Some(path.as_path()));
        assert!(
            app.entries
                .iter()
                .any(|entry| entry.capture.path == path && entry.thumbnail.is_some())
        );
    });
}

#[gpui::test]
fn native_immediate_copy_waits_for_saved_pixels_and_failed_save_blocks_batch(
    cx: &mut TestAppContext,
) {
    let (_dir, entity, cx) = fixture(cx);
    let copied = Arc::new(std::sync::Mutex::new(Vec::new()));
    let output = copied.clone();
    with(&entity, cx, |app, window, cx| {
        app.clipboard_sink = Arc::new(move |paths, _| {
            output
                .lock()
                .unwrap()
                .push(std::fs::read(&paths[0]).unwrap());
            Ok(None)
        });
        app.edit(window, cx, |doc| {
            doc.add_annotation(
                Tool::Blur,
                &[[100., 100.], [240., 200.]],
                &EditStyle::default(),
            )
            .map(|item| item.is_some())
        });
        app.command(Command::Copy, window, cx);
        assert_eq!(app.deferred.len(), 1);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(
            *copied.lock().unwrap(),
            vec![std::fs::read(app.path().unwrap()).unwrap()]
        );
        app.editor_mut().unwrap().save_error = true;
        app.command(Command::Copy, window, cx);
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(message, error)| *error && message.contains("Save"))
        );
    });
    assert_eq!(copied.lock().unwrap().len(), 1);
}

fn make_video(path: &std::path::Path) {
    let ffmpeg = wondershot_core::ffmpeg::find_ffmpeg().unwrap();
    let output = std::process::Command::new(ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=8:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[gpui::test]
fn native_batch_copy_renders_every_video_redaction_and_preserves_audio(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let mut sources = Vec::new();
    for index in 0..2 {
        let source = dir.path().join(format!("video-{index}.mp4"));
        make_video(&source);
        crate::video::VideoDraft {
            blur: 20,
            redactions: vec![crate::video::VideoRedaction {
                x: 20,
                y: 20,
                w: 100,
                h: 80,
                start: 0.,
                end: 1.,
                blur: Some(20),
            }],
        }
        .save(&source)
        .unwrap();
        sources.push(source);
    }
    let copied = Arc::new(std::sync::Mutex::new(Vec::new()));
    let result = copied.clone();
    with(&entity, cx, |app, window, cx| {
        app.clipboard_sink = Arc::new(move |paths, image| {
            assert!(!image);
            result.lock().unwrap().extend_from_slice(paths);
            Ok(None)
        });
        app.reload(window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.selected = sources.iter().cloned().collect();
        app.command(Command::Copy, window, cx);
    });
    cx.run_until_parked();
    let outputs = copied.lock().unwrap();
    assert_eq!(
        outputs.len(),
        2,
        "{:?}",
        with(&entity, cx, |app, _, _| app.status.clone())
    );
    for (source, output) in sources.iter().zip(outputs.iter()) {
        assert!(!sources.contains(output));
        let original = crate::video::VideoSession::open(source)
            .unwrap()
            .decode_frame_at(0.25)
            .unwrap()
            .image;
        let rendered = crate::video::VideoSession::open(output).unwrap();
        assert!(rendered.metadata().has_audio);
        let image = rendered.decode_frame_at(0.25).unwrap().image;
        assert_ne!(image.get_pixel(50, 50), original.get_pixel(50, 50));
    }
}

#[gpui::test]
fn native_video_play_seek_range_blur_layers_and_gif_options(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("video.mp4");
    make_video(&source);
    with(&entity, cx, |app, window, cx| {
        app.open(source.clone(), window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Play, window, cx);
        assert!(app.video().unwrap().playing);
        app.command(Command::Play, window, cx);
        assert!(!app.video().unwrap().playing);
        app.command(Command::Seek(0.25), window, cx);
        assert!((app.video().unwrap().position - 0.25).abs() < 0.01);
        app.command(Command::Range, window, cx);
        assert!(app.video().unwrap().range.is_some());
        app.command(
            Command::AdjustTrim(super::TimelineEdge::Start, 0.1),
            window,
            cx,
        );
        app.command(
            Command::AdjustTrim(super::TimelineEdge::End, 0.8),
            window,
            cx,
        );
        assert_eq!(app.video().unwrap().range, Some((0.1, 0.8)));
        app.command(Command::VideoBlur, window, cx);
        assert!(app.video().unwrap().draw_blur);
    });
    cx.run_until_parked();
    pointer(&entity, cx, "down", [20., 20.]);
    pointer(&entity, cx, "move", [100., 90.]);
    pointer(&entity, cx, "up", [100., 90.]);
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.video().unwrap().draft.current().redactions.len(), 1);
        app.command(Command::SelectBlur(0), window, cx);
        app.command(
            Command::Nudge(super::Number::VideoBlurStrength, 1),
            window,
            cx,
        );
        app.command(Command::Undo, window, cx);
        app.command(Command::Redo, window, cx);
        app.command(Command::Gif, window, cx);
        assert!(app.video().unwrap().gif.is_some());
        app.command(Command::GifRange, window, cx);
        assert!(app.video().unwrap().gif.as_ref().unwrap().use_range);
        app.command(Command::Nudge(super::Number::ExportGifFps, 1), window, cx);
        app.command(
            Command::Nudge(super::Number::ExportGifWidth, 10),
            window,
            cx,
        );
        app.command(Command::SelectBlur(0), window, cx);
        app.command(Command::DeleteBlur, window, cx);
        assert!(app.video().unwrap().draft.current().redactions.is_empty());
        app.command(Command::Undo, window, cx);
        assert_eq!(app.video().unwrap().draft.current().redactions.len(), 1);
        app.command(Command::ClearBlur, window, cx);
        assert!(app.video().unwrap().draft.current().redactions.is_empty());
    });
    cx.run_until_parked();
    assert!(
        crate::video::VideoDraft::load(&source)
            .unwrap()
            .unwrap()
            .redactions
            .is_empty()
    );
}

#[gpui::test]
fn native_save_as_import_and_folder_pickers_handle_accept_and_cancel(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    annotate(&entity, cx, Tool::Blur);
    let original = std::fs::read(dir.path().join("capture.png")).unwrap();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::SaveAs, window, cx)
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    let destination = dir.path().join("export.png");
    with(&entity, cx, |app, window, cx| {
        app.command(Command::SaveAs, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();
    assert_eq!(std::fs::read(destination).unwrap(), original);
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Import, window, cx)
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.multiple);
        None
    });
    cx.run_until_parked();
    let imports = tempfile::tempdir().unwrap();
    let input = imports.path().join("incoming.png");
    RgbaImage::from_pixel(300, 200, Rgba([255, 0, 0, 255]))
        .save(&input)
        .unwrap();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Import, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_path_prompt_response(|_| Some(vec![input.clone()]));
    cx.run_until_parked();
    assert!(input.exists());
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.editor().unwrap().dims, (300, 200))
    });
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Settings, window, cx);
        app.command(Command::LibraryFolder, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files);
        None
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::AddLibraryFolder, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_path_prompt_response(|_| Some(vec![imports.path().to_owned()]));
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.ui_settings().extra_dirs.len(), 1);
        app.command(Command::RemoveLibraryFolder(0), window, cx);
        assert!(app.ui_settings().extra_dirs.is_empty());
        app.command(Command::CloseDialog, window, cx);
    });
}

#[gpui::test]
fn native_effects_crop_cuts_and_zoom_commands_change_output_and_restore_with_undo(
    cx: &mut TestAppContext,
) {
    let (_dir, entity, cx) = fixture(cx);
    for command in [Command::Rounded, Command::Fade] {
        let before = with(&entity, cx, |app, _, _| {
            std::fs::read(app.path().unwrap()).unwrap()
        });
        with(&entity, cx, |app, window, cx| {
            app.command(command.clone(), window, cx)
        });
        cx.run_until_parked();
        with(&entity, cx, |app, window, cx| {
            assert_ne!(std::fs::read(app.path().unwrap()).unwrap(), before);
            app.command(Command::Undo, window, cx);
        });
        cx.run_until_parked();
        with(&entity, cx, |app, _, _| {
            assert_eq!(std::fs::read(app.path().unwrap()).unwrap(), before)
        });
    }
    for (tool, dims) in [
        (Tool::Crop, (140, 100)),
        (Tool::CutoutVertical, (660, 500)),
        (Tool::CutoutHorizontal, (800, 400)),
    ] {
        annotate(&entity, cx, tool);
        with(&entity, cx, |app, window, cx| {
            assert_eq!(app.editor().unwrap().dims, dims, "{tool:?}");
            app.command(Command::Undo, window, cx);
        });
        cx.run_until_parked();
        with(&entity, cx, |app, _, _| {
            assert_eq!(app.editor().unwrap().dims, (800, 500))
        });
    }
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Actual, window, cx);
        assert_eq!(app.zoom, Some(1.));
        app.command(Command::ZoomIn, window, cx);
        assert!(app.zoom.unwrap() > 0.);
        app.command(Command::ZoomOut, window, cx);
        assert!(app.zoom.unwrap() > 0.);
        app.command(Command::Fit, window, cx);
        assert!(app.zoom.is_none());
        assert_eq!(app.pan, point(px(0.), px(0.)));
    });
}

#[gpui::test]
fn native_gallery_click_multiselect_ranges_keyboard_and_pin_persist(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    for index in 0..3 {
        RgbaImage::from_pixel(100 + index, 100, Rgba([index as u8, 0, 0, 255]))
            .save(dir.path().join(format!("extra-{index}.png")))
            .unwrap();
    }
    with(&entity, cx, |app, window, cx| app.reload(window, cx));
    cx.run_until_parked();
    let paths = with(&entity, cx, |app, _, _| {
        app.entries
            .iter()
            .map(|entry| entry.capture.path.clone())
            .collect::<Vec<_>>()
    });
    with(&entity, cx, |app, window, cx| {
        app.select_entry(paths[0].clone(), Modifiers::default(), window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.path(), Some(paths[0].as_path()));
        app.select_entry(
            paths[1].clone(),
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
            window,
            cx,
        );
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.selected.len(), 2);
        assert_eq!(app.path(), Some(paths[1].as_path()));
        app.select_entry(
            paths[3].clone(),
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            window,
            cx,
        );
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.selected.len(), 3);
        app.command(Command::Pin, window, cx);
        assert!(app.pins.contains(&paths[3]));
    });
    cx.run_until_parked();
    assert!(media::read_pins(&dir.path().join("wondershot.conf")).contains(&paths[3]));
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Pin, window, cx)
    });
    cx.run_until_parked();
    assert!(media::read_pins(&dir.path().join("wondershot.conf")).is_empty());
}

#[gpui::test]
fn native_all_numeric_controls_clamp_and_reject_invalid_input(cx: &mut TestAppContext) {
    let (_dir, entity, cx) = fixture(cx);
    for (number, min, max) in [
        (super::Number::Stroke, 1, 64),
        (super::Number::CornerRadius, 2, 64),
        (super::Number::FadeHeight, 8, 512),
        (super::Number::GifFps, 1, 30),
        (super::Number::GifWidth, 64, 1920),
        (super::Number::TextSize, 6, 96),
        (super::Number::CaptureDelay, 0, 10),
        (super::Number::Countdown, 0, 10),
        (super::Number::QuickTimeout, 2, 60),
        (super::Number::DefaultStroke, 1, 32),
        (super::Number::DefaultTextSize, 6, 96),
        (super::Number::DefaultCornerRadius, 2, 64),
        (super::Number::DefaultFadeHeight, 8, 512),
        (super::Number::DefaultVideoBlurStrength, 1, 60),
    ] {
        for (input, expected) in [(-1000, min), (10000, max)] {
            with(&entity, cx, |app, window, cx| {
                app.set_number(number, input, window, cx)
            });
            cx.run_until_parked();
            with(&entity, cx, |app, _, _| {
                assert_eq!(app.value(number), expected, "{number:?}")
            });
        }
        with(&entity, cx, |app, window, cx| {
            let before = app.value(number);
            app.command(Command::EditNumber(number), window, cx);
            app.input.as_mut().unwrap().value = "invalid".into();
            app.submit_input(window, cx);
            assert_eq!(app.value(number), before);
            assert!(app.status.as_ref().is_some_and(|(_, error)| *error));
        });
    }
}

struct FakeCapture {
    allowed: std::sync::atomic::AtomicBool,
    captures: std::sync::Mutex<Vec<crate::capture::CaptureRequest>>,
    recordings: std::sync::Mutex<Vec<crate::capture::RecordingRequest>>,
    selection:
        std::sync::Mutex<Result<Option<crate::capture::ScreenRect>, crate::capture::CaptureError>>,
    start: std::sync::Mutex<Result<crate::capture::RecordingStart, crate::capture::CaptureError>>,
    calls: std::sync::Mutex<Vec<&'static str>>,
    result: std::sync::Mutex<Result<crate::capture::CaptureResult, crate::capture::CaptureError>>,
}
impl FakeCapture {
    fn new(path: std::path::PathBuf) -> Self {
        Self {
            allowed: std::sync::atomic::AtomicBool::new(true),
            captures: Default::default(),
            recordings: Default::default(),
            selection: std::sync::Mutex::new(Ok(Some(crate::capture::ScreenRect {
                x: 10,
                y: 20,
                width: 160,
                height: 120,
            }))),
            start: std::sync::Mutex::new(Ok(crate::capture::RecordingStart::Started)),
            calls: Default::default(),
            result: std::sync::Mutex::new(Ok(crate::capture::CaptureResult::Captured {
                path,
                backend: "acceptance",
            })),
        }
    }
}
impl crate::capture::CaptureBackend for FakeCapture {
    fn subscribe(&self) -> std::sync::mpsc::Receiver<crate::capture::CaptureEvent> {
        std::sync::mpsc::channel().1
    }
    fn capture(
        &self,
        request: crate::capture::CaptureRequest,
    ) -> Result<crate::capture::CaptureResult, crate::capture::CaptureError> {
        self.captures.lock().unwrap().push(request);
        self.result.lock().unwrap().clone()
    }
    fn select_recording_rect(
        &self,
        target: crate::capture::RecordingTarget,
        _: bool,
    ) -> Result<Option<crate::capture::ScreenRect>, crate::capture::CaptureError> {
        self.calls.lock().unwrap().push("select");
        if target == crate::capture::RecordingTarget::Screen {
            Ok(None)
        } else {
            self.selection.lock().unwrap().clone()
        }
    }

    fn start_recording(
        &self,
        request: crate::capture::RecordingRequest,
    ) -> Result<crate::capture::RecordingStart, crate::capture::CaptureError> {
        self.recordings.lock().unwrap().push(request);
        self.start.lock().unwrap().clone()
    }
    fn pause_recording(&self) -> Result<(), crate::capture::CaptureError> {
        self.calls.lock().unwrap().push("pause");
        Ok(())
    }
    fn resume_recording(&self) -> Result<(), crate::capture::CaptureError> {
        self.calls.lock().unwrap().push("resume");
        Ok(())
    }
    fn stop_recording(&self) -> Result<(), crate::capture::CaptureError> {
        self.calls.lock().unwrap().push("stop");
        Ok(())
    }
    fn permission(&self) -> crate::capture::ScreenCapturePermission {
        crate::capture::ScreenCapturePermission {
            required: true,
            granted: self.allowed.load(std::sync::atomic::Ordering::SeqCst),
            can_request: true,
        }
    }
    fn request_permission(&self) -> crate::capture::ScreenCapturePermission {
        self.allowed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.calls.lock().unwrap().push("permission");
        self.permission()
    }
    fn open_permission_settings(&self) -> Result<(), crate::capture::CaptureError> {
        self.calls.lock().unwrap().push("permission-settings");
        Ok(())
    }
}

#[gpui::test]
fn native_capture_toolbar_hotkeys_targets_effects_and_permission_retry(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let backend = Arc::new(FakeCapture::new(dir.path().join("capture.png")));
    let copied = Arc::new(std::sync::Mutex::new(0));
    let count = copied.clone();
    with(&entity, cx, |app, window, cx| {
        app.capture = backend.clone();
        app.settings.copy_after_capture = true;
        app.settings.quick_bar_enabled = false;
        app.settings.capture_cursor = true;
        app.settings.capture_delay = 2;
        app.settings.effect_rounded = true;
        app.clipboard_sink = Arc::new(move |paths, image| {
            assert!(image);
            let pixels = image::open(&paths[0]).unwrap().into_rgba8();
            assert_eq!(pixels.get_pixel(0, 0).0[3], 0);
            *count.lock().unwrap() += 1;
            Ok(None)
        });
        app.command(Command::CaptureMenu, window, cx);
        assert_eq!(app.dialog, Some(super::Dialog::Capture));
    });
    for target in [
        crate::capture::CaptureTarget::Region,
        crate::capture::CaptureTarget::Window,
        crate::capture::CaptureTarget::Screen,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::Capture(target), window, cx)
        });
        cx.run_until_parked();
        let captures = backend.captures.lock().unwrap();
        let request = captures.last().unwrap();
        assert_eq!(request.target, target);
        assert!(request.capture_cursor);
        assert_eq!(request.delay, Duration::from_millis(2400));
    }
    assert_eq!(*copied.lock().unwrap(), 3);
    backend
        .allowed
        .store(false, std::sync::atomic::Ordering::SeqCst);
    with(&entity, cx, |app, window, cx| {
        app.launch_action(CliAction::Capture, window, cx);
        assert_eq!(app.dialog, Some(super::Dialog::CapturePermission));
        app.command(Command::RefreshCapturePermission, window, cx);
        assert!(app.status.as_ref().is_some_and(|(_, error)| *error));
        app.command(Command::OpenCapturePermissionSettings, window, cx);
        app.command(Command::RequestCapturePermission, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(backend.captures.lock().unwrap().len(), 4);
    *backend.result.lock().unwrap() = Ok(crate::capture::CaptureResult::Cancelled);
    with(&entity, cx, |app, window, cx| {
        app.launch_action(CliAction::Fullscreen, window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| assert!(!app.busy));
    *backend.result.lock().unwrap() = Err(crate::capture::CaptureError("capture failed".into()));
    with(&entity, cx, |app, window, cx| {
        app.command(
            Command::Capture(crate::capture::CaptureTarget::Screen),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.status, Some(("capture failed".into(), true)))
    });
}

#[gpui::test]
fn native_recording_targets_countdown_cancel_pause_resume_stop_and_events(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let backend = Arc::new(FakeCapture::new(dir.path().join("capture.png")));
    with(&entity, cx, |app, _, _| {
        app.capture = backend.clone();
        app.settings.record_countdown = 0;
        app.settings.mic_enabled = true;
        app.settings.mic_device = "Test mic".into();
        app.settings.capture_cursor = true;
    });
    for target in [
        crate::capture::RecordingTarget::Screen,
        crate::capture::RecordingTarget::Window,
        crate::capture::RecordingTarget::Region,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::Record(target), window, cx)
        });
        cx.run_until_parked();
        let requests = backend.recordings.lock().unwrap();
        let request = requests.last().unwrap();
        assert_eq!(request.target, target);
        assert!(request.microphone && request.capture_cursor);
        assert_eq!(request.microphone_device, "Test mic");
        if target != crate::capture::RecordingTarget::Screen {
            assert_eq!(request.rect.unwrap().width, 160);
        }
    }
    with(&entity, cx, |app, window, cx| {
        app.receive_capture_event(
            crate::capture::CaptureEvent::RecordingState(
                crate::capture::RecordingState::Recording { paused: false },
            ),
            window,
            cx,
        );
        app.command(Command::RecordPause, window, cx);
        app.receive_capture_event(
            crate::capture::CaptureEvent::RecordingState(
                crate::capture::RecordingState::Recording { paused: true },
            ),
            window,
            cx,
        );
        app.command(Command::RecordPause, window, cx);
        app.receive_capture_event(
            crate::capture::CaptureEvent::RecordingTick("01:23".into()),
            window,
            cx,
        );
        assert_eq!(
            app.recording.as_ref().unwrap().elapsed,
            Duration::from_secs(83)
        );
        app.command(Command::RecordToggle, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        &backend.calls.lock().unwrap()[2..],
        &["pause", "resume", "stop"]
    );
    with(&entity, cx, |app, window, cx| {
        app.receive_capture_event(
            crate::capture::CaptureEvent::RecordingState(crate::capture::RecordingState::Idle),
            window,
            cx,
        );
        assert!(app.recording.is_none());
        app.settings.record_countdown = 3;
        app.command(
            Command::Record(crate::capture::RecordingTarget::Screen),
            window,
            cx,
        );
        assert!(app.countdown.is_some());
        app.command(Command::RecordToggle, window, cx);
        assert!(app.countdown.is_none());
        app.receive_capture_event(
            crate::capture::CaptureEvent::RecordingFailed("recording failed".into()),
            window,
            cx,
        );
        assert_eq!(app.status, Some(("recording failed".into(), true)));
    });
    cx.run_until_parked();
    assert_eq!(backend.recordings.lock().unwrap().len(), 3);
}

fn key(
    entity: &Entity<Gallery>,
    cx: &mut VisualTestContext,
    key: &str,
    command: bool,
    shift: bool,
    alt: bool,
    text: Option<&str>,
) {
    let event = KeyDownEvent {
        keystroke: Keystroke {
            key: key.into(),
            key_char: text.map(str::to_owned),
            modifiers: Modifiers {
                platform: cfg!(target_os = "macos") && command,
                control: !cfg!(target_os = "macos") && command,
                shift,
                alt,
                ..Modifiers::default()
            },
        },
        is_held: false,
        prefer_character_input: false,
    };
    with(entity, cx, |app, window, cx| {
        app.key_down(&event, window, cx)
    });
}
fn type_text(entity: &Entity<Gallery>, cx: &mut VisualTestContext, text: &str) {
    for c in text.chars() {
        if c == '\n' {
            key(entity, cx, "enter", false, false, false, None)
        } else {
            key(
                entity,
                cx,
                &c.to_string(),
                false,
                false,
                false,
                Some(&c.to_string()),
            )
        }
    }
}

#[gpui::test]
fn native_inline_text_caret_range_copy_cut_paste_unicode_commit_cancel_and_reedit(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let original = std::fs::read(dir.path().join("capture.png")).unwrap();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Tool(Tool::Text), window, cx)
    });
    pointer(&entity, cx, "down", [300., 100.]);
    pointer(&entity, cx, "up", [300., 100.]);
    type_text(&entity, cx, "hello world\n第二");
    assert_eq!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        original
    );
    key(&entity, cx, "home", false, false, false, None);
    key(&entity, cx, "up", false, false, false, None);
    key(&entity, cx, "right", false, true, true, None);
    with(&entity, cx, |app, _, _| {
        let input = app.input.as_ref().unwrap();
        assert_eq!(&input.value[input.selection_range().unwrap()], "hello ");
    });
    key(&entity, cx, "c", true, false, false, None);
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("hello ")
    );
    key(&entity, cx, "x", true, false, false, None);
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.input.as_ref().unwrap().value, "world\n第二")
    });
    key(&entity, cx, "v", true, false, false, None);
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.input.as_ref().unwrap().value, "hello world\n第二")
    });
    // Click positions the caret; dragging selects a normal range.
    let (start, end) = with(&entity, cx, |app, _, _| {
        let input = app.input.as_ref().unwrap();
        let doc = app.editor().unwrap().document.as_ref().unwrap();
        let (_, a, h) = doc
            .text_draft_geometry(None, [300., 100.], &input.value, 0, &app.style)
            .unwrap();
        let (_, b, _) = doc
            .text_draft_geometry(None, [300., 100.], &input.value, 5, &app.style)
            .unwrap();
        (
            [a[0] as f32, (a[1] + h / 2.) as f32],
            [b[0] as f32, (b[1] + h / 2.) as f32],
        )
    });
    pointer(&entity, cx, "down", start);
    pointer(&entity, cx, "move", end);
    pointer(&entity, cx, "up", end);
    with(&entity, cx, |app, _, _| {
        let input = app.input.as_ref().unwrap();
        assert_eq!(&input.value[input.selection_range().unwrap()], "hello");
    });
    type_text(&entity, cx, "Hi");
    key(&entity, cx, "enter", true, false, false, None);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!(app.input.is_none());
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .selected_text()
                .unwrap()
                .1,
            "Hi world\n第二"
        );
    });
    assert_ne!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        original
    );
    with(&entity, cx, |app, window, cx| {
        app.begin_text([300., 100.], true, window, cx)
    });
    key(&entity, cx, "a", true, false, false, None);
    type_text(&entity, cx, "cancelled");
    key(&entity, cx, "escape", false, false, false, None);
    with(&entity, cx, |app, window, cx| {
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .selected_text()
                .unwrap()
                .1,
            "Hi world\n第二"
        );
        app.command(Command::Undo, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        original
    );
}

#[gpui::test]
fn native_mousewheel_zoom_keeps_the_image_point_under_the_pointer(cx: &mut TestAppContext) {
    let (_dir, entity, cx) = fixture(cx);
    let (position, before) = with(&entity, cx, |app, _, _| {
        let fit = app.fit.unwrap();
        let position = fit.screen_point([230., 170.]);
        (position, fit.unclamped_image_point(position))
    });
    with(&entity, cx, |app, _, cx| app.zoom_at(position, 1.25, cx));
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        let after = app.fit.unwrap().unclamped_image_point(position);
        assert!((after[0] - before[0]).abs() < 0.001);
        assert!((after[1] - before[1]).abs() < 0.001);
    });
}

struct FakeIntegrations {
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    dragged: std::sync::Mutex<Vec<std::path::PathBuf>>,
    fail: std::sync::atomic::AtomicBool,
    login: std::sync::atomic::AtomicUsize,
    trash: std::path::PathBuf,
}
impl FakeIntegrations {
    fn new(trash: std::path::PathBuf) -> Self {
        Self {
            calls: Default::default(),
            dragged: Default::default(),
            fail: std::sync::atomic::AtomicBool::new(false),
            login: std::sync::atomic::AtomicUsize::new(0),
            trash,
        }
    }
    fn check(&self, name: &str) -> Result<(), String> {
        self.calls.lock().unwrap().push(name.into());
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            Err("service failed".into())
        } else {
            Ok(())
        }
    }
}
struct FakeFrames(Option<Vec<u8>>);
impl crate::integration::CameraFrames for FakeFrames {
    fn next_frame(&mut self, _: u64) -> Option<Vec<u8>> {
        self.0.take()
    }
}
struct FakePendingLogin(Arc<std::sync::Mutex<Vec<String>>>);
impl crate::integration::PendingGraphConnection for FakePendingLogin {
    fn save(self: Box<Self>) -> Result<String, String> {
        self.0.lock().unwrap().push("browser-save".into());
        Ok("Test account".into())
    }
}
impl crate::integration::IntegrationBackend for FakeIntegrations {
    fn finish_graph_auth(
        &self,
        _: &wondershot_core::graph::InteractiveAuth,
        _: &str,
    ) -> Result<Box<dyn crate::integration::PendingGraphConnection>, String> {
        self.check("browser-exchange")?;
        Ok(Box::new(FakePendingLogin(self.calls.clone())))
    }
    fn quit(&self, _: &gpui::App) {
        self.calls.lock().unwrap().push("quit".into());
    }
    fn start_drag(
        &self,
        path: &std::path::Path,
        _: &Window,
    ) -> Result<crate::native_drag::DragSession, String> {
        self.check("drag")?;
        self.dragged.lock().unwrap().push(path.to_owned());
        assert!(path.exists());
        Ok(crate::native_drag::DragSession::completed_for_test(
            crate::native_drag::DragOutcome::Cancelled,
        ))
    }

    fn open_camera(&self, _: &str) -> Result<Box<dyn crate::integration::CameraFrames>, String> {
        self.check("camera")?;
        let mut data = Vec::new();
        media::encode_png(
            &mut data,
            &RgbaImage::from_pixel(160, 120, Rgba([0, 255, 0, 255])),
        )?;
        Ok(Box::new(FakeFrames(Some(data))))
    }
    fn media_devices(&self) -> Result<crate::integration::MediaDevices, String> {
        self.check("devices")?;
        Ok(crate::integration::MediaDevices {
            microphone: vec!["Test microphone".into()],
            camera: vec!["Test camera".into()],
        })
    }
    fn edit_with_ai(
        &self,
        tool: crate::integration::AiTool,
        _: &std::path::Path,
        _: &Settings,
    ) -> Result<crate::integration::AiOutput, String> {
        self.check("ai")?;
        let rect = wondershot_core::ai::RectPx {
            x: 100,
            y: 100,
            w: 100,
            h: 80,
        };
        Ok(match tool {
            crate::integration::AiTool::Redact => {
                crate::integration::AiOutput::Redactions(vec![rect])
            }
            crate::integration::AiTool::Simplify => crate::integration::AiOutput::Simplified(vec![
                wondershot_core::ai::SimplifyRegion {
                    rect,
                    kind: "text".into(),
                    fill: "#ffffff".into(),
                    stroke: "#cccccc".into(),
                },
            ]),
            crate::integration::AiTool::RemoveBackground => {
                crate::integration::AiOutput::BackgroundRemoved(RgbaImage::from_pixel(
                    800,
                    500,
                    Rgba([0, 0, 0, 0]),
                ))
            }
        })
    }
    fn test_ai_connection(&self, _: &Settings) -> Result<String, String> {
        self.check("test-ai")?;
        Ok("Connected".into())
    }
    fn default_provider(&self, settings: &Settings) -> String {
        settings
            .extra
            .get("share_provider")
            .cloned()
            .unwrap_or_default()
    }
    fn share_file(&self, _: &Settings, path: &str, provider: &str) -> Result<String, String> {
        self.check("share")?;
        assert!(std::path::Path::new(path).is_file());
        assert_eq!(provider, "s3");
        Ok("https://example.test/shared.png".into())
    }
    fn copy_text(&self, _: &str) -> bool {
        false
    }
    fn graph_account(&self) -> String {
        String::new()
    }
    fn graph_device_code(&self, _: &str) -> Result<serde_json::Value, String> {
        self.check("device-code")?;
        Ok(
            serde_json::json!({"device_code":"test-device-code","user_code":"TEST-CODE","verification_uri":"https://example.test/signin","interval":5,"expires_in":if self.login.load(std::sync::atomic::Ordering::SeqCst)==3 {0}else{600}}),
        )
    }
    fn graph_poll(&self, _: &str, _: &str) -> Result<Option<(serde_json::Value, String)>, String> {
        self.check("poll")?;
        match self.login.load(std::sync::atomic::Ordering::SeqCst) {
            1 => Ok(Some((
                serde_json::json!({"access_token":"test-token"}),
                "Test device account".into(),
            ))),
            2 => Err("login failed".into()),
            _ => Ok(None),
        }
    }
    fn graph_save_tokens(
        &self,
        tokens: &serde_json::Value,
        _: &str,
        account: &str,
    ) -> Result<(), String> {
        assert_eq!(tokens["access_token"], "test-token");
        assert_eq!(account, "Test device account");
        self.check("save-token")
    }
    fn graph_disconnect(&self) {
        self.calls.lock().unwrap().push("disconnect".into());
    }
    fn sharepoint_sites(&self, _: &str) -> Result<Vec<serde_json::Value>, String> {
        self.check("sites")?;
        if self.login.load(std::sync::atomic::Ordering::SeqCst) == 4 {
            return Ok(Vec::new());
        }
        Ok(vec![
            serde_json::json!({"id":"test-site","displayName":"Test site"}),
        ])
    }
    fn sharepoint_site_drives(&self, _: &str) -> Result<Vec<serde_json::Value>, String> {
        self.check("drives")?;
        if self.login.load(std::sync::atomic::Ordering::SeqCst) == 4 {
            return Ok(Vec::new());
        }
        Ok(vec![
            serde_json::json!({"id":"test-drive","name":"Documents"}),
        ])
    }
    fn reveal(&self, path: &std::path::Path) -> Result<(), String> {
        self.check("reveal")?;
        assert!(path.exists());
        Ok(())
    }
    fn trash(&self, paths: &[std::path::PathBuf]) -> Result<(), String> {
        self.check("trash")?;
        std::fs::create_dir_all(&self.trash).unwrap();
        for path in paths {
            std::fs::rename(path, self.trash.join(path.file_name().unwrap())).unwrap();
        }
        Ok(())
    }
}

#[gpui::test]
fn native_ai_buttons_render_results_undo_and_surface_provider_failures(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, _, _| {
        app.integrations = services.clone();
        app.settings
            .extra
            .insert("ai_endpoint".into(), "https://example.test".into());
        app.settings.extra.insert("ai_model".into(), "test".into());
    });
    let original = std::fs::read(dir.path().join("capture.png")).unwrap();
    for tool in [
        crate::integration::AiTool::Redact,
        crate::integration::AiTool::Simplify,
        crate::integration::AiTool::RemoveBackground,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::Ai(tool), window, cx)
        });
        cx.run_until_parked();
        assert_ne!(
            std::fs::read(dir.path().join("capture.png")).unwrap(),
            original
        );
        with(&entity, cx, |app, window, cx| {
            app.command(Command::Undo, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read(dir.path().join("capture.png")).unwrap(),
            original
        );
    }
    with(&entity, cx, |app, window, cx| {
        app.command(Command::TestAiConnection, window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.settings_message, Some(("Connected".into(), false)))
    });
    services
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Ai(crate::integration::AiTool::Redact), window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.status, Some(("service failed".into(), true)))
    });
    assert_eq!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        original
    );
}

#[gpui::test]
fn native_share_microsoft_and_sharepoint_controls_use_test_services_and_preserve_edits(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, window, cx| {
        app.integrations = services.clone();
        app.command(Command::Share, window, cx);
        assert_eq!(
            app.dialog,
            Some(super::Dialog::Settings(super::SettingsTab::Sharing))
        );
        app.command(Command::CloseDialog, window, cx);
        app.settings
            .extra
            .insert("share_provider".into(), "s3".into());
        app.command(Command::Share, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("https://example.test/shared.png")
    );
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Settings, window, cx);
        app.command(Command::ConnectGraph, window, cx);
        assert!(app.graph_auth.is_some());
        app.receive_graph_callback(
            "wondershot://auth?code=invalid&state=invalid".into(),
            window,
            cx,
        );
        assert!(app.graph_auth.is_some());
    });
    assert!(
        cx.opened_url()
            .unwrap()
            .starts_with("https://login.microsoftonline.com/")
    );
    with(&entity, cx, |app, window, cx| {
        app.command(Command::ConnectGraphDevice, window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.graph_code.as_deref(), Some("TEST-CODE"));
        app.command(Command::CopyGraphCode, window, cx);
    });
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("TEST-CODE")
    );
    with(&entity, cx, |app, window, cx| {
        app.command(Command::DisconnectGraph, window, cx);
        assert!(app.graph_code.is_none());
        app.command(Command::UseSharePoint, window, cx);
        assert!(app.sharepoint_mode);
        app.sharepoint_query = "Test".into();
        app.command(Command::FindSharePointSites, window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.sharepoint_sites.len(), 1);
        app.command(
            Command::ChooseSharePointSite("test-site".into()),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.sharepoint_drives.len(), 1);
        app.command(
            Command::ChooseSharePointDrive("test-drive".into(), "Documents".into()),
            window,
            cx,
        );
        assert_eq!(
            app.ui_settings()
                .extra
                .get("graph_drive_id")
                .map(String::as_str),
            Some("test-drive")
        );
        app.command(Command::UseOneDrive, window, cx);
        assert!(!app.sharepoint_mode);
        assert!(!app.ui_settings().extra.contains_key("graph_drive_id"));
    });
    assert!(
        services
            .calls
            .lock()
            .unwrap()
            .contains(&"disconnect".into())
    );
}

#[gpui::test]
fn native_camera_button_open_frame_close_and_device_failure(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, window, cx| {
        app.integrations = services.clone();
        app.command(Command::Camera, window, cx);
        assert!(app.camera.is_some());
    });
    cx.run_until_parked();
    let camera = with(&entity, cx, |app, _, _| {
        app.camera.unwrap().downcast::<super::Camera>().unwrap()
    });
    camera
        .update(cx, |view, _, _| assert!(view.frame.is_some()))
        .unwrap();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Camera, window, cx);
        assert!(app.camera.is_none());
    });
    services
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Camera, window, cx)
    });
    cx.run_until_parked();
    let camera = with(&entity, cx, |app, _, _| {
        app.camera.unwrap().downcast::<super::Camera>().unwrap()
    });
    camera
        .update(cx, |view, _, _| {
            assert_eq!(view.error.as_deref(), Some("service failed"))
        })
        .unwrap();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Camera, window, cx)
    });
}

#[gpui::test]
fn native_gallery_context_actions_reveal_trash_and_editor_delete_are_separate(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    annotate(&entity, cx, Tool::Blur);
    with(&entity, cx, |app, window, cx| {
        app.integrations = services.clone();
        app.command(Command::Reveal, window, cx);
        window.focus(&app.focus, cx);
    });
    key(&entity, cx, "backspace", false, false, false, None);
    cx.run_until_parked();
    assert!(dir.path().join("capture.png").exists());
    with(&entity, cx, |app, _, _| {
        assert!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .items()
                .is_empty()
        )
    });
    with(&entity, cx, |app, window, cx| {
        let path = app.path().unwrap().to_owned();
        app.gallery_menu(path, point(px(10.), px(10.)), window, cx);
        assert!(matches!(app.menu, Some(super::Menu::Gallery { .. })));
        window.focus(&app.gallery_focus, cx);
    });
    key(&entity, cx, "backspace", false, false, false, None);
    cx.run_until_parked();
    assert!(!dir.path().join("capture.png").exists());
    assert!(dir.path().join("Trash/capture.png").exists());
    with(&entity, cx, |app, _, _| assert!(app.active.is_none()));
}

#[gpui::test]
fn native_video_output_buttons_render_blurs_before_frame_trim_cut_gif_and_apply(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("source.mp4");
    make_video(&source);
    for command in [
        Command::Frame,
        Command::Trim,
        Command::Cut,
        Command::ExportGif,
        Command::ApplyBlur,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.open(source.clone(), window, cx)
        });
        cx.run_until_parked();
        with(&entity, cx, |app, window, cx| {
            let video = app.video_mut().unwrap();
            video.range = Some((0.2, 0.8));
            video.position = 0.25;
            video.gif = Some(super::GifOptions {
                fps: 8,
                width: 160,
                use_range: true,
                start: 0.2,
                end: 0.8,
            });
            video.draft = crate::video::VideoDraftHistory::new(crate::video::VideoDraft {
                blur: 12,
                redactions: vec![crate::video::VideoRedaction {
                    x: 20,
                    y: 20,
                    w: 100,
                    h: 80,
                    start: 0.,
                    end: 1.,
                    blur: Some(12),
                }],
            });
            app.command(command.clone(), window, cx);
        });
        cx.run_until_parked();
        let output = with(&entity, cx, |app, _, _| {
            assert!(!app.busy, "{command:?}: {:?}", app.status);
            app.path().unwrap().to_owned()
        });
        assert_ne!(
            output,
            source,
            "{command:?}: {:?}",
            with(&entity, cx, |app, _, _| app.status.clone())
        );
        assert!(output.is_file());
        match command {
            Command::Frame => {
                let image = image::open(output).unwrap().into_rgba8();
                assert_eq!(image.dimensions(), (160, 120));
                let original = crate::video::VideoSession::open(&source)
                    .unwrap()
                    .decode_frame_at(0.25)
                    .unwrap()
                    .image;
                assert_ne!(image.get_pixel(50, 50), original.get_pixel(50, 50));
            }
            Command::ExportGif => {
                assert_eq!(output.extension().unwrap(), "gif");
                assert_eq!(image::open(output).unwrap().width(), 160);
            }
            _ => {
                let session = crate::video::VideoSession::open(&output).unwrap();
                assert!(session.metadata().has_audio, "{command:?}");
                if matches!(command, Command::Trim | Command::Cut) {
                    assert!(session.metadata().duration_secs < 0.9);
                }
            }
        }
    }
}

#[gpui::test]
fn native_video_seek_slider_keyboard_does_not_navigate_the_gallery(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("video.mp4");
    make_video(&source);
    with(&entity, cx, |app, window, cx| {
        app.open(source.clone(), window, cx)
    });
    cx.run_until_parked();
    let bounds = cx.debug_bounds("seek-video").unwrap();
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
    let before = with(&entity, cx, |app, _, _| app.video().unwrap().position);
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.path(), Some(source.as_path()));
        assert!((app.video().unwrap().position - (before - 0.1).max(0.)).abs() < 0.01);
    });
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.video().unwrap().position, 0.)
    });
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!((app.video().unwrap().position - 1.).abs() < 0.01)
    });
}

#[gpui::test]
fn native_visible_corner_handles_work_under_every_active_tool(cx: &mut TestAppContext) {
    let (_dir, entity, cx) = fixture(cx);
    annotate(&entity, cx, Tool::Blur);
    for tool in [
        Tool::Select,
        Tool::Arrow,
        Tool::Line,
        Tool::Box,
        Tool::Ellipse,
        Tool::Pen,
        Tool::Highlight,
        Tool::Text,
        Tool::Step,
        Tool::Pixelate,
        Tool::Blur,
        Tool::Crop,
        Tool::CutoutVertical,
        Tool::CutoutHorizontal,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::Tool(tool), window, cx)
        });
        let bounds = with(&entity, cx, |app, _, _| {
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .selection_bounds()
                .unwrap()
        });
        pointer(
            &entity,
            cx,
            "down",
            [
                (bounds[0] + bounds[2]) as f32,
                (bounds[1] + bounds[3]) as f32,
            ],
        );
        pointer(
            &entity,
            cx,
            "move",
            [
                (bounds[0] + bounds[2] + 10.) as f32,
                (bounds[1] + bounds[3] + 10.) as f32,
            ],
        );
        cx.run_until_parked();
        with(&entity, cx, |app, _, _| {
            assert!(app.input.is_none(), "{tool:?}");
            assert!(app.selection_drag_bounds.is_some(), "{tool:?}");
        });
        pointer(
            &entity,
            cx,
            "up",
            [
                (bounds[0] + bounds[2] + 10.) as f32,
                (bounds[1] + bounds[3] + 10.) as f32,
            ],
        );
        cx.run_until_parked();
        with(&entity, cx, |app, window, cx| {
            assert_eq!(
                app.editor()
                    .unwrap()
                    .document
                    .as_ref()
                    .unwrap()
                    .items()
                    .len(),
                1,
                "{tool:?}"
            );
            app.command(Command::Undo, window, cx);
        });
        cx.run_until_parked();
    }
}

#[gpui::test]
fn native_video_blur_move_resize_live_pixels_cancel_save_and_undo(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("video.mp4");
    make_video(&source);
    with(&entity, cx, |app, window, cx| {
        app.open(source.clone(), window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        let video = app.video_mut().unwrap();
        video.draw_blur = true;
        video
            .draft
            .replace_and_save(
                &source,
                crate::video::VideoDraft {
                    blur: 12,
                    redactions: vec![crate::video::VideoRedaction {
                        x: 20,
                        y: 20,
                        w: 60,
                        h: 50,
                        start: 0.,
                        end: 1.,
                        blur: Some(12),
                    }],
                },
            )
            .unwrap();
        video.selected_blur = Some(0);
        app.refresh_video_frame(window, cx);
    });
    cx.run_until_parked();
    let original = with(&entity, cx, |app, _, _| {
        app.video()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .as_bytes(0)
            .unwrap()
            .to_vec()
    });
    let draft = crate::video::VideoDraft::load(&source).unwrap();
    pointer(&entity, cx, "down", [40., 40.]);
    pointer(&entity, cx, "move", [70., 60.]);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.selection_drag_bounds, Some([50., 40., 60., 50.]));
        assert_ne!(
            app.video()
                .unwrap()
                .frame
                .as_ref()
                .unwrap()
                .as_bytes(0)
                .unwrap(),
            original
        );
    });
    assert_eq!(crate::video::VideoDraft::load(&source).unwrap(), draft);
    key(&entity, cx, "escape", false, false, false, None);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(
            app.video()
                .unwrap()
                .frame
                .as_ref()
                .unwrap()
                .as_bytes(0)
                .unwrap(),
            original
        )
    });
    pointer(&entity, cx, "down", [80., 70.]);
    pointer(&entity, cx, "move", [110., 90.]);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.selection_drag_bounds, Some([20., 20., 90., 70.]))
    });
    pointer(&entity, cx, "up", [110., 90.]);
    cx.run_until_parked();
    assert_ne!(crate::video::VideoDraft::load(&source).unwrap(), draft);
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Undo, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(crate::video::VideoDraft::load(&source).unwrap(), draft);
}

#[gpui::test]
fn native_file_drop_and_drag_out_commit_visible_text_and_preserve_source(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, window, cx| {
        app.integrations = services.clone();
        app.begin_text([300., 100.], false, window, cx);
    });
    type_text(&entity, cx, "Dragged text");
    with(&entity, cx, |app, window, cx| {
        let path = app.path().unwrap().to_owned();
        app.drag_out(path, window, cx);
        assert!(app.busy);
    });
    cx.run_until_parked();
    assert!(services.calls.lock().unwrap().contains(&"drag".into()));
    with(&entity, cx, |app, _, _| {
        assert!(!app.outbound_drag);
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .selected_text()
                .unwrap()
                .1,
            "Dragged text"
        );
    });
    let external = tempfile::tempdir().unwrap();
    let input = external.path().join("dropped.png");
    RgbaImage::from_pixel(300, 200, Rgba([0, 255, 0, 255]))
        .save(&input)
        .unwrap();
    with(&entity, cx, |app, window, cx| {
        app.drop_files(&gpui::ExternalPaths(vec![input.clone()].into()), window, cx)
    });
    cx.run_until_parked();
    assert!(input.exists());
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.editor().unwrap().dims, (300, 200))
    });
}

#[gpui::test]
fn native_settings_choices_fields_secrets_hotkey_errors_and_quick_bar(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, window, cx| {
        app.integrations = services;
        app.command(Command::Settings, window, cx);
    });
    cx.run_until_parked();
    for choice in [
        super::SettingsChoice::Microphone,
        super::SettingsChoice::Camera,
        super::SettingsChoice::ShareProvider,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::ChooseSetting(choice), window, cx);
            assert_eq!(app.settings_choice, Some(choice));
            app.command(Command::SetChoice(choice, "test-value".into()), window, cx);
            assert!(app.settings_choice.is_none());
            let actual = match choice {
                super::SettingsChoice::Microphone => &app.ui_settings().mic_device,
                super::SettingsChoice::Camera => &app.ui_settings().camera_device,
                super::SettingsChoice::ShareProvider => {
                    app.ui_settings().extra.get("share_provider").unwrap()
                }
            };
            assert_eq!(actual, "test-value");
        });
    }
    with(&entity, cx, |app, window, cx| {
        app.command(Command::SaveSettings, window, cx)
    });
    cx.run_until_parked();
    let persisted = Settings::from_conf_str(
        &std::fs::read_to_string(dir.path().join("wondershot.conf")).unwrap(),
    );
    assert_eq!(persisted.mic_device, "test-value");
    assert_eq!(persisted.camera_device, "test-value");
    assert_eq!(
        persisted.extra.get("share_provider").map(String::as_str),
        Some("test-value")
    );
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Settings, window, cx)
    });
    for field in [
        super::Field::Library,
        super::Field::DefaultColor,
        super::Field::Extra("ai_endpoint"),
        super::Field::Extra("ai_model"),
        super::Field::Extra("ai_api_key"),
        super::Field::Extra("share_expiry_days"),
        super::Field::Extra("s3_region"),
        super::Field::Extra("s3_endpoint"),
        super::Field::Extra("s3_bucket"),
        super::Field::Extra("s3_access_key"),
        super::Field::Extra("s3_secret_key"),
        super::Field::Extra("s3_prefix"),
        super::Field::Extra("s3_public_base"),
        super::Field::Extra("azure_account"),
        super::Field::Extra("azure_container"),
        super::Field::Extra("azure_key"),
        super::Field::Extra("graph_client_id"),
        super::Field::SharePointQuery,
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::EditField(field, "Test field"), window, cx);
            assert_eq!(app.input.as_ref().unwrap().field, field);
        });
        if field.secret() {
            key(&entity, cx, "a", true, false, false, None);
            type_text(&entity, cx, "test-secret");
            key(&entity, cx, "c", true, false, false, None);
            assert!(cx.read_from_clipboard().is_none());
        }
        with(&entity, cx, |app, window, cx| {
            let input = app.input.as_mut().unwrap();
            input.value = if field == super::Field::DefaultColor {
                "#0088ff".into()
            } else {
                dir.path().to_string_lossy().into_owned()
            };
            input.cursor = input.value.len();
            app.submit_input(window, cx);
            assert!(app.input.is_none());
        });
    }
    with(&entity, cx, |app, window, cx| {
        app.command(
            Command::EditField(super::Field::Hotkey, "Hotkey"),
            window,
            cx,
        );
        app.input.as_mut().unwrap().value = "this is not a hotkey".into();
        app.submit_input(window, cx);
        app.command(Command::SaveSettings, window, cx);
        assert!(app.dialog.is_some());
        assert!(
            app.settings_message
                .as_ref()
                .is_some_and(|(_, error)| *error)
        );
        app.command(Command::CloseDialog, window, cx);
        app.quick_actions = app.path().map(std::path::Path::to_path_buf);
        app.command(Command::DismissQuick, window, cx);
        assert!(app.quick_actions.is_none());
    });
}

#[path = "acceptance_coverage.rs"]
mod coverage;

#[gpui::test]
fn native_property_color_alignment_and_text_attributes_survive_reopening(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    with(&entity, cx, |app, window, cx| {
        app.editor_mut()
            .unwrap()
            .document
            .as_mut()
            .unwrap()
            .add_annotation(
                Tool::Text,
                &[[300., 100.]],
                &EditStyle {
                    text: "Styled text".into(),
                    family: "serif".into(),
                    point_size: 36,
                    bold: false,
                    text_width: 400.,
                    align: "center".into(),
                    color: "#0066ffff".into(),
                    ..EditStyle::default()
                },
            )
            .unwrap();
        app.sync_selection_style();
        app.command(Command::ColorMenu, window, cx);
        assert!(matches!(app.menu, Some(super::Menu::Colors)));
        app.command(Command::SetColor(0x0088ff), window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Align("right"), window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::EditField(super::Field::Color, "Color"), window, cx);
        app.input.as_mut().unwrap().value = "#00dd11".into();
        app.submit_input(window, cx);
    });
    cx.run_until_parked();
    let document = Document::open(&dir.path().join("capture.png")).unwrap();
    let wondershot_core::editor::Item::Text {
        family,
        point_size,
        bold,
        text_width,
        align,
        color,
        ..
    } = &document.items()[0]
    else {
        panic!()
    };
    assert_eq!(family, "serif");
    assert_eq!(*point_size, 36);
    assert!(!bold);
    assert_eq!(*text_width, 400.);
    assert_eq!(align, "right");
    assert_eq!(color, "#00dd11ff");
}

#[gpui::test]
fn native_video_numeric_geometry_timing_and_timeline_gestures(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("video.mp4");
    make_video(&source);
    with(&entity, cx, |app, window, cx| {
        app.open(source.clone(), window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        let video = app.video_mut().unwrap();
        video.draw_blur = true;
        video.range = Some((0., 1.));
        video
            .draft
            .replace_and_save(
                &source,
                crate::video::VideoDraft {
                    blur: 12,
                    redactions: vec![crate::video::VideoRedaction {
                        x: 20,
                        y: 20,
                        w: 60,
                        h: 50,
                        start: 0.,
                        end: 1.,
                        blur: Some(12),
                    }],
                },
            )
            .unwrap();
        video.selected_blur = Some(0);
        app.command(Command::Gif, window, cx);
    });
    cx.run_until_parked();
    for (field, value) in [
        (super::Field::EditStart, "0.1"),
        (super::Field::EditEnd, "0.9"),
        (super::Field::BlurX, "30"),
        (super::Field::BlurY, "25"),
        (super::Field::BlurWidth, "80"),
        (super::Field::BlurHeight, "60"),
        (super::Field::BlurStart, "0.2"),
        (super::Field::BlurEnd, "0.8"),
        (super::Field::ExportGifStart, "0.15"),
        (super::Field::ExportGifEnd, "0.75"),
    ] {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::EditField(field, "Video value"), window, cx);
            app.input.as_mut().unwrap().value = value.into();
            app.submit_input(window, cx);
        });
        cx.run_until_parked();
    }
    with(&entity, cx, |app, window, cx| {
        let video = app.video().unwrap();
        let blur = video.draft.current().redactions[0];
        assert_eq!((blur.x, blur.y, blur.w, blur.h), (30, 25, 80, 60));
        assert_eq!((blur.start, blur.end), (0.2, 0.8));
        assert_eq!(video.range, Some((0.1, 0.9)));
        assert_eq!(
            (
                video.gif.as_ref().unwrap().start,
                video.gif.as_ref().unwrap().end
            ),
            (0.15, 0.75)
        );
        let bounds = app.timeline_bounds.unwrap();
        let x = |fraction: f32| bounds.origin.x + bounds.size.width * fraction;
        app.timeline_press(
            &MouseDownEvent {
                position: point(x(0.1), bounds.center().y),
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            },
            window,
            cx,
        );
        app.timeline_move(x(0.25), cx);
        app.timeline_release(x(0.25), window, cx);
        let bounds = app.blur_span_bounds.unwrap();
        let x = |fraction: f32| bounds.origin.x + bounds.size.width * fraction;
        app.blur_span_press(x(0.2), cx);
        app.blur_span_move(x(0.3), cx);
        app.blur_span_release(x(0.3), window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!((app.video().unwrap().range.unwrap().0 - 0.25).abs() < 0.01);
        assert!((app.video().unwrap().draft.current().redactions[0].start - 0.3).abs() < 0.01);
    });
    for (number, min, max) in [
        (super::Number::VideoBlurStrength, 1, 60),
        (super::Number::ExportGifFps, 4, 30),
        (super::Number::ExportGifWidth, 160, 1920),
    ] {
        for (value, expected) in [(-1000, min), (10000, max)] {
            with(&entity, cx, |app, window, cx| {
                app.set_number(number, value, window, cx);
                assert_eq!(app.value(number), expected);
            });
        }
        with(&entity, cx, |app, window, cx| {
            let before = app.value(number);
            app.command(Command::EditNumber(number), window, cx);
            app.input.as_mut().unwrap().value = "invalid".into();
            app.submit_input(window, cx);
            assert_eq!(app.value(number), before);
            assert!(app.status.as_ref().is_some_and(|(_, error)| *error));
        });
    }
}

#[gpui::test]
fn native_window_close_and_quit_guard_active_recording(cx: &mut TestAppContext) {
    for command in [Command::CloseWindow, Command::Quit] {
        let mut isolated = cx.new_app();
        let (_dir, entity, cx) = fixture(&mut isolated);
        let services = Arc::new(FakeIntegrations::new(_dir.path().join("Trash")));
        with(&entity, cx, |app, _, _| app.integrations = services.clone());
        with(&entity, cx, |app, window, cx| {
            app.recording = Some(super::RecordingUi {
                paused: false,
                elapsed: Duration::ZERO,
            });
            app.command(command.clone(), window, cx);
            assert!(
                app.status
                    .as_ref()
                    .is_some_and(|(message, error)| *error && message.contains("Stop"))
            );
            assert!(!services.calls.lock().unwrap().contains(&"quit".into()));
            app.recording = None;
            app.command(command, window, cx);
        });
        cx.run_until_parked();
        assert!(services.calls.lock().unwrap().contains(&"quit".into()));
    }
}

#[gpui::test]
fn native_canvas_middle_button_pan_and_gallery_keyboard_navigation(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    let bounds = cx.debug_bounds("editor-canvas").unwrap();
    let start = bounds.center();
    let before = with(&entity, cx, |app, _, _| app.pan);
    cx.simulate_mouse_down(start, MouseButton::Middle, Modifiers::default());
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!(
            app.panning.is_some(),
            "middle down must start pan at {bounds:?}"
        )
    });
    cx.simulate_mouse_move(
        start + point(px(25.), px(20.)),
        Some(MouseButton::Middle),
        Modifiers::default(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_up(
        start + point(px(25.), px(20.)),
        MouseButton::Middle,
        Modifiers::default(),
    );
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.pan, before + point(px(25.), px(20.)));
        assert!(app.panning.is_none());
    });
    RgbaImage::from_pixel(200, 150, Rgba([0, 0, 255, 255]))
        .save(dir.path().join("next.png"))
        .unwrap();
    with(&entity, cx, |app, window, cx| app.reload(window, cx));
    cx.run_until_parked();
    let paths = with(&entity, cx, |app, _, _| {
        app.entries
            .iter()
            .map(|entry| entry.capture.path.clone())
            .collect::<Vec<_>>()
    });
    with(&entity, cx, |app, window, cx| {
        app.select_entry(paths[0].clone(), Modifiers::default(), window, cx)
    });
    cx.run_until_parked();
    key(&entity, cx, "right", false, false, false, None);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.path(), Some(paths[1].as_path()))
    });
    key(&entity, cx, "left", false, false, false, None);
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.path(), Some(paths[0].as_path()))
    });
}

#[gpui::test]
fn native_capture_folder_change_is_deferred_until_recording_idle_and_empty_folder_rejected(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let folder = dir.path().join("new-library");
    with(&entity, cx, |app, window, cx| {
        app.command(Command::Settings, window, cx);
        app.ui_settings_mut().library_dir.clear();
        app.command(Command::SaveSettings, window, cx);
        assert_eq!(
            app.settings_message,
            Some(("Choose a capture folder".into(), true))
        );
        app.ui_settings_mut().library_dir = folder.to_string_lossy().into_owned();
        app.recording = Some(super::RecordingUi {
            paused: false,
            elapsed: Duration::ZERO,
        });
        let service = app.capture.clone();
        app.command(Command::SaveSettings, window, cx);
        assert!(app.capture_library_pending);
        assert!(Arc::ptr_eq(&app.capture, &service));
        app.receive_capture_event(
            crate::capture::CaptureEvent::RecordingState(crate::capture::RecordingState::Idle),
            window,
            cx,
        );
        assert!(!app.capture_library_pending);
        assert_eq!(app.capture.output_directory(), Some(folder.as_path()));
        assert!(!Arc::ptr_eq(&app.capture, &service));
    });
    cx.run_until_parked();
    assert!(folder.is_dir());
}

#[gpui::test]
fn native_failed_autosave_retains_edits_blocks_navigation_quit_and_batch_copy_then_retries(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("capture.png");
    let other = dir.path().join("other.png");
    RgbaImage::from_pixel(100, 100, Rgba([0, 255, 0, 255]))
        .save(&other)
        .unwrap();
    let blocker = wondershot_core::sidecar::base_path(&source, 0);
    std::fs::create_dir_all(&blocker).unwrap();
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, window, cx| {
        app.integrations = services.clone();
        app.reload(window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.clipboard_sink = Arc::new(|_, _| panic!("failed-save batch must not reach clipboard"));
        app.edit(window, cx, |doc| {
            doc.add_annotation(
                Tool::Blur,
                &[[100., 100.], [240., 200.]],
                &EditStyle::default(),
            )
            .map(|index| index.is_some())
        });
        app.select_entry(other.clone(), Modifiers::default(), window, cx);
        app.command(Command::Quit, window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert_eq!(app.path(), Some(source.as_path()));
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .items()
                .len(),
            1
        );
        assert!(app.editor().unwrap().save_error);
        assert!(app.status.as_ref().is_some_and(|(_, error)| *error));
        assert!(!services.calls.lock().unwrap().contains(&"quit".into()));
        app.selected = [source.clone(), other.clone()].into_iter().collect();
        app.command(Command::Copy, window, cx);
        assert!(app.status.as_ref().is_some_and(|(_, error)| *error));
    });
    std::fs::remove_dir(&blocker).unwrap();
    // Retry is an actual rendered control, not a fabricated success flag.
    cx.run_until_parked();
    let bounds = cx.debug_bounds("retry-save").unwrap();
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert!(!app.editor().unwrap().save_error);
        assert_eq!(
            app.editor()
                .unwrap()
                .document
                .as_ref()
                .unwrap()
                .items()
                .len(),
            1
        );
        app.select_entry(other.clone(), Modifiers::default(), window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.path(), Some(other.as_path()))
    });
    assert_eq!(Document::open(&source).unwrap().items().len(), 1);
}

#[gpui::test]
fn native_video_draft_failed_writes_are_transactional_and_drag_uses_active_snapshot(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("source.mp4");
    make_video(&source);
    let empty = crate::video::VideoDraft::default();
    empty.save(&source).unwrap();
    let edited = crate::video::VideoDraft {
        blur: 12,
        redactions: vec![crate::video::VideoRedaction {
            x: 20,
            y: 20,
            w: 100,
            h: 80,
            start: 0.,
            end: 1.,
            blur: Some(12),
        }],
    };
    let target = crate::video::draft_path(&source);
    let backup = target.with_extension("saved-backup");
    std::fs::rename(&target, &backup).unwrap();
    std::fs::create_dir(&target).unwrap();
    let mut history = crate::video::VideoDraftHistory::new(empty.clone());
    assert!(history.replace_and_save(&source, edited.clone()).is_err());
    assert_eq!(history.current(), &empty);
    assert!(!history.can_undo());
    std::fs::remove_dir(&target).unwrap();
    std::fs::rename(&backup, &target).unwrap();
    history.replace_and_save(&source, edited.clone()).unwrap();
    std::fs::rename(&target, &backup).unwrap();
    std::fs::create_dir(&target).unwrap();
    assert!(history.undo_and_save(&source).is_err());
    assert_eq!(history.current(), &edited);
    assert!(history.can_undo());
    std::fs::remove_dir(&target).unwrap();
    std::fs::rename(&backup, &target).unwrap();
    history.undo_and_save(&source).unwrap();
    std::fs::rename(&target, &backup).unwrap();
    std::fs::create_dir(&target).unwrap();
    assert!(history.redo_and_save(&source).is_err());
    assert_eq!(history.current(), &empty);
    assert!(history.can_redo());
    std::fs::remove_dir(&target).unwrap();
    std::fs::rename(&backup, &target).unwrap();
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, window, cx| {
        app.integrations = services.clone();
        app.open(source.clone(), window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        app.video_mut().unwrap().draft.replace(edited).unwrap();
        app.drag_out(source.clone(), window, cx);
    });
    cx.run_until_parked();
    let dragged = services.dragged.lock().unwrap();
    assert_eq!(dragged.len(), 1);
    assert_ne!(dragged[0], source);
    let pixels = crate::video::VideoSession::open(&dragged[0])
        .unwrap()
        .decode_frame_at(0.25)
        .unwrap()
        .image;
    let original = crate::video::VideoSession::open(&source)
        .unwrap()
        .decode_frame_at(0.25)
        .unwrap()
        .image;
    assert_ne!(pixels.get_pixel(50, 50), original.get_pixel(50, 50));
    assert!(
        crate::video::VideoDraft::load(&source)
            .unwrap()
            .unwrap()
            .redactions
            .is_empty()
    );
}

#[gpui::test]
fn native_rotated_and_uniform_corner_controls_match_preview_pixels_and_saved_geometry(
    cx: &mut TestAppContext,
) {
    let (_dir, entity, cx) = fixture(cx);
    for tool in [Tool::Box, Tool::Blur, Tool::Text, Tool::Step] {
        for corner in 0..4 {
            with(&entity, cx, |app, window, cx| {
                let path = app.path().unwrap().to_owned();
                let mut doc = Document::from_image(
                    path.clone(),
                    RgbaImage::from_pixel(800, 500, Rgba([255, 255, 255, 255])),
                );
                doc.add_annotation(
                    tool,
                    &[[300., 200.], [440., 280.]],
                    &EditStyle {
                        text: "Handle me".into(),
                        ..EditStyle::default()
                    },
                )
                .unwrap();
                doc.set_selection_rotation(45.);
                doc.autosave_atomic().unwrap();
                let pixels = doc.render_export().unwrap();
                app.install(
                    Active::Image(Box::new(Editor {
                        path: path.clone(),
                        document: Some(doc),
                        preview: media::preview(pixels),
                        dims: (800, 500),
                        can_undo: true,
                        can_redo: false,
                        save_error: false,
                        disk_revision: super::source_revision(&path),
                    })),
                    window,
                    cx,
                );
                cx.notify();
            });
            cx.run_until_parked();
            let (controls, start, anchor, original) = with(&entity, cx, |app, _, _| {
                let controls = app
                    .editor()
                    .unwrap()
                    .document
                    .as_ref()
                    .unwrap()
                    .selection_controls()
                    .unwrap();
                let handles = crate::interaction::handles(controls, 1.);
                let at = |index| {
                    handles
                        .iter()
                        .find(|(handle, _)| *handle == Handle::Corner(index))
                        .unwrap()
                        .1
                };
                (
                    controls,
                    at(corner),
                    at(3 - corner),
                    std::fs::read(app.path().unwrap()).unwrap(),
                )
            });
            let end = [start[0] + 35., start[1] + 15.];
            pointer(&entity, cx, "down", [start[0] as f32, start[1] as f32]);
            pointer(&entity, cx, "move", [end[0] as f32, end[1] as f32]);
            cx.run_until_parked();
            with(&entity, cx, |app, _, _| {
                let rendered = app.selection_drag_controls.unwrap();
                let handles = crate::interaction::handles(rendered, 1.);
                let at = |index| {
                    handles
                        .iter()
                        .find(|(handle, _)| *handle == Handle::Corner(index))
                        .unwrap()
                        .1
                };
                let fixed = at(3 - corner);
                assert!(
                    (fixed[0] - anchor[0]).abs() < 0.01 && (fixed[1] - anchor[1]).abs() < 0.01,
                    "{tool:?} corner{corner}"
                );
                if matches!(tool, Tool::Box | Tool::Blur) {
                    let p = at(corner);
                    assert!(
                        (p[0] - end[0]).abs() < 0.01 && (p[1] - end[1]).abs() < 0.01,
                        "{tool:?} {p:?} != {end:?}"
                    );
                }
                if let (
                    crate::document::SelectionControls::Quad {
                        corners: before,
                        uniform: true,
                    },
                    crate::document::SelectionControls::Quad { corners: after, .. },
                ) = (controls, rendered)
                {
                    let length = |a: [f64; 2], b: [f64; 2]| {
                        ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
                    };
                    assert!(
                        (length(before[0], before[1]) / length(before[0], before[2])
                            - length(after[0], after[1]) / length(after[0], after[2]))
                        .abs()
                            < 0.01
                    );
                }
                let gesture = app.drag.as_ref().unwrap().adjustment.unwrap();
                let expected = app
                    .editor()
                    .unwrap()
                    .document
                    .as_ref()
                    .unwrap()
                    .selection_drag_preview()
                    .unwrap()
                    .render_edit(
                        gesture.edit(*app.drag.as_ref().unwrap().points.last().unwrap(), false),
                    )
                    .unwrap()
                    .0;
                assert_eq!(
                    app.editor().unwrap().preview.as_bytes(0),
                    media::preview(expected).as_bytes(0)
                );
                assert_eq!(std::fs::read(app.path().unwrap()).unwrap(), original);
            });
            pointer(&entity, cx, "up", [end[0] as f32, end[1] as f32]);
            cx.run_until_parked();
            with(&entity, cx, |app, window, cx| {
                let expected = app
                    .editor()
                    .unwrap()
                    .document
                    .as_ref()
                    .unwrap()
                    .render_export()
                    .unwrap();
                assert_eq!(
                    image::open(app.path().unwrap()).unwrap().into_rgba8(),
                    expected
                );
                app.command(Command::Undo, window, cx);
            });
            cx.run_until_parked();
            with(&entity, cx, |app, _, _| {
                assert_eq!(std::fs::read(app.path().unwrap()).unwrap(), original)
            });
        }
    }
}

#[gpui::test]
fn native_video_selection_grip_is_not_inert_when_blur_mode_or_time_changes(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let source = dir.path().join("source.mp4");
    make_video(&source);
    with(&entity, cx, |app, window, cx| app.open(source, window, cx));
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        let video = app.video_mut().unwrap();
        video.draw_blur = true;
        video.position = 0.5;
        video
            .draft
            .replace(crate::video::VideoDraft {
                blur: 12,
                redactions: vec![crate::video::VideoRedaction {
                    x: 20,
                    y: 20,
                    w: 60,
                    h: 50,
                    start: 0.2,
                    end: 0.8,
                    blur: None,
                }],
            })
            .unwrap();
        video.selected_blur = Some(0);
        assert!(app.video_selection_bounds().is_some());
        app.command(Command::VideoBlur, window, cx);
        assert!(app.video_selection_bounds().is_none());
        app.command(Command::VideoBlur, window, cx);
        app.video_mut().unwrap().position = 0.1;
        assert!(app.video_selection_bounds().is_none());
        app.video_mut().unwrap().position = 0.5;
        assert!(app.video_selection_bounds().is_some());
    });
}

#[gpui::test]
fn native_recording_picker_start_outcomes_countdown_completion_and_finished_output(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let backend = Arc::new(FakeCapture::new(dir.path().join("capture.png")));
    with(&entity, cx, |app, _, _| {
        app.capture = backend.clone();
        app.settings.record_countdown = 0;
    });
    for result in [
        Ok(None),
        Err(crate::capture::CaptureError("selector failed".into())),
    ] {
        *backend.selection.lock().unwrap() = result.clone();
        with(&entity, cx, |app, window, cx| {
            app.command(
                Command::Record(crate::capture::RecordingTarget::Region),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        assert!(backend.recordings.lock().unwrap().is_empty());
        with(&entity, cx, |app, _, _| {
            assert!(!app.busy);
            if result.is_err() {
                assert_eq!(app.status, Some(("selector failed".into(), true)));
            }
        });
    }
    for result in [
        Ok(crate::capture::RecordingStart::Cancelled),
        Err(crate::capture::CaptureError("start failed".into())),
    ] {
        *backend.start.lock().unwrap() = result.clone();
        with(&entity, cx, |app, window, cx| {
            app.settings.camera_device = "Test camera".into();
            app.command(
                Command::Record(crate::capture::RecordingTarget::Screen),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        with(&entity, cx, |app, _, _| {
            assert!(app.camera.is_none());
            assert!(!app.recording_camera);
            assert!(!app.busy);
            if result.is_err() {
                assert_eq!(app.status, Some(("start failed".into(), true)));
            }
        });
    }
    *backend.start.lock().unwrap() = Ok(crate::capture::RecordingStart::Started);
    let count = backend.recordings.lock().unwrap().len();
    with(&entity, cx, |app, window, cx| {
        app.settings.camera_device.clear();
        app.settings.record_countdown = 1;
        app.command(
            Command::Record(crate::capture::RecordingTarget::Screen),
            window,
            cx,
        );
        assert!(app.countdown.is_some());
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(backend.recordings.lock().unwrap().len(), count + 1);
    with(&entity, cx, |app, _, _| assert!(app.countdown.is_none()));
    let output = dir.path().join("recorded.mp4");
    make_video(&output);
    with(&entity, cx, |app, window, cx| {
        app.receive_capture_event(
            crate::capture::CaptureEvent::RecordingFinished(output.clone()),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.path(), Some(output.as_path()))
    });
}

#[gpui::test]
fn native_supported_settings_each_cancel_save_and_reopen(cx: &mut TestAppContext) {
    let (dir, entity, cx) = fixture(cx);
    for setting in [
        super::Setting::Cursor,
        super::Setting::CopyAfterCapture,
        super::Setting::ShowAfterCapture,
        super::Setting::QuickActions,
        super::Setting::Mic,
        super::Setting::NoiseSuppression,
        super::Setting::CursorHalo,
        super::Setting::DarkTheme,
        super::Setting::PinOnTop,
        super::Setting::AutoShare,
        super::Setting::DefaultRounded,
        super::Setting::DefaultFade,
    ] {
        if !Gallery::setting_supported(setting) {
            continue;
        }
        let before = with(&entity, cx, |app, window, cx| {
            let before = app.setting(setting);
            app.command(Command::Settings, window, cx);
            app.command(Command::Toggle(setting), window, cx);
            assert_eq!(app.setting(setting), !before);
            app.command(Command::CloseDialog, window, cx);
            assert_eq!(app.setting(setting), before);
            app.command(Command::Settings, window, cx);
            app.command(Command::Toggle(setting), window, cx);
            app.command(Command::SaveSettings, window, cx);
            assert_eq!(app.setting(setting), !before);
            before
        });
        cx.run_until_parked();
        let disk = Settings::from_conf_str(
            &std::fs::read_to_string(dir.path().join("wondershot.conf")).unwrap(),
        );
        with(&entity, cx, |app, _, _| {
            let current = std::mem::replace(&mut app.settings, disk);
            assert_eq!(app.setting(setting), !before, "{setting:?}");
            app.settings = current;
        });
    }
}

fn graph_callback(app: &Gallery) -> String {
    let url = app.graph_auth.as_ref().unwrap().authorize_url();
    let state = url
        .split('?')
        .nth(1)
        .unwrap()
        .split('&')
        .find_map(|part| part.strip_prefix("state="))
        .unwrap();
    format!("wondershot://auth?code=test-code&state={state}")
}

#[gpui::test]
fn native_graph_success_stale_callback_poll_errors_expiry_and_provider_failures(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let services = Arc::new(FakeIntegrations::new(dir.path().join("Trash")));
    with(&entity, cx, |app, window, cx| {
        app.integrations = services.clone();
        app.command(Command::ConnectGraph, window, cx);
        app.receive_graph_callback(graph_callback(app), window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.graph_account.as_deref(), Some("Test account"))
    });
    let before = services
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| *call == "browser-save")
        .count();
    with(&entity, cx, |app, window, cx| {
        app.command(Command::ConnectGraph, window, cx);
        app.receive_graph_callback(graph_callback(app), window, cx);
        app.command(Command::DisconnectGraph, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        services
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| *call == "browser-save")
            .count(),
        before
    );
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.graph_account.as_deref(), Some(""))
    });
    for mode in [1, 2, 3] {
        services
            .login
            .store(mode, std::sync::atomic::Ordering::SeqCst);
        with(&entity, cx, |app, window, cx| {
            app.command(Command::ConnectGraphDevice, window, cx)
        });
        cx.run_until_parked();
        if mode != 3 {
            cx.executor().advance_clock(Duration::from_secs(5));
            cx.run_until_parked();
        }
        with(&entity, cx, |app, _, _| {
            assert!(app.graph_code.is_none());
            match mode {
                1 => assert_eq!(app.graph_account.as_deref(), Some("Test device account")),
                2 => assert_eq!(app.status, Some(("login failed".into(), true))),
                3 => assert!(
                    app.status
                        .as_ref()
                        .is_some_and(|(message, error)| *error && message.contains("expired"))
                ),
                _ => unreachable!(),
            }
        });
    }
    assert!(
        services
            .calls
            .lock()
            .unwrap()
            .contains(&"save-token".into())
    );
    let pixels = std::fs::read(dir.path().join("capture.png")).unwrap();
    services
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    with(&entity, cx, |app, window, cx| {
        app.settings
            .extra
            .insert("share_provider".into(), "s3".into());
        app.command(Command::Share, window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.status, Some(("service failed".into(), true)))
    });
    assert_eq!(
        std::fs::read(dir.path().join("capture.png")).unwrap(),
        pixels
    );
    with(&entity, cx, |app, window, cx| {
        app.graph_code = Some("OLD-CODE".into());
        app.command(Command::ConnectGraphDevice, window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!(app.graph_code.is_none());
        assert_eq!(app.status, Some(("service failed".into(), true)));
    });
    with(&entity, cx, |app, window, cx| {
        app.sharepoint_query = "Test".into();
        app.command(Command::FindSharePointSites, window, cx);
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert_eq!(app.settings_message, Some(("service failed".into(), true)))
    });
    services
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    services.login.store(4, std::sync::atomic::Ordering::SeqCst);
    with(&entity, cx, |app, window, cx| {
        app.command(Command::FindSharePointSites, window, cx)
    });
    cx.run_until_parked();
    with(&entity, cx, |app, window, cx| {
        assert!(app.sharepoint_sites.is_empty());
        assert_eq!(
            app.settings_message,
            Some(("No sites found.".into(), false))
        );
        app.command(
            Command::ChooseSharePointSite("test-site".into()),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    with(&entity, cx, |app, _, _| {
        assert!(app.sharepoint_drives.is_empty());
        assert!(
            app.settings_message
                .as_ref()
                .is_some_and(|(message, error)| !error && message.contains("No document"))
        );
    });
}

#[gpui::test]
fn native_rendered_settings_fields_round_trip_through_save_and_conf_parser(
    cx: &mut TestAppContext,
) {
    let (dir, entity, cx) = fixture(cx);
    let fields = [
        (super::Field::Hotkey, "Ctrl+Shift+F9"),
        (super::Field::DefaultColor, "#0088ff"),
        (super::Field::DefaultStroke, "7"),
        (super::Field::DefaultTextSize, "32"),
        (super::Field::DefaultCornerRadius, "18"),
        (super::Field::DefaultFadeHeight, "80"),
        (super::Field::DefaultVideoBlurStrength, "20"),
        (super::Field::CaptureDelay, "2"),
        (super::Field::Countdown, "3"),
        (super::Field::QuickTimeout, "8"),
        (super::Field::GifFps, "10"),
        (super::Field::GifWidth, "640"),
        (super::Field::Extra("share_expiry_days"), "2"),
        (super::Field::Extra("s3_endpoint"), "https://example.test"),
        (super::Field::Extra("s3_bucket"), "test-bucket"),
        (super::Field::Extra("s3_region"), "us-east-1"),
        (super::Field::Extra("s3_access_key"), "test-access"),
        (super::Field::Extra("s3_secret_key"), "test-secret"),
        (super::Field::Extra("azure_account"), "testaccount"),
        (super::Field::Extra("azure_container"), "test-container"),
        (super::Field::Extra("azure_key"), "test-key"),
        (super::Field::Extra("graph_client_id"), "test-client"),
        (
            super::Field::Extra("ai_endpoint"),
            "https://example.test/v1",
        ),
        (super::Field::Extra("ai_model"), "test-model"),
        (super::Field::Extra("ai_api_key"), "test-api-key"),
    ];
    for (field, value) in fields {
        with(&entity, cx, |app, window, cx| {
            app.command(Command::Settings, window, cx);
            app.command(Command::EditField(field, "Settings value"), window, cx);
            let input = app.input.as_mut().unwrap();
            input.value = value.into();
            input.cursor = input.value.len();
            app.submit_input(window, cx);
            assert_eq!(app.field(field), value);
            app.command(Command::SaveSettings, window, cx);
            assert!(
                app.dialog.is_none(),
                "{field:?}: {:?}",
                app.settings_message
            );
        });
        cx.run_until_parked();
        let saved = Settings::from_conf_str(
            &std::fs::read_to_string(dir.path().join("wondershot.conf")).unwrap(),
        );
        with(&entity, cx, |app, _, _| {
            let original = std::mem::replace(&mut app.settings, saved);
            assert_eq!(app.field(field), value, "{field:?}");
            app.settings = original;
        });
    }
}
