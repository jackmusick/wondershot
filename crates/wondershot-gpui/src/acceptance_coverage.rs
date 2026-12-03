//! Compile-time inventory: adding a command/setting/number requires assigning
//! its acceptance case. Runtime validation rejects a missing or ignored case.
use super::super::{Command, Field, Number, Setting, SettingsChoice, SettingsTab};

#[allow(dead_code)]
fn command_case(command: &Command) -> &'static str {
    use Command::*;
    match command {
        CaptureMenu
        | Capture(_)
        | RequestCapturePermission
        | OpenCapturePermissionSettings
        | RefreshCapturePermission => {
            "native_capture_toolbar_hotkeys_targets_effects_and_permission_retry"
        }
        Record(_) | RecordToggle | RecordPause | RecordStop => {
            "native_recording_targets_countdown_cancel_pause_resume_stop_and_events"
        }
        Import | SaveAs | LibraryFolder | AddLibraryFolder | RemoveLibraryFolder(_) => {
            "native_save_as_import_and_folder_pickers_handle_accept_and_cancel"
        }
        Settings | SettingsTab(_) | SaveSettings | Toggle(_) | CloseDialog => {
            "native_settings_tabs_save_cancel_and_every_platform_toggle"
        }
        ChooseSetting(_) | SetChoice(_, _) | EditField(_, _) | ShowShortcuts | DismissQuick => {
            "native_settings_choices_fields_secrets_hotkey_errors_and_quick_bar"
        }
        Camera => "native_camera_button_open_frame_close_and_device_failure",
        Share
        | ConnectGraph
        | ConnectGraphDevice
        | DisconnectGraph
        | CopyGraphCode
        | FindSharePointSites
        | ChooseSharePointSite(_)
        | ChooseSharePointDrive(_, _)
        | UseOneDrive
        | UseSharePoint => {
            "native_share_microsoft_and_sharepoint_controls_use_test_services_and_preserve_edits"
        }
        Tool(_) | More => {
            "native_toolbar_buttons_dispatch_their_tools_and_overflow_retains_controls"
        }
        Undo | Redo => "native_every_image_tool_creates_real_saved_pixels_and_undo_redo",
        Ai(_) | TestAiConnection => {
            "native_ai_buttons_render_results_undo_and_surface_provider_failures"
        }
        ColorMenu | SetColor(_) | Align(_) => {
            "native_property_color_alignment_and_text_attributes_survive_reopening"
        }
        Nudge(_, _) | EditNumber(_) => "native_all_numeric_controls_clamp_and_reject_invalid_input",
        Rounded | Fade | Fit | Actual | ZoomIn | ZoomOut => {
            "native_effects_crop_cuts_and_zoom_commands_change_output_and_restore_with_undo"
        }
        RetrySave => {
            "native_failed_autosave_retains_edits_blocks_navigation_quit_and_batch_copy_then_retries"
        }
        Copy => "native_immediate_copy_waits_for_saved_pixels_and_failed_save_blocks_batch",
        Reveal | Trash => {
            "native_gallery_context_actions_reveal_trash_and_editor_delete_are_separate"
        }
        Pin => "native_gallery_click_multiselect_ranges_keyboard_and_pin_persist",
        Play
        | Seek(_)
        | Range
        | Gif
        | GifRange
        | AdjustTrim(_, _)
        | VideoBlur
        | ClearBlur
        | SelectBlur(_)
        | DeleteBlur => "native_video_play_seek_range_blur_layers_and_gif_options",
        Trim | Cut | Frame | ExportGif | ApplyBlur => {
            "native_video_output_buttons_render_blurs_before_frame_trim_cut_gif_and_apply"
        }
        CloseWindow | Quit => "native_window_close_and_quit_guard_active_recording",
    }
}

