//! Native video playback and editing support for the GPUI application.
//!
//! The display path deliberately uses the bundled/system FFmpeg executable
//! instead of a Rust decoder binding: it gives GPUI an ordinary [`RgbaImage`]
//! to render, keeps this crate portable, and does not require ALSA headers on
//! Linux. Audio is delegated to FFmpeg's optional `ffplay` companion. Missing
//! audio support never prevents video frames from playing.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::Instant,
};

use image::RgbaImage;
use wondershot_core::{ffmpeg, paths, video as core_video};

pub use wondershot_core::video::Redaction as VideoRedaction;

const DRAFT_HEADER: &str = "WONDERSHOT_VIDEO_DRAFT=1";
const MAX_FRAME_PIXELS: u64 = 64 * 1024 * 1024;

/// Video information collected before a session is opened.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoMetadata {
    pub width: u32,
    pub height: u32,
    pub duration_secs: f64,
    pub fps: f64,
    pub has_audio: bool,
}

/// An RGBA frame ready for conversion to GPUI's `RenderImage`.
#[derive(Debug)]
pub struct DecodedFrame {
    pub position_secs: f64,
    pub image: RgbaImage,
}

/// A sequential FFmpeg decoder for smooth playback. It is `Send`, so a GPUI
/// background task can own it and send completed [`DecodedFrame`] values back
/// to the UI. Scrubbing creates a replacement stream at the new position.
pub struct VideoFrameStream {
    metadata: VideoMetadata,
    start_secs: f64,
    frame_index: u64,
    child: Child,
    stdout: ChildStdout,
    closed: bool,
}

