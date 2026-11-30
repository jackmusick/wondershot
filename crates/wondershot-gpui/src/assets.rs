use gpui::{AssetSource, SharedString};
use std::borrow::Cow;

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "select" => include_bytes!("../assets/icons/select.svg"),
            "arrow" => include_bytes!("../assets/icons/arrow.svg"),
            "line" => include_bytes!("../assets/icons/line.svg"),
            "rect" => include_bytes!("../assets/icons/rect.svg"),
            "ellipse" => include_bytes!("../assets/icons/ellipse.svg"),
            "freehand" => include_bytes!("../assets/icons/freehand.svg"),
            "highlight" => include_bytes!("../assets/icons/highlight.svg"),
            "text" => include_bytes!("../assets/icons/text.svg"),
            "step" => include_bytes!("../assets/icons/step.svg"),
            "pixelate" => include_bytes!("../assets/icons/pixelate.svg"),
            "blur" => include_bytes!("../assets/icons/blur.svg"),
            "crop" => include_bytes!("../assets/icons/crop.svg"),
            "cutout-v" => include_bytes!("../assets/icons/cutout-v.svg"),
            "cutout-h" => include_bytes!("../assets/icons/cutout-h.svg"),
            "capture" => include_bytes!("../assets/icons/capture.svg"),
            "import" => include_bytes!("../assets/icons/import.svg"),
            "camera" => include_bytes!("../assets/icons/camera.svg"),
            "settings" => include_bytes!("../assets/icons/settings.svg"),
            "share" => include_bytes!("../assets/icons/share.svg"),
            "undo" => include_bytes!("../assets/icons/undo.svg"),
            "redo" => include_bytes!("../assets/icons/redo.svg"),
            "sparkle" => include_bytes!("../assets/icons/sparkle.svg"),
            "screenshot" => include_bytes!("../assets/icons/screenshot.svg"),
            "trim" => include_bytes!("../assets/icons/trim.svg"),
            "cut" => include_bytes!("../assets/icons/cut.svg"),
            "save" => include_bytes!("../assets/icons/save.svg"),
            "gif" => include_bytes!("../assets/icons/gif.svg"),
            "delete" => include_bytes!("../assets/icons/delete.svg"),
            "apply" => include_bytes!("../assets/icons/apply.svg"),
            "more" => include_bytes!("../assets/icons/more.svg"),
            "chevron-down" => include_bytes!("../assets/icons/chevron-down.svg"),
            "minimize" => include_bytes!("../assets/icons/minimize.svg"),
            "maximize" => include_bytes!("../assets/icons/maximize.svg"),
            "close" => include_bytes!("../assets/icons/close.svg"),
            "align-left" => include_bytes!("../assets/icons/align-left.svg"),
            "align-center" => include_bytes!("../assets/icons/align-center.svg"),
            "align-right" => include_bytes!("../assets/icons/align-right.svg"),
            "pin" => include_bytes!("../assets/icons/pin.svg"),
            "play" => include_bytes!("../assets/icons/play.svg"),
            "pause" => include_bytes!("../assets/icons/pause.svg"),
            "stop" => include_bytes!("../assets/icons/stop.svg"),
            "record" => include_bytes!("../assets/icons/record.svg"),
            "check" => include_bytes!("../assets/icons/check.svg"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

pub fn install_fonts(cx: &gpui::App) -> gpui::Result<()> {
    cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../assets/Inter.ttf")),
        Cow::Borrowed(include_bytes!("../assets/JetBrainsMono.ttf")),
    ])
}