#[allow(dead_code)]
fn field_case(field: Field) -> &'static str {
    use Field::*;
    match field {
        Annotation => {
            "native_inline_text_caret_range_copy_cut_paste_unicode_commit_cancel_and_reedit"
        }
        Stroke
        | TextSize
        | CornerRadius
        | FadeHeight
        | CaptureDelay
        | Countdown
        | QuickTimeout
        | DefaultStroke
        | DefaultTextSize
        | DefaultCornerRadius
        | DefaultFadeHeight
        | DefaultVideoBlurStrength
        | GifFps
        | GifWidth
        | VideoBlurStrength
        | ExportGifFps
        | ExportGifWidth => "native_all_numeric_controls_clamp_and_reject_invalid_input",
        Hotkey | Library | DefaultColor | SharePointQuery | Extra(_) => {
            "native_settings_choices_fields_secrets_hotkey_errors_and_quick_bar"
        }
        Color => "native_property_color_alignment_and_text_attributes_survive_reopening",
        EditStart | EditEnd | BlurStart | BlurEnd | BlurX | BlurY | BlurWidth | BlurHeight
        | ExportGifStart | ExportGifEnd => {
            "native_video_numeric_geometry_timing_and_timeline_gestures"
        }
    }
}

#[allow(dead_code)]
fn number_case(number: Number) -> &'static str {
    match number {
        Number::Stroke
        | Number::TextSize
        | Number::CornerRadius
        | Number::FadeHeight
        | Number::CaptureDelay
        | Number::Countdown
        | Number::QuickTimeout
        | Number::GifFps
        | Number::GifWidth
        | Number::ExportGifFps
        | Number::ExportGifWidth
        | Number::DefaultStroke
        | Number::DefaultTextSize
        | Number::DefaultCornerRadius
        | Number::DefaultFadeHeight
        | Number::DefaultVideoBlurStrength
        | Number::VideoBlurStrength => "native_all_numeric_controls_clamp_and_reject_invalid_input",
    }
}
#[allow(dead_code)]
fn setting_case(setting: Setting) -> &'static str {
    match setting {
        Setting::Cursor
        | Setting::CopyAfterCapture
        | Setting::ShowAfterCapture
        | Setting::QuickActions
        | Setting::Mic
        | Setting::NoiseSuppression
        | Setting::CursorHalo
        | Setting::DarkTheme
        | Setting::PinOnTop
        | Setting::AutoShare
        | Setting::DefaultRounded
        | Setting::DefaultFade => "native_settings_tabs_save_cancel_and_every_platform_toggle",
    }
}
#[allow(dead_code)]
fn tab_case(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General
        | SettingsTab::Capture
        | SettingsTab::Recording
        | SettingsTab::Output
        | SettingsTab::Sharing
        | SettingsTab::Ai => "native_settings_tabs_save_cancel_and_every_platform_toggle",
    }
}
#[allow(dead_code)]
fn choice_case(choice: SettingsChoice) -> &'static str {
    match choice {
        SettingsChoice::Microphone | SettingsChoice::Camera | SettingsChoice::ShareProvider => {
            "native_settings_choices_fields_secrets_hotkey_errors_and_quick_bar"
        }
    }
}

#[allow(dead_code)]
fn tool_case(tool: crate::document::Tool) -> &'static str {
    use crate::document::Tool::*;
    match tool {
        Select => "native_corner_drag_works_with_drawing_tool_active_and_previews_before_release",
        Arrow | Line | Box | Ellipse | Pen | Highlight | Step | Pixelate | Blur => {
            "native_every_image_tool_creates_real_saved_pixels_and_undo_redo"
        }
        Text => "native_inline_text_caret_range_copy_cut_paste_unicode_commit_cancel_and_reedit",
        Crop | CutoutVertical | CutoutHorizontal => {
            "native_effects_crop_cuts_and_zoom_commands_change_output_and_restore_with_undo"
        }
    }
}

#[test]
fn every_control_contract_points_to_an_executable_acceptance_test() {
    let tests = include_str!("acceptance_tests.rs");
    for name in include_str!("acceptance_coverage.rs")
        .split('"')
        .filter(|name| {
            name.starts_with("native_") && name.len() > 8 && !name.contains(char::is_whitespace)
        })
    {
        assert!(
            tests.contains(&format!("fn {name}(")),
            "Control inventory references missing test {name}"
        );
    }
    assert!(
        !tests.contains("#[ignore"),
        "Ignored cases must be reported as release blockers, not counted as acceptance coverage"
    );
}