impl VideoFrameStream {
    pub fn open(source: &Path, metadata: &VideoMetadata, start_secs: f64) -> Result<Self, String> {
        let start_secs = clamp_position(start_secs, metadata.duration_secs);
        let mut child = Command::new(ffmpeg::find_ffmpeg()?)
            .args(["-v", "error", "-ss"])
            .arg(format!("{start_secs:.6}"))
            .arg("-i")
            .arg(source)
            .args([
                "-map", "0:v:0", "-an", "-sn", "-vsync", "0", "-f", "rawvideo", "-pix_fmt", "rgba",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not start ffmpeg frame decoder: {error}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or("ffmpeg frame decoder has no stdout")?;
        Ok(Self {
            metadata: metadata.clone(),
            start_secs,
            frame_index: 0,
            child,
            stdout,
            closed: false,
        })
    }

    /// Block until the next decoded display frame is available. `Ok(None)` is
    /// the normal end-of-video signal, not a decoder error.
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame>, String> {
        if self.closed {
            return Ok(None);
        }
        let expected = self.metadata.width as usize * self.metadata.height as usize * 4;
        let mut bytes = vec![0; expected];
        match self.stdout.read_exact(&mut bytes) {
            Ok(()) => {
                let position_secs = (self.start_secs + self.frame_index as f64 / self.metadata.fps)
                    .min(self.metadata.duration_secs);
                self.frame_index += 1;
                let image = RgbaImage::from_raw(self.metadata.width, self.metadata.height, bytes)
                    .ok_or("ffmpeg returned an invalid RGBA video frame")?;
                Ok(Some(DecodedFrame {
                    position_secs,
                    image,
                }))
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                self.closed = true;
                let status = self.child.wait().map_err(|error| error.to_string())?;
                if status.success() {
                    Ok(None)
                } else {
                    Err("ffmpeg frame decoder stopped unexpectedly".into())
                }
            }
            Err(error) => Err(format!("could not read decoded video frame: {error}")),
        }
    }

    pub fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for VideoFrameStream {
    fn drop(&mut self) {
        self.close();
    }
}

/// Audio is optional because the app must remain usable on hosts without an
/// audio device or `ffplay` (notably minimal Linux/Flatpak environments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioBackend {
    None,
    Ffplay(PathBuf),
    Unavailable(String),
}

/// A lightweight native playback clock. Decode calls are intentionally
/// synchronous so callers can run them on GPUI's background executor and
/// install the resulting image on the UI thread.
pub struct VideoSession {
    source: PathBuf,
    metadata: VideoMetadata,
    position_secs: f64,
    playing: bool,
    clock: Option<Instant>,
    audio_backend: AudioBackend,
    audio_child: Option<Child>,
    volume_percent: u8,
}

impl VideoSession {
    pub fn open(source: impl Into<PathBuf>) -> Result<Self, String> {
        let source = source.into();
        let metadata = probe(&source)?;
        let audio_backend = if metadata.has_audio {
            find_ffplay()
                .map(AudioBackend::Ffplay)
                .unwrap_or_else(AudioBackend::Unavailable)
        } else {
            AudioBackend::None
        };
        Ok(Self {
            source,
            metadata,
            position_secs: 0.0,
            playing: false,
            clock: None,
            audio_backend,
            audio_child: None,
            volume_percent: 100,
        })
    }

    pub fn metadata(&self) -> &VideoMetadata {
        &self.metadata
    }

    pub fn source(&self) -> &Path {
        &self.source
    }

    pub fn position_secs(&self) -> f64 {
        self.position_secs
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn audio_backend(&self) -> &AudioBackend {
        &self.audio_backend
    }

    pub fn set_volume_percent(&mut self, volume_percent: u8) {
        self.volume_percent = volume_percent.min(100);
        if self.playing {
            self.restart_audio();
        }
    }

    pub fn play(&mut self) {
        self.tick();
        if self.position_secs >= self.metadata.duration_secs {
            self.position_secs = 0.0;
        }
        if !self.playing {
            self.playing = true;
            self.clock = Some(Instant::now());
            self.start_audio();
        }
    }

    pub fn pause(&mut self) {
        self.tick();
        self.playing = false;
        self.clock = None;
        self.stop_audio();
    }

    /// Clamp and move the playhead. A running audio process restarts at the
    /// requested position because `ffplay` has no stable programmatic pause /
    /// seek API across all supported platforms.
    pub fn seek(&mut self, position_secs: f64) {
        self.position_secs = clamp_position(position_secs, self.metadata.duration_secs);
        self.clock = self.playing.then(Instant::now);
        if self.playing {
            self.restart_audio();
        }
    }

    /// Advance the playback clock and return the current position when it
    /// changed. A caller normally schedules this at the display refresh rate,
    /// then decodes the returned position in a background task.
    pub fn tick(&mut self) -> Option<f64> {
        if !self.playing {
            return None;
        }
        let elapsed = self.clock.replace(Instant::now())?.elapsed().as_secs_f64();
        let previous = self.position_secs;
        self.position_secs = (self.position_secs + elapsed).min(self.metadata.duration_secs);
        if self.position_secs >= self.metadata.duration_secs {
            self.playing = false;
            self.clock = None;
            self.stop_audio();
        }
        (self.position_secs != previous).then_some(self.position_secs)
    }

    pub fn decode_current_frame(&self) -> Result<DecodedFrame, String> {
        decode_frame(&self.source, &self.metadata, self.position_secs)
    }

    pub fn decode_frame_at(&self, position_secs: f64) -> Result<DecodedFrame, String> {
        decode_frame(
            &self.source,
            &self.metadata,
            clamp_position(position_secs, self.metadata.duration_secs),
        )
    }

    /// Start a sequential decoder at the current playhead. Keep the returned
    /// stream on a background task for normal playback; use
    /// [`Self::decode_frame_at`] for one-off scrubbing previews.
    pub fn frame_stream(&self) -> Result<VideoFrameStream, String> {
        VideoFrameStream::open(&self.source, &self.metadata, self.position_secs)
    }

    /// Stop child audio and release every session-owned resource. It is safe to
    /// call more than once; [`Drop`] also calls this as a final safeguard.
    pub fn close(&mut self) {
        self.playing = false;
        self.clock = None;
        self.stop_audio();
    }

    fn restart_audio(&mut self) {
        self.stop_audio();
        self.start_audio();
    }

    fn start_audio(&mut self) {
        let AudioBackend::Ffplay(player) = &self.audio_backend else {
            return;
        };
        let child = Command::new(player)
            .args(["-v", "error", "-nodisp", "-autoexit", "-vn", "-ss"])
            .arg(format!("{:.3}", self.position_secs))
            .arg("-volume")
            .arg(self.volume_percent.to_string())
            .arg(&self.source)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(child) => self.audio_child = Some(child),
            Err(error) => {
                self.audio_backend =
                    AudioBackend::Unavailable(format!("could not start ffplay audio: {error}"));
            }
        }
    }

    fn stop_audio(&mut self) {
        if let Some(mut child) = self.audio_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Persisted editable blur state. The compact line format keeps the GPUI
/// crate dependency-free and makes corrupt / newer drafts safely ignorable.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoDraft {
    pub blur: i64,
    pub redactions: Vec<VideoRedaction>,
}

impl Default for VideoDraft {
    fn default() -> Self {
        Self {
            blur: 30,
            redactions: Vec::new(),
        }
    }
}

impl VideoDraft {
    pub fn load(video: &Path) -> Result<Option<Self>, String> {
        let path = draft_path(video);
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("could not read video draft: {error}")),
        };
        if raw.trim_start().starts_with('{') {
            let doc: wondershot_core::video::DraftDocument = serde_json::from_str(&raw)
                .map_err(|error| format!("could not read video draft: {error}"))?;
            if doc.version != 1 {
                return Err("This video draft was written by a newer version of WonderShot".into());
            }
            let draft = Self {
                blur: doc.blur,
                redactions: doc.redactions,
            };
            validate_draft(&draft)?;
            return Ok(Some(draft));
        }
        let mut lines = raw.lines();
        if lines.next() != Some(DRAFT_HEADER) {
            return Ok(None);
        }
        let mut draft = Self::default();
        for line in lines {
            if let Some(blur) = line.strip_prefix("blur=") {
                draft.blur = parse_i64(blur)
                    .filter(|value| (1..=60).contains(value))
                    .unwrap_or(30);
            } else if let Some(row) = line.strip_prefix("redaction=") {
                let values: Vec<_> = row.split(',').collect();
                if values.len() != 7 {
                    continue;
                }
                let parsed = (
                    parse_i64(values[0]),
                    parse_i64(values[1]),
                    parse_i64(values[2]),
                    parse_i64(values[3]),
                    parse_f64(values[4]),
                    parse_f64(values[5]),
                    parse_optional_i64(values[6]),
                );
                if let (Some(x), Some(y), Some(w), Some(h), Some(start), Some(end), blur) = parsed
                    && valid_redaction(x, y, w, h, start, end, blur)
                {
                    draft.redactions.push(VideoRedaction {
                        x,
                        y,
                        w,
                        h,
                        start,
                        end,
                        blur,
                    });
                }
            }
        }
        Ok(Some(draft))
    }

    pub fn save(&self, video: &Path) -> Result<(), String> {
        validate_draft(self)?;
        wondershot_core::video::save_draft(
            video,
            &wondershot_core::video::DraftDocument {
                version: 1,
                blur: self.blur,
                redactions: self.redactions.clone(),
            },
            false,
        )
    }

    pub fn clear(video: &Path) -> Result<(), String> {
        match fs::remove_file(draft_path(video)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("could not remove video draft: {error}")),
        }
    }
}

