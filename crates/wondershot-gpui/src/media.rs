use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::RenderImage;
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use wondershot_core::{clipboard, library, paths, settings::Settings, sidecar};

pub struct Entry {
    pub capture: library::Capture,
    pub thumbnail: Option<Arc<RenderImage>>,
}

pub fn render_image(mut rgba: RgbaImage) -> Arc<RenderImage> {
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]))
}

pub fn preview(image: RgbaImage) -> Arc<RenderImage> {
    let (width, height) = image.dimensions();
    let scale = (3840.0 / f64::from(width)).min(2160.0 / f64::from(height));
    let image = if scale < 1.0 {
        image::imageops::thumbnail(
            &image,
            (f64::from(width) * scale).round().max(1.0) as u32,
            (f64::from(height) * scale).round().max(1.0) as u32,
        )
    } else {
        image
    };
    render_image(image)
}

pub fn entry(capture: library::Capture) -> Entry {
    let thumbnail = if capture.kind == library::CaptureKind::Image {
        image::open(&capture.path)
            .ok()
            .map(|img| render_image(img.thumbnail(376, 232).into_rgba8()))
    } else {
        crate::video::thumbnail(&capture.path, 376)
            .ok()
            .map(render_image)
    };
    Entry { capture, thumbnail }
}

pub fn pins_file(settings_path: &Path) -> PathBuf {
    settings_path.with_file_name("pins.json")
}

pub fn read_pins(settings_path: &Path) -> Vec<PathBuf> {
    fs::read(pins_file(settings_path))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn set_pins(settings_path: &Path, pins: &[PathBuf]) -> Result<(), String> {
    let target = pins_file(settings_path);
    let directory = target.parent().ok_or("Pin directory is unavailable")?;
    fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
    serde_json::to_writer(tmp.as_file_mut(), pins).map_err(|e| e.to_string())?;
    tmp.persist(target).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn scan(settings: &Settings, pins: &[PathBuf]) -> Vec<library::Capture> {
    let mut entries = library::scan(&settings.library_dirs());
    entries.sort_by_key(|entry| {
        pins.iter()
            .position(|path| *path == entry.path)
            .unwrap_or(usize::MAX)
    });
    let mut seen = std::collections::HashSet::new();
    entries.retain(|entry| seen.insert(entry.path.clone()));
    entries
}

pub fn watch(
    dirs: &[PathBuf],
) -> Result<(RecommendedWatcher, async_channel::Receiver<()>), String> {
    let (tx, rx) = async_channel::bounded(1);
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        if let Ok(event) = result
            && !event.kind.is_access()
            && event.paths.iter().any(|path| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| library::is_image_ext(ext) || library::is_video_ext(ext))
            })
        {
            let _ = tx.try_send(());
        }
    })
    .map_err(|e| e.to_string())?;
    for dir in dirs.iter().filter(|dir| dir.is_dir()) {
        watcher
            .watch(dir, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;
    }
    Ok((watcher, rx))
}

pub fn import(dir: &Path, paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut imported = Vec::new();
    for source in paths {
        let Some(capture) = library::from_path(source) else {
            continue;
        };
        if source.parent() == Some(dir) {
            imported.push(source.clone());
            continue;
        }
        if capture.kind == library::CaptureKind::Video {
            let name = format!("{}.mp4", capture.title);
            let target = paths::unique_path(dir, &name);
            let staging = tempfile::tempdir_in(dir).map_err(|e| e.to_string())?;
            let staged = staging.path().join("import.mp4");
            let program = wondershot_core::ffmpeg::find_ffmpeg()?;
            let status = std::process::Command::new(program)
                .args(wondershot_core::video::build_import_args(
                    &source.to_string_lossy(),
                    &staged.to_string_lossy(),
                ))
                .output()
                .map_err(|e| e.to_string())?;
            if !status.status.success() {
                return Err(String::from_utf8_lossy(&status.stderr).trim().to_string());
            }
            fs::hard_link(staged, &target).map_err(|e| e.to_string())?;
            imported.push(target);
        } else {
            let name = format!("{}.png", capture.title);
            let target = paths::unique_path(dir, &name);
            let image = image::open(source).map_err(|e| e.to_string())?.into_rgba8();
            let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
            encode_png(tmp.as_file_mut(), &image)?;
            tmp.persist_noclobber(&target).map_err(|e| e.to_string())?;
            imported.push(target);
        }
    }
    if imported.is_empty() {
        return Err("Choose a supported image or video file".into());
    }
    Ok(imported)
}

pub fn encode_png(writer: impl Write, image: &RgbaImage) -> Result<(), String> {
    image::codecs::png::PngEncoder::new(writer)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| e.to_string())
}

pub fn copy_image(path: &Path) -> Result<Option<arboard::Clipboard>, String> {
    let image = image::open(path).map_err(|e| e.to_string())?.into_rgba8();
    if cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let mut bytes = Vec::new();
        encode_png(&mut bytes, &image)?;
        if clipboard::copy_png(&bytes).unwrap_or(false) {
            return Ok(None);
        }
    }
    let mut native = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    native
        .set_image(arboard::ImageData {
            width: image.width() as usize,
            height: image.height() as usize,
            bytes: image.into_raw().into(),
        })
        .map_err(|e| e.to_string())?;
    Ok(Some(native))
}

pub fn copy_files(paths: &[PathBuf]) -> Result<Option<arboard::Clipboard>, String> {
    let mut native = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    native.set().file_list(paths).map_err(|e| e.to_string())?;
    Ok(Some(native))
}

pub fn trash(paths: &[PathBuf]) -> Result<(), String> {
    for path in paths {
        trash::delete(path)
            .map_err(|e| format!("Could not move {} to Trash: {e}", path.display()))?;
        for related in sidecar::related_files(path) {
            trash::delete(&related)
                .map_err(|e| format!("Could not move {} to Trash: {e}", related.display()))?;
        }
    }
    Ok(())
}

pub fn reveal(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn();
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn();
    #[cfg(target_os = "linux")]
    let result = open::that_detached(path.parent().unwrap_or(path));
    result.map(|_| ()).map_err(|e| e.to_string())
}