/// Undo/redo state for editable video blur drafts. The convenience methods
/// save the selected state immediately, so closing and reopening a GPUI video
/// editor never loses the last accepted redaction change.
#[derive(Debug, Clone)]
pub struct VideoDraftHistory {
    current: VideoDraft,
    undo: Vec<VideoDraft>,
    redo: Vec<VideoDraft>,
    limit: usize,
}

impl VideoDraftHistory {
    pub fn load(video: &Path) -> Result<Self, String> {
        Ok(Self::new(VideoDraft::load(video)?.unwrap_or_default()))
    }

    pub fn new(current: VideoDraft) -> Self {
        Self {
            current,
            undo: Vec::new(),
            redo: Vec::new(),
            limit: 100,
        }
    }

    pub fn current(&self) -> &VideoDraft {
        &self.current
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn replace(&mut self, draft: VideoDraft) -> Result<bool, String> {
        validate_draft(&draft)?;
        if draft == self.current {
            return Ok(false);
        }
        self.undo.push(std::mem::replace(&mut self.current, draft));
        if self.undo.len() > self.limit {
            self.undo.remove(0);
        }
        self.redo.clear();
        Ok(true)
    }

    pub fn replace_and_save(&mut self, video: &Path, draft: VideoDraft) -> Result<bool, String> {
        let mut next = self.clone();
        if !next.replace(draft)? {
            return Ok(false);
        }
        next.current.save(video)?;
        *self = next;
        Ok(true)
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo
            .push(std::mem::replace(&mut self.current, previous));
        true
    }

    pub fn undo_and_save(&mut self, video: &Path) -> Result<bool, String> {
        let mut next = self.clone();
        if !next.undo() {
            return Ok(false);
        }
        next.current.save(video)?;
        *self = next;
        Ok(true)
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.current, next));
        true
    }

    pub fn redo_and_save(&mut self, video: &Path) -> Result<bool, String> {
        let mut next = self.clone();
        if !next.redo() {
            return Ok(false);
        }
        next.current.save(video)?;
        *self = next;
        Ok(true)
    }
}

pub use wondershot_core::video::draft_path;

/// Decode a first frame and downscale it for a library/card thumbnail. Like
/// every decoder helper this is blocking and belongs on a background executor.
pub fn thumbnail(source: &Path, max_width: u32) -> Result<RgbaImage, String> {
    if max_width == 0 {
        return Err("thumbnail width must be greater than zero".into());
    }
    let metadata = probe(source)?;
    let image = decode_frame(source, &metadata, 0.0)?.image;
    Ok(if image.width() > max_width {
        image::imageops::thumbnail(
            &image,
            max_width,
            ((u64::from(image.height()) * u64::from(max_width)) / u64::from(image.width())).max(1)
                as u32,
        )
    } else {
        image
    })
}

/// Blocking video-editing operations. Call these from GPUI's background
/// executor; each successful operation atomically publishes a new library
/// file and never changes the source recording.
#[derive(Debug, Clone)]
pub struct VideoEditor {
    library_dir: PathBuf,
}

impl VideoEditor {
    pub fn new(library_dir: impl Into<PathBuf>) -> Self {
        Self {
            library_dir: library_dir.into(),
        }
    }

    pub fn grab_frame(&self, source: &Path, position_secs: f64) -> Result<PathBuf, String> {
        if !position_secs.is_finite() || position_secs < 0.0 {
            return Err("select a valid frame position".into());
        }
        let name = core_video::frame_name(&file_name(source)?);
        self.render(&name, |temporary| {
            core_video::build_frame_grab_args(
                &source.to_string_lossy(),
                position_secs,
                &temporary.to_string_lossy(),
            )
        })
    }

    pub fn apply_blur(
        &self,
        source: &Path,
        redactions: &[VideoRedaction],
        blur: i64,
    ) -> Result<PathBuf, String> {
        if redactions.is_empty()
            || !(1..=60).contains(&blur)
            || redactions
                .iter()
                .any(|r| !valid_redaction(r.x, r.y, r.w, r.h, r.start, r.end, r.blur))
        {
            return Err("supply at least one valid blur redaction".into());
        }
        let stem = source
            .file_stem()
            .ok_or("video has no filename")?
            .to_string_lossy();
        let ext = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let extension = if matches!(ext.as_str(), "mp4" | "m4v" | "mov") {
            ext
        } else {
            "mp4".into()
        };
        let name = format!("{stem}-redacted.{extension}");
        self.render(&name, |temporary| {
            core_video::build_blur_args(
                &source.to_string_lossy(),
                redactions,
                blur,
                &temporary.to_string_lossy(),
            )
        })
    }

    pub fn export_gif(
        &self,
        source: &Path,
        fps: i64,
        max_width: i64,
        start: Option<f64>,
        end: Option<f64>,
    ) -> Result<PathBuf, String> {
        if fps <= 0
            || max_width <= 0
            || matches!((start, end), (Some(a), Some(b)) if !a.is_finite() || !b.is_finite() || a < 0.0 || b <= a)
        {
            return Err("select a valid GIF range".into());
        }
        let name = core_video::gif_name(&file_name(source)?);
        self.render(&name, |temporary| {
            core_video::build_gif_args(
                &source.to_string_lossy(),
                &temporary.to_string_lossy(),
                fps,
                max_width,
                start,
                end,
            )
        })
    }

    pub fn trim(
        &self,
        source: &Path,
        start: f64,
        end: f64,
        reencode: bool,
    ) -> Result<PathBuf, String> {
        valid_range(start, end)?;
        let name = core_video::trimmed_name(&file_name(source)?, reencode);
        self.render(&name, |temporary| {
            core_video::build_trim_args(
                &source.to_string_lossy(),
                start,
                end,
                &temporary.to_string_lossy(),
                reencode,
                "libx264",
            )
        })
    }

    pub fn cut(&self, source: &Path, start: f64, end: f64) -> Result<PathBuf, String> {
        valid_range(start, end)?;
        let stem = source
            .file_stem()
            .ok_or("video has no filename")?
            .to_string_lossy();
        let name = format!("{stem}-cut.mp4");
        self.render(&name, |temporary| {
            core_video::build_cut_args(
                &source.to_string_lossy(),
                start,
                end,
                &temporary.to_string_lossy(),
            )
        })
    }

    fn render(
        &self,
        output_name: &str,
        args: impl FnOnce(&Path) -> Vec<String>,
    ) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.library_dir)
            .map_err(|error| format!("could not create library directory: {error}"))?;
        let rendering = self.library_dir.join(".rendering");
        fs::create_dir_all(&rendering)
            .map_err(|error| format!("could not create rendering directory: {error}"))?;
        // Keep the final extension so FFmpeg can select its output muxer.
        let output_path = Path::new(output_name);
        let stem = output_path
            .file_stem()
            .unwrap_or_else(|| std::ffi::OsStr::new("video"))
            .to_string_lossy();
        let extension = output_path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let temporary =
            rendering.join(format!(".{stem}.{}.partial{extension}", std::process::id()));
        let _ = fs::remove_file(&temporary);
        let output = Command::new(ffmpeg::find_ffmpeg()?)
            .args(args(&temporary))
            .output()
            .map_err(|error| format!("could not start ffmpeg: {error}"))?;
        if !output.status.success() || !temporary.is_file() {
            let _ = fs::remove_file(&temporary);
            return Err(format!("ffmpeg failed: {}", stderr_tail(&output.stderr)));
        }
        for _ in 0..64 {
            let target = paths::unique_path(&self.library_dir, output_name);
            match fs::hard_link(&temporary, &target) {
                Ok(()) => {
                    let _ = fs::remove_file(&temporary);
                    return Ok(target);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    let _ = fs::remove_file(&temporary);
                    return Err(format!("could not publish video render: {error}"));
                }
            }
        }
        let _ = fs::remove_file(&temporary);
        Err("could not reserve a unique output filename".into())
    }
}

pub fn probe(source: &Path) -> Result<VideoMetadata, String> {
    if !source.is_file() {
        return Err(format!("video file does not exist: {}", source.display()));
    }
    let probe = find_ffprobe()?;
    let output = Command::new(probe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type,width,height,r_frame_rate",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(source)
        .output()
        .map_err(|error| format!("could not start ffprobe: {error}"))?;
    if !output.status.success() {
        return Err(format!("ffprobe failed: {}", stderr_tail(&output.stderr)));
    }
    let mut width = None;
    let mut height = None;
    let mut duration = None;
    let mut fps = None;
    let mut has_audio = false;
    let mut in_video = false;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (key, value) {
            ("codec_type", "video") => in_video = true,
            ("codec_type", "audio") => has_audio = true,
            ("width", value) if in_video && width.is_none() => width = value.parse().ok(),
            ("height", value) if in_video && height.is_none() => height = value.parse().ok(),
            ("r_frame_rate", value) if in_video && fps.is_none() => fps = parse_rate(value),
            ("duration", value) => duration = parse_f64(value),
            _ => {}
        }
    }
    let (width, height) = (
        width.ok_or("video stream has no width")?,
        height.ok_or("video stream has no height")?,
    );
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_FRAME_PIXELS {
        return Err("video dimensions are unsupported".into());
    }
    let duration_secs = duration
        .filter(|value| value.is_finite() && *value >= 0.0)
        .ok_or("video has no valid duration")?;
    Ok(VideoMetadata {
        width,
        height,
        duration_secs,
        fps: fps.unwrap_or(30.0),
        has_audio,
    })
}

fn decode_frame(
    source: &Path,
    metadata: &VideoMetadata,
    position_secs: f64,
) -> Result<DecodedFrame, String> {
    let position_secs = clamp_position(position_secs, metadata.duration_secs);
    let output = Command::new(ffmpeg::find_ffmpeg()?)
        .args(["-v", "error", "-i"])
        .arg(source)
        .args([
            "-ss",
            &format!("{position_secs:.6}"),
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .output()
        .map_err(|error| format!("could not start ffmpeg: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg could not decode a video frame: {}",
            stderr_tail(&output.stderr)
        ));
    }
    let expected = metadata.width as usize * metadata.height as usize * 4;
    if output.stdout.len() != expected {
        return Err("ffmpeg returned an incomplete video frame".into());
    }
    let image = RgbaImage::from_raw(metadata.width, metadata.height, output.stdout)
        .ok_or("ffmpeg returned an invalid RGBA video frame")?;
    Ok(DecodedFrame {
        position_secs,
        image,
    })
}

fn find_ffprobe() -> Result<PathBuf, String> {
    companion("ffprobe").ok_or_else(|| "ffprobe not found beside ffmpeg or on PATH".into())
}

fn find_ffplay() -> Result<PathBuf, String> {
    companion("ffplay").ok_or_else(|| "ffplay is unavailable; video will play without audio".into())
}

fn companion(name: &str) -> Option<PathBuf> {
    let extension = if cfg!(target_os = "windows") {
        ".exe"
    } else {
        ""
    };
    let executable = format!("{name}{extension}");
    ffmpeg::find_ffmpeg()
        .ok()
        .and_then(|ffmpeg| ffmpeg.parent().map(|parent| parent.join(&executable)))
        .filter(|path| path.is_file())
        .or_else(|| {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|path| path.join(&executable))
                    .find(|path| path.is_file())
            })
        })
}

fn clamp_position(position: f64, duration: f64) -> f64 {
    if position.is_finite() {
        position.clamp(0.0, duration)
    } else {
        0.0
    }
}

fn valid_range(start: f64, end: f64) -> Result<(), String> {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        Err("select a valid video range".into())
    } else {
        Ok(())
    }
}

fn valid_redaction(
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    start: f64,
    end: f64,
    blur: Option<i64>,
) -> bool {
    x >= 0
        && y >= 0
        && w >= 4
        && h >= 4
        && start.is_finite()
        && end.is_finite()
        && start >= 0.0
        && end > start
        && blur.is_none_or(|value| (1..=60).contains(&value))
}

fn validate_draft(draft: &VideoDraft) -> Result<(), String> {
    if !(1..=60).contains(&draft.blur)
        || draft.redactions.iter().any(|redaction| {
            !valid_redaction(
                redaction.x,
                redaction.y,
                redaction.w,
                redaction.h,
                redaction.start,
                redaction.end,
                redaction.blur,
            )
        })
    {
        Err("video draft contains an invalid blur or redaction".into())
    } else {
        Ok(())
    }
}

fn parse_i64(value: &str) -> Option<i64> {
    value.parse().ok()
}
fn parse_f64(value: &str) -> Option<f64> {
    value.parse().ok().filter(|value: &f64| value.is_finite())
}
fn parse_optional_i64(value: &str) -> Option<i64> {
    (!value.is_empty()).then(|| parse_i64(value)).flatten()
}

fn parse_rate(value: &str) -> Option<f64> {
    let (numerator, denominator) = value.split_once('/')?;
    let numerator: f64 = numerator.parse().ok()?;
    let denominator: f64 = denominator.parse().ok()?;
    (denominator > 0.0).then_some(numerator / denominator)
}

fn file_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "video has no filename".into())
}

fn stderr_tail(stderr: &[u8]) -> String {
    let rendered = String::from_utf8_lossy(stderr);
    let tail = rendered.lines().rev().take(4).collect::<Vec<_>>();
    let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
    if tail.is_empty() {
        "unknown ffmpeg error".into()
    } else {
        tail
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path) -> PathBuf {
        let path = dir.join("source.mp4");
        let output = Command::new(ffmpeg::find_ffmpeg().unwrap())
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x36:rate=10:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=8000:duration=1",
                "-shortest",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        path
    }

    #[test]
    fn generated_video_probes_decodes_and_edits() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture(dir.path());
        let mut session = VideoSession::open(&source).unwrap();
        assert_eq!(
            (session.metadata().width, session.metadata().height),
            (64, 36)
        );
        assert!(session.metadata().has_audio);
        let frame = session.decode_frame_at(0.5).unwrap();
        assert_eq!(frame.image.dimensions(), (64, 36));
        assert_eq!(thumbnail(&source, 32).unwrap().dimensions(), (32, 18));
        let mut stream = session.frame_stream().unwrap();
        let streamed = stream.next_frame().unwrap().unwrap();
        assert_eq!(streamed.image.dimensions(), (64, 36));
        stream.close();
        session.play();
        assert!(session.is_playing());
        session.pause();
        assert!(!session.is_playing());
        let editor = VideoEditor::new(dir.path());
        let frame_path = editor.grab_frame(&source, 0.5).unwrap();
        assert!(frame_path.is_file());
        let trimmed = editor.trim(&source, 0.1, 0.7, true).unwrap();
        assert!(probe(&trimmed).unwrap().duration_secs > 0.4);
        let redacted = editor
            .apply_blur(
                &source,
                &[VideoRedaction {
                    x: 4,
                    y: 4,
                    w: 20,
                    h: 16,
                    start: 0.2,
                    end: 0.8,
                    blur: Some(6),
                }],
                12,
            )
            .unwrap();
        assert!(probe(&redacted).unwrap().has_audio);
        let gif = editor
            .export_gif(&source, 5, 32, Some(0.1), Some(0.7))
            .unwrap();
        assert!(gif.is_file());
        let cut = editor.cut(&source, 0.3, 0.5).unwrap();
        assert!(probe(&cut).unwrap().duration_secs > 0.5);
    }

    #[test]
    fn draft_round_trip_and_invalid_rows_are_safe() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("clip.mp4");
        let draft = VideoDraft {
            blur: 16,
            redactions: vec![VideoRedaction {
                x: 4,
                y: 6,
                w: 20,
                h: 12,
                start: 0.2,
                end: 0.8,
                blur: Some(8),
            }],
        };
        draft.save(&video).unwrap();
        assert_eq!(VideoDraft::load(&video).unwrap(), Some(draft));
        fs::write(
            draft_path(&video),
            format!("{DRAFT_HEADER}\nredaction=nope\n"),
        )
        .unwrap();
        assert_eq!(
            VideoDraft::load(&video).unwrap().unwrap().redactions,
            Vec::new()
        );
        VideoDraft::clear(&video).unwrap();
        assert_eq!(VideoDraft::load(&video).unwrap(), None);
    }

    #[test]
    fn draft_history_undo_redo_persists_each_selected_state() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("clip.mp4");
        let first = VideoDraft::default();
        let mut second = first.clone();
        second.blur = 14;
        let mut history = VideoDraftHistory::new(first.clone());
        assert!(history.replace_and_save(&video, second.clone()).unwrap());
        assert_eq!(VideoDraft::load(&video).unwrap(), Some(second));
        assert!(history.undo_and_save(&video).unwrap());
        assert_eq!(VideoDraft::load(&video).unwrap(), Some(first.clone()));
        assert!(history.redo_and_save(&video).unwrap());
        assert_eq!(
            VideoDraft::load(&video).unwrap(),
            Some(history.current().clone())
        );
    }

    #[test]
    fn streaming_decoder_can_move_to_a_background_worker() {
        fn assert_send<T: Send>() {}
        assert_send::<VideoFrameStream>();
    }
}
