//! File-backed, UI-independent still-image document model.
//!
//! Coordinates are source-image pixels.  The view owns pointer mapping and uses
//! this module for the durable model, hit testing and CPU export so a preview
//! and a saved image cannot drift apart.

use std::{
    collections::HashSet,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont, point};
use image::{ImageFormat, Rgba as ImageRgba, RgbaImage};
use wondershot_core::{
    editor::{self, Effects, Item, Transform},
    imageops, sidecar,
};

pub type Point = [f64; 2];
pub type Rect = [f64; 4];
pub type Rgba = [u8; 4];
pub type RgbaColor = Rgba;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Select,
    Arrow,
    Line,
    Box,
    Ellipse,
    Pen,
    Highlight,
    Text,
    Step,
    Pixelate,
    Blur,
    Crop,
    CutoutVertical,
    CutoutHorizontal,
}

/// Annotation defaults. `text` is deliberately here so a UI can use one
/// complete style object for the text prompt and for the resulting item.
#[derive(Debug, Clone, PartialEq)]
pub struct EditStyle {
    pub color: String,
    pub fill: Option<String>,
    pub width: i64,
    pub opacity: f32,
    pub text: String,
    pub family: String,
    pub point_size: i64,
    pub bold: bool,
    pub text_width: f64,
    pub align: String,
    pub step_number: Option<i64>,
    pub radius: f64,
    pub pixelate_block: i64,
    pub blur_radius: i64,
}

impl Default for EditStyle {
    fn default() -> Self {
        Self {
            color: "#ff3b30ff".into(),
            fill: None,
            width: 4,
            opacity: 1.0,
            text: String::new(),
            family: "sans-serif".into(),
            point_size: 24,
            bold: true,
            text_width: -1.0,
            align: "left".into(),
            step_number: None,
            radius: 16.0,
            pixelate_block: 14,
            blur_radius: 12,
        }
    }
}

#[derive(Clone)]
struct Snapshot {
    base: RgbaImage,
    items: Vec<Item>,
    effects: Effects,
    selection: Option<usize>,
}

/// A still image plus its editable WonderShot sidecar data.
///
/// Existing sidecars which contain unknown data are opened as their already
/// flattened image and marked read-only.  That is intentional: rewriting such
/// a file through a newer native editor must never discard future data.
pub struct Document {
    path: PathBuf,
    base: RgbaImage,
    items: Vec<Item>,
    effects: Effects,
    selection: Option<usize>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    write_blocked: Option<String>,
    flattened_fallback: bool,
    recover_metadata: bool,
    recovery_backup: OnceLock<PathBuf>,
}

/// Immutable drag-start data. Rendering intermediate positions never changes
/// the editable document, its undo stack, or the saved image.
pub struct SelectionDragPreview {
    base: RgbaImage,
    items: Vec<Item>,
    effects: Effects,
    selection: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SelectionEdit {
    Move(Point),
    Resize(Rect),
    Rotate(f64),
    Endpoint(usize, Point),
    ResizeLocal {
        size: Point,
        anchor: Point,
        corner: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SelectionControls {
    Box(Rect),
    Endpoints([Point; 2]),
    MoveOnly(Rect),
    Quad { corners: [Point; 4], uniform: bool },
}

impl SelectionDragPreview {
    pub fn render(&self, delta: Point) -> Result<(RgbaImage, Rect), String> {
        self.render_edit(SelectionEdit::Move(delta))
    }

    pub fn controls(&self, edit: SelectionEdit) -> Option<SelectionControls> {
        let mut selected = self.items[self.selection].clone();
        apply_selection_edit(&mut selected, edit).ok()?;
        item_controls(&selected)
    }

    pub fn render_edit(&self, edit: SelectionEdit) -> Result<(RgbaImage, Rect), String> {
        let mut selected = self.items[self.selection].clone();
        apply_selection_edit(&mut selected, edit)?;
        let bounds = item_bounds(&selected).ok_or("Selection bounds are unavailable")?;
        let mut image = self.base.clone();
        for (index, item) in self.items.iter().enumerate() {
            render_item(
                &mut image,
                if index == self.selection {
                    &selected
                } else {
                    item
                },
            )?;
        }
        if self.effects.rounded {
            image = imageops::rounded_corners(&image, self.effects.corner_radius.max(0) as u32);
        }
        if self.effects.fade {
            image = imageops::bottom_fade(&image, self.effects.fade_height.max(0) as u32);
        }
        Ok((image, bounds))
    }
}

impl Document {
    pub fn from_image(path: PathBuf, base: RgbaImage) -> Self {
        Self {
            path,
            base,
            items: Vec::new(),
            effects: Effects::default(),
            selection: None,
            undo: Vec::new(),
            redo: Vec::new(),
            write_blocked: None,
            flattened_fallback: false,
            recover_metadata: false,
            recovery_backup: OnceLock::new(),
        }
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let rendered = load_rgba(path)?;
        let sidecar_path = sidecar::sidecar_path(path);
        if !sidecar_path.exists() {
            return Ok(Self::from_image(path.to_path_buf(), rendered));
        }

        // Deserialize the raw document first. SidecarDoc intentionally ignores
        // unknown JSON fields, so inspect the source before accepting it for a
        // future write.
        let raw = fs::read_to_string(&sidecar_path)
            .map_err(|error| format!("Could not read annotation sidecar: {error}"))?;
        let value: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => {
                return Ok(Self::flattened(
                    path,
                    rendered,
                    "The annotation sidecar is malformed",
                ));
            }
        };
        let Some(object) = value.as_object() else {
            return Ok(Self::flattened(
                path,
                rendered,
                "The annotation sidecar is not an object",
            ));
        };
        let known: HashSet<&str> = ["version", "bases", "items", "effects"]
            .into_iter()
            .collect();
        if object.keys().any(|key| !known.contains(key.as_str())) {
            return Ok(Self::flattened(
                path,
                rendered,
                "The annotation sidecar contains newer fields",
            ));
        }
        let Some(doc) = sidecar::load(path) else {
            return Ok(Self::flattened(
                path,
                rendered,
                "The annotation sidecar uses an unsupported version",
            ));
        };
        if doc.bases == 0 {
            return Ok(Self::flattened(
                path,
                rendered,
                "The annotation sidecar has no editable base",
            ));
        }
        let base_path = sidecar::base_path(path, 0);
        let Ok(base) = load_rgba(&base_path) else {
            return Ok(Self::flattened(
                path,
                rendered,
                "The annotation base image is unavailable",
            ));
        };
        let items: Vec<Item> = doc
            .items
            .iter()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect();
        if items.len() != doc.items.len() {
            return Ok(Self::flattened(
                path,
                rendered,
                "The annotation sidecar contains an unknown item",
            ));
        }
        let effects = match effects_from_value(&doc.effects) {
            Some(effects) => effects,
            None => {
                return Ok(Self::flattened(
                    path,
                    rendered,
                    "The annotation sidecar contains unknown effects",
                ));
            }
        };
        if base.dimensions() != rendered.dimensions()
            || (items.is_empty() && !effects.rounded && !effects.fade && base != rendered)
        {
            // The visible image is authoritative. Preserve the stale editable
            // data before the first explicit edit rather than disabling tools.
            let mut document = Self::from_image(path.to_path_buf(), rendered);
            document.flattened_fallback = true;
            document.recover_metadata = true;
            return Ok(document);
        }
        Ok(Self {
            path: path.to_path_buf(),
            base,
            items,
            effects,
            selection: None,
            undo: Vec::new(),
            redo: Vec::new(),
            write_blocked: None,
            flattened_fallback: false,
            recover_metadata: false,
            recovery_backup: OnceLock::new(),
        })
    }

    fn flattened(path: &Path, rendered: RgbaImage, reason: &str) -> Self {
        let mut document = Self::from_image(path.to_path_buf(), rendered);
        document.write_blocked = Some(format!("{reason}; refusing to overwrite it"));
        document.flattened_fallback = true;
        document
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn base(&self) -> &RgbaImage {
        &self.base
    }
    pub fn canvas_size(&self) -> (u32, u32) {
        self.base.dimensions()
    }
    pub fn items(&self) -> &[Item] {
        &self.items
    }
    pub fn effects(&self) -> &Effects {
        &self.effects
    }
    pub fn selected_index(&self) -> Option<usize> {
        self.selection
    }
    pub fn is_flattened_fallback(&self) -> bool {
        self.flattened_fallback
    }
    pub fn write_block_reason(&self) -> Option<&str> {
        self.write_blocked.as_deref()
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn set_effects(&mut self, effects: Effects) {
        if self.effects != effects {
            self.push_history();
            self.effects = effects;
        }
    }

    /// Replace the editable raster (for example with background-removal output)
    /// while retaining annotations in their source-pixel positions.
    pub fn replace_base(&mut self, image: RgbaImage) {
        self.push_history();
        self.base = image;
        self.selection = self.selection.filter(|index| *index < self.items.len());
    }

    pub fn add_annotation(
        &mut self,
        tool: Tool,
        points: &[Point],
        style: &EditStyle,
    ) -> Result<Option<usize>, String> {
        let item = item_for(tool, points, style, &self.items)?;
        let Some(item) = item else { return Ok(None) };
        self.push_history();
        self.items.push(item);
        let index = self.items.len() - 1;
        self.selection = Some(index);
        Ok(Some(index))
    }

    pub fn selected_text(&self) -> Option<(usize, String, Point, EditStyle)> {
        let index = self.selection?;
        let Item::Text {
            text,
            color,
            family,
            point_size,
            bold,
            text_width,
            align,
            transform,
        } = self.items.get(index)?
        else {
            return None;
        };
        Some((
            index,
            text.clone(),
            transform.pos,
            EditStyle {
                color: color.clone(),
                family: family.clone(),
                point_size: *point_size,
                bold: *bold,
                text_width: *text_width,
                align: align.clone(),
                ..EditStyle::default()
            },
        ))
    }

    pub fn set_text(&mut self, index: usize, value: String) -> bool {
        if !matches!(self.items.get(index), Some(Item::Text { text, .. }) if *text != value) {
            return false;
        }
        self.push_history();
        if let Item::Text { text, .. } = &mut self.items[index] {
            *text = value;
        }
        true
    }

    fn draft_text_item(
        &self,
        index: Option<usize>,
        at: Point,
        text: &str,
        style: &EditStyle,
    ) -> Result<Item, String> {
        if let Some(index) = index {
            let mut item = self
                .items
                .get(index)
                .cloned()
                .ok_or("Text annotation no longer exists")?;
            let Item::Text { text: value, .. } = &mut item else {
                return Err("Annotation is not text".into());
            };
            *value = text.to_owned();
            Ok(item)
        } else {
            let mut style = style.clone();
            style.text = if text.is_empty() {
                "M".into()
            } else {
                text.to_owned()
            };
            item_for(Tool::Text, &[at], &style, &self.items)?
                .ok_or("Text position is unavailable".into())
        }
    }

    pub fn text_draft_geometry(
        &self,
        index: Option<usize>,
        at: Point,
        text: &str,
        cursor: usize,
        style: &EditStyle,
    ) -> Result<(Rect, Point, f64), String> {
        let draft = self.draft_text_item(index, at, text, style)?;
        let bounds = item_bounds(&draft).ok_or("Text bounds are unavailable")?;
        let Item::Text {
            family,
            point_size,
            text_width,
            align,
            transform,
            ..
        } = &draft
        else {
            unreachable!()
        };
        let font = font_for_family(family);
        let scale = PxScale::from(*point_size as f32);
        let prefix = &text[..cursor];
        let line_index = prefix.chars().filter(|c| *c == '\n').count();
        let current_line = text.split('\n').nth(line_index).unwrap_or_default();
        let width = text_line_width(font, scale, current_line);
        let box_width = if *text_width > 0. {
            *text_width as f32
        } else {
            width
        };
        let offset = match align.as_str() {
            "center" => (box_width - width) / 2.,
            "right" => box_width - width,
            _ => 0.,
        };
        let line_height = font.as_scaled(scale).height().max(*point_size as f32);
        let caret = transformed(
            [
                f64::from(
                    offset
                        + text_line_width(
                            font,
                            scale,
                            prefix.rsplit('\n').next().unwrap_or_default(),
                        ),
                ),
                line_index as f64 * f64::from(line_height),
            ],
            transform,
        );
        Ok((bounds, caret, f64::from(line_height)))
    }

    pub fn text_cursor_at(
        &self,
        index: Option<usize>,
        at: Point,
        text: &str,
        style: &EditStyle,
        point: Point,
    ) -> Option<usize> {
        let draft = self.draft_text_item(index, at, text, style).ok()?;
        let transform = transform(&draft);
        let point = untransformed(point, transform);
        text.char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .filter_map(|cursor| {
                let (_, caret, height) = self
                    .text_draft_geometry(index, at, text, cursor, style)
                    .ok()?;
                let caret = untransformed(caret, transform);
                let score = (point[1] - caret[1] - height / 2.).abs() * 10000.
                    + (point[0] - caret[0]).abs();
                Some((cursor, score))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(cursor, _)| cursor)
    }

    pub fn text_selection_quads(
        &self,
        index: Option<usize>,
        at: Point,
        text: &str,
        range: std::ops::Range<usize>,
        style: &EditStyle,
    ) -> Result<Vec<[Point; 4]>, String> {
        let draft = self.draft_text_item(index, at, text, style)?;
        let transform = transform(&draft);
        text.char_indices()
            .filter(|(i, _)| range.contains(i))
            .map(|(i, c)| {
                let (_, start, height) = self.text_draft_geometry(index, at, text, i, style)?;
                let (_, end, _) =
                    self.text_draft_geometry(index, at, text, i + c.len_utf8(), style)?;
                let (start, end) = (
                    untransformed(start, transform),
                    untransformed(end, transform),
                );
                let width = if c == '\n' {
                    height * 0.4
                } else {
                    (end[0] - start[0]).abs().max(1.)
                };
                Ok(
                    crate::interaction::corners([start[0], start[1], width, height])
                        .map(|p| transformed(p, transform)),
                )
            })
            .collect()
    }

    pub fn text_draft_preview(
        &self,
        index: Option<usize>,
        at: Point,
        text: &str,
        style: &EditStyle,
    ) -> Result<(RgbaImage, Rect), String> {
        let draft = self.draft_text_item(index, at, text, style)?;
        let bounds = item_bounds(&draft).ok_or("Text bounds are unavailable")?;
        let mut image = self.base.clone();
        for (i, item) in self.items.iter().enumerate() {
            render_item(&mut image, if Some(i) == index { &draft } else { item })?;
        }
        if index.is_none() && !text.is_empty() {
            render_item(&mut image, &draft)?;
        }
        if self.effects.rounded {
            image = imageops::rounded_corners(&image, self.effects.corner_radius.max(0) as u32);
        }
        if self.effects.fade {
            image = imageops::bottom_fade(&image, self.effects.fade_height.max(0) as u32);
        }
        Ok((image, bounds))
    }

    pub fn select_at(&mut self, point: Point) -> Option<usize> {
        self.select_at_with_tolerance(point, 3.)
    }

    pub fn select_at_with_tolerance(&mut self, point: Point, tolerance: f64) -> Option<usize> {
        self.selection = self
            .items
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, item)| item_hit(item, point, tolerance).then_some(index));
        self.selection
    }

    pub fn selection_bounds(&self) -> Option<Rect> {
        self.selection
            .and_then(|index| self.items.get(index))
            .and_then(item_bounds)
    }

    pub fn selection_drag_preview(&self) -> Option<SelectionDragPreview> {
        let selection = self.selection?;
        if self.write_blocked.is_some() || self.items.get(selection).is_none() {
            return None;
        }
        Some(SelectionDragPreview {
            base: self.base.clone(),
            items: self.items.clone(),
            effects: self.effects.clone(),
            selection,
        })
    }

    pub fn selection_controls(&self) -> Option<SelectionControls> {
        item_controls(self.items.get(self.selection?)?)
    }

    pub fn selection_style(&self, defaults: &EditStyle) -> EditStyle {
        let mut style = defaults.clone();
        let Some(item) = self.selection.and_then(|index| self.items.get(index)) else {
            return style;
        };
        match item {
            Item::Arrow { color, width, .. }
            | Item::Line { color, width, .. }
            | Item::Ellipse { color, width, .. }
            | Item::Freehand { color, width, .. } => {
                style.color = color.clone();
                style.width = *width;
            }
            Item::Rect {
                color, width, fill, ..
            } => {
                style.color = color.clone();
                style.width = *width;
                style.fill = fill.clone();
            }
            Item::Highlight { color, .. } => {
                style.color = normalize_color(color).unwrap_or(color.clone())
            }
            Item::Text {
                text,
                color,
                family,
                point_size,
                bold,
                text_width,
                align,
                ..
            } => {
                style.text = text.clone();
                style.color = color.clone();
                style.family = family.clone();
                style.point_size = *point_size;
                style.bold = *bold;
                style.text_width = *text_width;
                style.align = align.clone();
            }
            Item::Step { color, radius, .. } => {
                style.color = color.clone();
                style.radius = *radius;
            }
            Item::Blur { radius, .. } => style.blur_radius = *radius,
            Item::Pixelate { block, .. } => style.pixelate_block = *block,
        }
        style
    }

    pub fn selection_rotation(&self) -> f64 {
        self.selection
            .and_then(|index| self.items.get(index))
            .map_or(0., |item| transform(item).rotation)
    }

    pub fn apply_selection_edit(&mut self, edit: SelectionEdit) -> bool {
        let Some(index) = self.selection else {
            return false;
        };
        let mut item = self.items[index].clone();
        if apply_selection_edit(&mut item, edit).is_err() || item == self.items[index] {
            return false;
        }
        self.push_history();
        self.items[index] = item;
        true
    }

    pub fn translate_selection(&mut self, delta: Point) -> bool {
        self.apply_selection_edit(SelectionEdit::Move(delta))
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some(index) = self.selection else {
            return false;
        };
        self.push_history();
        self.items.remove(index);
        self.selection = None;
        true
    }

    /// Resize the selected item's local geometry about its upper-left bound.
    /// Scale must be finite and strictly positive on both axes.
    pub fn resize_selection(&mut self, scale: Point) -> bool {
        let Some(index) = self.selection else {
            return false;
        };
        if !scale.iter().all(|v| v.is_finite() && *v > 0.0) {
            return false;
        }
        self.push_history();
        scale_item(&mut self.items[index], scale);
        true
    }

    /// Fit the selected item's bounds to `target` in one undoable edit. This
    /// lets the view use arbitrary resize handles without reimplementing item
    /// geometry or producing a history entry for each handle motion.
    pub fn reshape_selection(&mut self, target: Rect) -> bool {
        self.apply_selection_edit(SelectionEdit::Resize(target))
    }

    pub fn set_selection_rotation(&mut self, degrees: f64) -> bool {
        self.apply_selection_edit(SelectionEdit::Rotate(degrees))
    }

    /// Apply the color, width, fill, and text settings that are meaningful for
    /// the current selection. Geometry-related style fields are left alone.
    pub fn set_selection_style(&mut self, style: &EditStyle) -> bool {
        let Some(index) = self.selection else {
            return false;
        };
        let mut item = self.items[index].clone();
        apply_style(&mut item, style);
        if item == self.items[index] {
            return false;
        }
        self.push_history();
        self.items[index] = item;
        true
    }

    /// Crop the flattened document and start a fresh editable annotation layer.
    pub fn crop(&mut self, rect: Rect) -> Result<(), String> {
        let rect =
            pixel_rect(rect, self.base.dimensions()).ok_or("Crop must have positive area")?;
        self.push_history();
        let flat = self.render_without_effects()?;
        self.base = imageops::crop(&flat, rect.0, rect.1, rect.2, rect.3);
        self.items.clear();
        self.selection = None;
        Ok(())
    }

    /// `horizontal=true` removes rows, otherwise it removes columns.
    pub fn cutout(&mut self, a: u32, b: u32, horizontal: bool) -> Result<(), String> {
        let limit = if horizontal {
            self.base.height()
        } else {
            self.base.width()
        };
        let a = a.min(limit);
        let b = b.min(limit);
        if b <= a {
            return Err("Cutout must have positive length".into());
        }
        self.push_history();
        let flat = self.render_without_effects()?;
        self.base = imageops::cut_out(&flat, a, b, horizontal);
        self.items.clear();
        self.selection = None;
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(previous);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(next);
        true
    }

    pub fn render_preview(&self) -> Result<RgbaImage, String> {
        self.render_export()
    }

    pub fn render_export(&self) -> Result<RgbaImage, String> {
        let mut out = self.render_without_effects()?;
        if self.effects.rounded {
            out = imageops::rounded_corners(&out, self.effects.corner_radius.max(0) as u32);
        }
        if self.effects.fade {
            out = imageops::bottom_fade(&out, self.effects.fade_height.max(0) as u32);
        }
        Ok(out)
    }

    /// Atomically updates base.0, the interoperable sidecar, then the visible
    /// flattened source image. Base.0 remains editable; the source remains a
    /// normal image for every non-WonderShot consumer.
    pub fn autosave_atomic(&self) -> Result<(), String> {
        if let Some(reason) = &self.write_blocked {
            return Err(reason.clone());
        }
        if self.recover_metadata && self.recovery_backup.get().is_none() {
            let directory = sidecar::sidecar_dir(&self.path).join("recovered");
            fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            let backup = tempfile::Builder::new()
                .prefix("annotations-")
                .tempdir_in(&directory)
                .map_err(|error| error.to_string())?;
            for source in
                std::iter::once(self.path.clone()).chain(sidecar::related_files(&self.path))
            {
                let name = source.file_name().ok_or("Missing recovery filename")?;
                fs::copy(&source, backup.path().join(name)).map_err(|error| error.to_string())?;
            }
            let _ = self.recovery_backup.set(backup.keep());
        }
        let base = encode(&self.base, ImageFormat::Png)?;
        let rendered = self.render_export()?;
        let output_format = ImageFormat::from_path(&self.path).unwrap_or(ImageFormat::Png);
        let output = encode(&rendered, output_format)?;
        let sidecar_doc = sidecar::SidecarDoc {
            version: sidecar::FORMAT_VERSION,
            bases: 1,
            items: editor::items_to_values(&self.items),
            effects: serde_json::to_value(&self.effects).map_err(|error| error.to_string())?,
        };
        let sidecar_json = serde_json::to_vec(&sidecar_doc).map_err(|error| error.to_string())?;
        let base_path = sidecar::base_path(&self.path, 0);
        let sidecar_path = sidecar::sidecar_path(&self.path);
        if let Some(parent) = base_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        atomic_write(&base_path, &base)?;
        atomic_write(&sidecar_path, &sidecar_json)?;
        atomic_write(&self.path, &output)
    }

    fn render_without_effects(&self) -> Result<RgbaImage, String> {
        let mut out = self.base.clone();
        for item in &self.items {
            render_item(&mut out, item)?;
        }
        Ok(out)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            base: self.base.clone(),
            items: self.items.clone(),
            effects: self.effects.clone(),
            selection: self.selection,
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.base = snapshot.base;
        self.items = snapshot.items;
        self.effects = snapshot.effects;
        self.selection = snapshot.selection.filter(|index| *index < self.items.len());
    }

    fn push_history(&mut self) {
        self.undo.push(self.snapshot());
        self.redo.clear();
    }
}

fn load_rgba(path: &Path) -> Result<RgbaImage, String> {
    image::open(path)
        .map(|image| image.into_rgba8())
        .map_err(|error| format!("Could not open {}: {error}", path.display()))
}

fn effects_from_value(value: &serde_json::Value) -> Option<Effects> {
    if value.is_null() {
        return Some(Effects::default());
    }
    let object = value.as_object()?;
    let known: HashSet<&str> = ["rounded", "corner_radius", "fade", "fade_height"]
        .into_iter()
        .collect();
    if object.keys().any(|key| !known.contains(key.as_str())) {
        return None;
    }
    serde_json::from_value(value.clone()).ok()
}

fn encode(image: &RgbaImage, format: ImageFormat) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image.clone())
        .write_to(&mut Cursor::new(&mut bytes), format)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let filename = path
        .file_name()
        .ok_or("Missing output filename")?
        .to_string_lossy();
    let temp = path.with_file_name(format!(".{filename}.wondershot-tmp-{}", std::process::id()));
    fs::write(&temp, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        error.to_string()
    })
}

fn identity_transform() -> Transform {
    Transform {
        pos: [0.0, 0.0],
        rotation: 0.0,
        origin: [0.0, 0.0],
    }
}

fn valid_point(point: Point) -> bool {
    point.iter().all(|value| value.is_finite())
}

fn normalized_rect(points: &[Point]) -> Option<Rect> {
    let (Some(a), Some(b)) = (points.first(), points.last()) else {
        return None;
    };
    if !valid_point(*a) || !valid_point(*b) {
        return None;
    }
    let x = a[0].min(b[0]);
    let y = a[1].min(b[1]);
    let width = (a[0] - b[0]).abs();
    let height = (a[1] - b[1]).abs();
    (width > f64::EPSILON && height > f64::EPSILON).then_some([x, y, width, height])
}

fn item_for(
    tool: Tool,
    points: &[Point],
    style: &EditStyle,
    items: &[Item],
) -> Result<Option<Item>, String> {
    let transform = identity_transform();
    let color = color_with_opacity(&style.color, style.opacity)?;
    let width = style.width.max(1);
    let item = match tool {
        Tool::Select | Tool::Crop | Tool::CutoutVertical | Tool::CutoutHorizontal => {
            return Err(
                "This tool is not an annotation; use selection, crop, or cutout methods".into(),
            );
        }
        Tool::Arrow | Tool::Line => {
            let (Some(p1), Some(p2)) = (points.first(), points.last()) else {
                return Ok(None);
            };
            if !valid_point(*p1) || !valid_point(*p2) || distance(*p1, *p2) <= f64::EPSILON {
                return Ok(None);
            }
            if tool == Tool::Arrow {
                Item::Arrow {
                    p1: *p1,
                    p2: *p2,
                    color,
                    width,
                    transform,
                }
            } else {
                Item::Line {
                    p1: *p1,
                    p2: *p2,
                    color,
                    width,
                    transform,
                }
            }
        }
        Tool::Box => {
            let Some(rect) = normalized_rect(points) else {
                return Ok(None);
            };
            let fill = style.fill.as_deref().map(normalize_color).transpose()?;
            Item::Rect {
                rect,
                color,
                width,
                fill,
                transform,
            }
        }
        Tool::Ellipse => {
            let Some(rect) = normalized_rect(points) else {
                return Ok(None);
            };
            Item::Ellipse {
                rect,
                color,
                width,
                transform,
            }
        }
        Tool::Highlight => {
            let Some(rect) = normalized_rect(points) else {
                return Ok(None);
            };
            Item::Highlight {
                rect,
                color: color[..7].to_owned(),
                transform,
            }
        }
        Tool::Pen => {
            let points: Vec<Point> = points
                .iter()
                .copied()
                .filter(|point| valid_point(*point))
                .collect();
            if points.len() < 2
                || points
                    .windows(2)
                    .all(|pair| distance(pair[0], pair[1]) <= f64::EPSILON)
            {
                return Ok(None);
            }
            Item::Freehand {
                points,
                color,
                width,
                transform,
            }
        }
        Tool::Text => {
            let Some(point) = points.first().copied().filter(|point| valid_point(*point)) else {
                return Ok(None);
            };
            if style.text.trim().is_empty() {
                return Ok(None);
            }
            Item::Text {
                text: style.text.clone(),
                color,
                family: style.family.clone(),
                point_size: style.point_size.max(1),
                bold: style.bold,
                text_width: style.text_width,
                align: style.align.clone(),
                transform: Transform {
                    pos: point,
                    ..transform
                },
            }
        }
        Tool::Step => {
            let Some(point) = points.first().copied().filter(|point| valid_point(*point)) else {
                return Ok(None);
            };
            let number = style.step_number.unwrap_or_else(|| {
                items
                    .iter()
                    .filter_map(|item| match item {
                        Item::Step { number, .. } => Some(*number),
                        _ => None,
                    })
                    .max()
                    .unwrap_or(0)
                    + 1
            });
            Item::Step {
                number,
                color,
                radius: style.radius.max(1.0),
                transform: Transform {
                    pos: point,
                    ..transform
                },
            }
        }
        Tool::Pixelate | Tool::Blur => {
            let Some(rect) = normalized_rect(points) else {
                return Ok(None);
            };
            if tool == Tool::Pixelate {
                Item::Pixelate {
                    rect,
                    block: style.pixelate_block.max(1),
                    transform,
                }
            } else {
                Item::Blur {
                    rect,
                    radius: style.blur_radius.max(1),
                    transform,
                }
            }
        }
    };
    Ok(Some(item))
}

fn normalize_color(value: &str) -> Result<String, String> {
    let hex = value.strip_prefix('#').unwrap_or(value);
    let hex = match hex.len() {
        6 => format!("{hex}ff"),
        8 => hex.to_owned(),
        _ => return Err("Color must be #rrggbb or #rrggbbaa".into()),
    };
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Color contains non-hex digits".into());
    }
    Ok(format!("#{}", hex.to_ascii_lowercase()))
}

fn color_with_opacity(value: &str, opacity: f32) -> Result<String, String> {
    if !opacity.is_finite() {
        return Err("Opacity must be finite".into());
    }
    let color = normalize_color(value)?;
    let alpha =
        u8::from_str_radix(&color[7..9], 16).map_err(|_| "Invalid alpha color component")?;
    let alpha = (alpha as f32 * opacity.clamp(0.0, 1.0)).round() as u8;
    Ok(format!("{}{:02x}", &color[..7], alpha))
}

fn parse_color(value: &str) -> Result<RgbaColor, String> {
    let normalized = normalize_color(value)?;
    let hex = &normalized[1..];
    Ok([
        u8::from_str_radix(&hex[0..2], 16).map_err(|_| "Invalid red color component")?,
        u8::from_str_radix(&hex[2..4], 16).map_err(|_| "Invalid green color component")?,
        u8::from_str_radix(&hex[4..6], 16).map_err(|_| "Invalid blue color component")?,
        u8::from_str_radix(&hex[6..8], 16).map_err(|_| "Invalid alpha color component")?,
    ])
}

fn pixel_rect(rect: Rect, (width, height): (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    if !rect.iter().all(|value| value.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
        return None;
    }
    let x0 = rect[0].floor().max(0.0).min(width as f64) as u32;
    let y0 = rect[1].floor().max(0.0).min(height as f64) as u32;
    let x1 = (rect[0] + rect[2]).ceil().max(0.0).min(width as f64) as u32;
    let y1 = (rect[1] + rect[3]).ceil().max(0.0).min(height as f64) as u32;
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

fn render_item(image: &mut RgbaImage, item: &Item) -> Result<(), String> {
    match item {
        Item::Arrow {
            p1,
            p2,
            color,
            width,
            transform,
        } => {
            let color = parse_color(color)?;
            let p1 = transformed(*p1, transform);
            let p2 = transformed(*p2, transform);
            stroke_segment(image, p1, p2, *width as f64, color);
            let angle = (p2[1] - p1[1]).atan2(p2[0] - p1[0]);
            let size = (*width as f64 * 3.0).max(8.0);
            let left = [
                p2[0] - size * (angle - 0.48).cos(),
                p2[1] - size * (angle - 0.48).sin(),
            ];
            let right = [
                p2[0] - size * (angle + 0.48).cos(),
                p2[1] - size * (angle + 0.48).sin(),
            ];
            fill_triangle(image, p2, left, right, color);
        }
        Item::Line {
            p1,
            p2,
            color,
            width,
            transform,
        } => stroke_segment(
            image,
            transformed(*p1, transform),
            transformed(*p2, transform),
            *width as f64,
            parse_color(color)?,
        ),
        Item::Rect {
            rect,
            color,
            width,
            fill,
            transform,
        } => draw_rect(
            image,
            *rect,
            *width as f64,
            parse_color(color)?,
            fill.as_deref().map(parse_color).transpose()?,
            transform,
        ),
        Item::Ellipse {
            rect,
            color,
            width,
            transform,
        } => draw_ellipse(image, *rect, *width as f64, parse_color(color)?, transform),
        Item::Highlight {
            rect,
            color,
            transform,
        } => draw_highlight(image, *rect, parse_color(color)?, transform),
        Item::Freehand {
            points,
            color,
            width,
            transform,
        } => {
            let color = parse_color(color)?;
            for pair in points.windows(2) {
                stroke_segment(
                    image,
                    transformed(pair[0], transform),
                    transformed(pair[1], transform),
                    *width as f64,
                    color,
                );
            }
            if let Some(point) = points.first() {
                draw_disk(
                    image,
                    transformed(*point, transform),
                    *width as f64 / 2.0,
                    color,
                );
            }
        }
        Item::Text {
            text,
            color,
            family,
            point_size,
            bold,
            text_width,
            align,
            transform,
            ..
        } => draw_text(
            image,
            text,
            parse_color(color)?,
            *point_size as f64,
            *bold,
            *text_width,
            align,
            transform,
            family,
        ),
        Item::Step {
            number,
            color,
            radius,
            transform,
        } => {
            let center = transformed([0.0, 0.0], transform);
            draw_disk(image, center, *radius, parse_color(color)?);
            stroke_circle(image, center, *radius, 2.0, [255, 255, 255, 255]);
            let text = number.to_string();
            let size = if *number < 10 {
                radius * 0.85
            } else {
                radius * 0.7
            };
            let width = text.chars().count() as f64 * (size * 0.72);
            let t = Transform {
                pos: [center[0] - width / 2.0, center[1] - size * 0.5],
                rotation: transform.rotation,
                origin: [width / 2., size / 2.],
            };
            draw_text(
                image,
                &text,
                [255, 255, 255, 255],
                size,
                true,
                -1.0,
                "left",
                &t,
                "Inter",
            );
        }
        Item::Pixelate {
            rect,
            block,
            transform,
        } => {
            if let Some(region) = pixel_rect(
                transformed_rect_bounds(*rect, transform),
                image.dimensions(),
            ) {
                let patch = imageops::pixelated_patch(image, region, (*block).max(1) as u32);
                overlay_patch(image, region.0, region.1, &patch);
            }
        }
        Item::Blur {
            rect,
            radius,
            transform,
        } => {
            if let Some(region) = pixel_rect(
                transformed_rect_bounds(*rect, transform),
                image.dimensions(),
            ) {
                let patch = imageops::blurred_patch(image, region, (*radius).max(1) as u32);
                overlay_patch(image, region.0, region.1, &patch);
            }
        }
    }
    Ok(())
}

fn transformed(point: Point, transform: &Transform) -> Point {
    let theta = transform.rotation.to_radians();
    let dx = point[0] - transform.origin[0];
    let dy = point[1] - transform.origin[1];
    [
        transform.origin[0] + dx * theta.cos() - dy * theta.sin() + transform.pos[0],
        transform.origin[1] + dx * theta.sin() + dy * theta.cos() + transform.pos[1],
    ]
}

fn untransformed(point: Point, transform: &Transform) -> Point {
    let theta = -transform.rotation.to_radians();
    let dx = point[0] - transform.pos[0] - transform.origin[0];
    let dy = point[1] - transform.pos[1] - transform.origin[1];
    [
        transform.origin[0] + dx * theta.cos() - dy * theta.sin(),
        transform.origin[1] + dx * theta.sin() + dy * theta.cos(),
    ]
}

fn transformed_rect_bounds(rect: Rect, transform: &Transform) -> Rect {
    let corners = [
        [rect[0], rect[1]],
        [rect[0] + rect[2], rect[1]],
        [rect[0], rect[1] + rect[3]],
        [rect[0] + rect[2], rect[1] + rect[3]],
    ];
    let transformed: Vec<Point> = corners
        .into_iter()
        .map(|point| transformed(point, transform))
        .collect();
    bounds_of_points(&transformed).unwrap_or([0.0, 0.0, 0.0, 0.0])
}

fn bounds_of_points(points: &[Point]) -> Option<Rect> {
    let first = *points.first()?;
    if !valid_point(first) {
        return None;
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first[0], first[1], first[0], first[1]);
    for point in points.iter().skip(1) {
        if !valid_point(*point) {
            return None;
        }
        min_x = min_x.min(point[0]);
        min_y = min_y.min(point[1]);
        max_x = max_x.max(point[0]);
        max_y = max_y.max(point[1]);
    }
    Some([min_x, min_y, max_x - min_x, max_y - min_y])
}

fn item_bounds(item: &Item) -> Option<Rect> {
    match item {
        Item::Arrow {
            p1,
            p2,
            width,
            transform,
            ..
        }
        | Item::Line {
            p1,
            p2,
            width,
            transform,
            ..
        } => {
            let mut bounds =
                bounds_of_points(&[transformed(*p1, transform), transformed(*p2, transform)])?;
            let pad = *width as f64 / 2.0 + 3.0;
            bounds[0] -= pad;
            bounds[1] -= pad;
            bounds[2] += pad * 2.0;
            bounds[3] += pad * 2.0;
            Some(bounds)
        }
        Item::Rect {
            rect,
            width,
            transform,
            ..
        }
        | Item::Ellipse {
            rect,
            width,
            transform,
            ..
        } => {
            let mut bounds = transformed_rect_bounds(*rect, transform);
            let pad = *width as f64 / 2.0;
            bounds[0] -= pad;
            bounds[1] -= pad;
            bounds[2] += pad * 2.0;
            bounds[3] += pad * 2.0;
            Some(bounds)
        }
        Item::Highlight {
            rect, transform, ..
        }
        | Item::Pixelate {
            rect, transform, ..
        }
        | Item::Blur {
            rect, transform, ..
        } => Some(transformed_rect_bounds(*rect, transform)),
        Item::Freehand {
            points,
            width,
            transform,
            ..
        } => {
            let points: Vec<Point> = points
                .iter()
                .map(|point| transformed(*point, transform))
                .collect();
            let mut bounds = bounds_of_points(&points)?;
            let pad = *width as f64 / 2.0;
            bounds[0] -= pad;
            bounds[1] -= pad;
            bounds[2] += pad * 2.0;
            bounds[3] += pad * 2.0;
            Some(bounds)
        }
        Item::Text {
            text,
            family,
            point_size,
            text_width,
            transform,
            ..
        } => {
            let font = font_for_family(family);
            let scale = PxScale::from(*point_size as f32);
            let width = text
                .split('\n')
                .map(|line| text_line_width(font, scale, line))
                .fold(1.0_f32, f32::max)
                .max(*text_width as f32);
            let height = text.split('\n').count() as f32
                * font.as_scaled(scale).height().max(*point_size as f32);
            Some(transformed_rect_bounds(
                [0., 0., f64::from(width), f64::from(height)],
                transform,
            ))
        }
        Item::Step {
            radius, transform, ..
        } => Some([
            transform.pos[0] - radius,
            transform.pos[1] - radius,
            radius * 2.0,
            radius * 2.0,
        ]),
    }
}

fn segment_distance(p: Point, a: Point, b: Point) -> f64 {
    let delta = [b[0] - a[0], b[1] - a[1]];
    let len = delta[0] * delta[0] + delta[1] * delta[1];
    let t = if len <= f64::EPSILON {
        0.
    } else {
        ((p[0] - a[0]) * delta[0] + (p[1] - a[1]) * delta[1]) / len
    }
    .clamp(0., 1.);
    distance(p, [a[0] + t * delta[0], a[1] + t * delta[1]])
}

fn item_hit(item: &Item, point: Point, tolerance: f64) -> bool {
    if !valid_point(point) {
        return false;
    }
    match item {
        Item::Arrow {
            p1,
            p2,
            width,
            transform,
            ..
        }
        | Item::Line {
            p1,
            p2,
            width,
            transform,
            ..
        } => {
            let a = transformed(*p1, transform);
            let b = transformed(*p2, transform);
            segment_distance(point, a, b) <= tolerance.max(*width as f64 / 2.)
                || matches!(item, Item::Arrow { .. })
                    && distance(point, b) <= (*width as f64 * 3.).max(8.)
        }
        Item::Freehand {
            points,
            width,
            transform,
            ..
        } => {
            let p = untransformed(point, transform);
            points.windows(2).any(|pair| {
                segment_distance(p, pair[0], pair[1]) <= tolerance.max(*width as f64 / 2.)
            }) || points
                .first()
                .is_some_and(|start| distance(p, *start) <= tolerance.max(*width as f64 / 2.))
        }
        Item::Rect {
            rect,
            width,
            fill,
            transform,
            ..
        } => {
            let p = untransformed(point, transform);
            if fill.is_some() && point_in_bounds(p, *rect) {
                return true;
            }
            let pad = tolerance.max(*width as f64 / 2.);
            let corners = crate_corners(*rect);
            (0..4).any(|i| segment_distance(p, corners[i], corners[(i + 1) % 4]) <= pad)
        }
        Item::Ellipse {
            rect,
            width,
            transform,
            ..
        } => {
            let p = untransformed(point, transform);
            crate::interaction::ellipse_points(*rect)
                .windows(2)
                .any(|pair| {
                    segment_distance(p, pair[0], pair[1]) <= tolerance.max(*width as f64 / 2.)
                })
        }
        Item::Highlight {
            rect, transform, ..
        }
        | Item::Blur {
            rect, transform, ..
        }
        | Item::Pixelate {
            rect, transform, ..
        } => point_in_bounds(untransformed(point, transform), *rect),
        Item::Step {
            radius, transform, ..
        } => distance(point, transform.pos) <= radius + tolerance,
        _ => item_bounds(item).is_some_and(|bounds| point_in_bounds(point, bounds)),
    }
}

fn crate_corners([x, y, w, h]: Rect) -> [Point; 4] {
    [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
}

fn point_in_bounds(point: Point, bounds: Rect) -> bool {
    point[0] >= bounds[0]
        && point[0] <= bounds[0] + bounds[2]
        && point[1] >= bounds[1]
        && point[1] <= bounds[1] + bounds[3]
}

fn local_bounds(item: &Item) -> Option<Rect> {
    let mut local = item.clone();
    *transform_mut(&mut local) = Transform {
        pos: [0., 0.],
        origin: [0., 0.],
        rotation: 0.,
    };
    item_bounds(&local)
}

fn item_controls(item: &Item) -> Option<SelectionControls> {
    match item {
        Item::Arrow {
            p1, p2, transform, ..
        }
        | Item::Line {
            p1, p2, transform, ..
        } => Some(SelectionControls::Endpoints([
            transformed(*p1, transform),
            transformed(*p2, transform),
        ])),
        Item::Freehand { .. } => item_bounds(item).map(SelectionControls::MoveOnly),
        _ if transform(item).rotation.abs() > 1e-9
            || matches!(item, Item::Text { .. } | Item::Step { .. }) =>
        {
            let bounds = local_bounds(item)?;
            let corners = crate::interaction::corners(bounds).map(|point| {
                if matches!(item, Item::Step { .. }) {
                    [
                        point[0] + transform(item).pos[0],
                        point[1] + transform(item).pos[1],
                    ]
                } else {
                    transformed(point, transform(item))
                }
            });
            Some(SelectionControls::Quad {
                corners,
                uniform: matches!(item, Item::Text { .. } | Item::Step { .. }),
            })
        }
        _ => item_bounds(item).map(SelectionControls::Box),
    }
}

fn transform(item: &Item) -> &Transform {
    match item {
        Item::Arrow { transform, .. }
        | Item::Line { transform, .. }
        | Item::Rect { transform, .. }
        | Item::Ellipse { transform, .. }
        | Item::Freehand { transform, .. }
        | Item::Highlight { transform, .. }
        | Item::Text { transform, .. }
        | Item::Step { transform, .. }
        | Item::Pixelate { transform, .. }
        | Item::Blur { transform, .. } => transform,
    }
}

fn apply_selection_edit(item: &mut Item, edit: SelectionEdit) -> Result<(), String> {
    match edit {
        SelectionEdit::Move(delta) => {
            if !valid_point(delta) {
                return Err("Invalid drag position".into());
            }
            translate_item(item, delta);
        }
        SelectionEdit::Resize(target) => {
            let current = item_bounds(item).ok_or("Missing selection bounds")?;
            if !target.iter().all(|v| v.is_finite())
                || target[2] < 1.
                || target[3] < 1.
                || current[2] <= f64::EPSILON
                || current[3] <= f64::EPSILON
            {
                return Err("Invalid selection size".into());
            }
            for _ in 0..8 {
                let bounds = item_bounds(item).ok_or("Missing selection bounds")?;
                if bounds[2] <= f64::EPSILON || bounds[3] <= f64::EPSILON {
                    break;
                }
                let mut x_probe = item.clone();
                scale_item(&mut x_probe, [1.1, 1.]);
                let mut y_probe = item.clone();
                scale_item(&mut y_probe, [1., 1.1]);
                let xb = item_bounds(&x_probe).ok_or("Missing selection bounds")?;
                let yb = item_bounds(&y_probe).ok_or("Missing selection bounds")?;
                let (a, b, c, d) = (
                    (xb[2] - bounds[2]) * 10.,
                    (yb[2] - bounds[2]) * 10.,
                    (xb[3] - bounds[3]) * 10.,
                    (yb[3] - bounds[3]) * 10.,
                );
                let determinant = a * d - b * c;
                let (dx, dy) = (target[2] - bounds[2], target[3] - bounds[3]);
                let scale = if determinant.abs() > 1e-6 {
                    [
                        (1. + (d * dx - b * dy) / determinant).clamp(0.05, 20.),
                        (1. + (a * dy - c * dx) / determinant).clamp(0.05, 20.),
                    ]
                } else {
                    let uniform = (target[2] / bounds[2] + target[3] / bounds[3]) / 2.;
                    [uniform, uniform]
                };
                scale_item(item, scale);
            }
            let bounds = item_bounds(item).ok_or("Missing selection bounds")?;
            translate_item(item, [target[0] - bounds[0], target[1] - bounds[1]]);
        }
        SelectionEdit::Rotate(degrees) => {
            if !degrees.is_finite() {
                return Err("Invalid selection rotation".into());
            }
            if (transform(item).rotation - degrees).abs() < 1e-9 {
                return Ok(());
            }
            let bounds = item_bounds(item).ok_or("Missing selection bounds")?;
            let center = [bounds[0] + bounds[2] / 2., bounds[1] + bounds[3] / 2.];
            let local_center = untransformed(center, transform(item));
            let transform = transform_mut(item);
            transform.origin = local_center;
            transform.pos = [center[0] - local_center[0], center[1] - local_center[1]];
            transform.rotation = degrees;
        }
        SelectionEdit::ResizeLocal {
            size,
            anchor,
            corner,
        } => {
            if corner > 3
                || !valid_point(size)
                || !valid_point(anchor)
                || size.iter().any(|v| *v < 1.)
            {
                return Err("Invalid selection size".into());
            }
            for _ in 0..8 {
                let bounds = local_bounds(item).ok_or("Missing selection bounds")?;
                if bounds[2] <= f64::EPSILON || bounds[3] <= f64::EPSILON {
                    return Err("Invalid selection bounds".into());
                }
                scale_item(item, [size[0] / bounds[2], size[1] / bounds[3]]);
            }
            let local =
                crate::interaction::corners(local_bounds(item).ok_or("Missing selection bounds")?)
                    [3 - corner];
            let current = if matches!(item, Item::Step { .. }) {
                [
                    local[0] + transform(item).pos[0],
                    local[1] + transform(item).pos[1],
                ]
            } else {
                transformed(local, transform(item))
            };
            translate_item(item, [anchor[0] - current[0], anchor[1] - current[1]]);
        }
        SelectionEdit::Endpoint(index, point) => {
            if index > 1 || !valid_point(point) {
                return Err("Invalid endpoint".into());
            }
            match item {
                Item::Arrow {
                    p1, p2, transform, ..
                }
                | Item::Line {
                    p1, p2, transform, ..
                } => {
                    let local = untransformed(point, transform);
                    if index == 0 { *p1 = local } else { *p2 = local }
                }
                _ => return Err("Selection has no endpoints".into()),
            }
        }
    }
    Ok(())
}

fn transform_mut(item: &mut Item) -> &mut Transform {
    match item {
        Item::Arrow { transform, .. }
        | Item::Line { transform, .. }
        | Item::Rect { transform, .. }
        | Item::Ellipse { transform, .. }
        | Item::Highlight { transform, .. }
        | Item::Freehand { transform, .. }
        | Item::Text { transform, .. }
        | Item::Step { transform, .. }
        | Item::Pixelate { transform, .. }
        | Item::Blur { transform, .. } => transform,
    }
}

fn translate_item(item: &mut Item, delta: Point) {
    let transform = transform_mut(item);
    transform.pos[0] += delta[0];
    transform.pos[1] += delta[1];
}

fn scale_item(item: &mut Item, scale: Point) {
    match item {
        Item::Arrow {
            p1, p2, transform, ..
        }
        | Item::Line {
            p1, p2, transform, ..
        } => {
            let anchor = *p1;
            p2[0] = anchor[0] + (p2[0] - anchor[0]) * scale[0];
            p2[1] = anchor[1] + (p2[1] - anchor[1]) * scale[1];
            transform.origin = anchor;
        }
        Item::Rect { rect, .. }
        | Item::Ellipse { rect, .. }
        | Item::Highlight { rect, .. }
        | Item::Pixelate { rect, .. }
        | Item::Blur { rect, .. } => {
            rect[2] *= scale[0];
            rect[3] *= scale[1];
        }
        Item::Freehand { points, .. } => {
            if let Some(anchor) = points.first().copied() {
                for point in points.iter_mut().skip(1) {
                    point[0] = anchor[0] + (point[0] - anchor[0]) * scale[0];
                    point[1] = anchor[1] + (point[1] - anchor[1]) * scale[1];
                }
            }
        }
        Item::Text {
            point_size,
            text_width,
            ..
        } => {
            *point_size = ((*point_size as f64) * scale[1]).round().max(1.) as i64;
            if *text_width > 0. {
                *text_width *= scale[0];
            }
        }
        Item::Step { radius, .. } => *radius *= (scale[0] + scale[1]) / 2.0,
    }
}

fn apply_style(item: &mut Item, style: &EditStyle) {
    let color = normalize_color(&style.color).unwrap_or_else(|_| style.color.clone());
    match item {
        Item::Arrow {
            color: current,
            width,
            ..
        }
        | Item::Line {
            color: current,
            width,
            ..
        }
        | Item::Ellipse {
            color: current,
            width,
            ..
        }
        | Item::Freehand {
            color: current,
            width,
            ..
        } => {
            *current = color;
            *width = style.width.max(1);
        }
        Item::Rect {
            color: current,
            width,
            fill,
            ..
        } => {
            *current = color;
            *width = style.width.max(1);
            *fill = style
                .fill
                .as_deref()
                .and_then(|fill| normalize_color(fill).ok());
        }
        Item::Highlight { color: current, .. } => *current = color.chars().take(7).collect(),
        Item::Text {
            color: current,
            family,
            point_size,
            bold,
            text_width,
            align,
            ..
        } => {
            *current = color;
            *family = style.family.clone();
            *point_size = style.point_size.max(1);
            *bold = style.bold;
            *text_width = style.text_width;
            *align = style.align.clone();
        }
        Item::Step {
            color: current,
            radius,
            ..
        } => {
            *current = color;
            *radius = style.radius.max(1.0);
        }
        Item::Pixelate { block, .. } => *block = style.pixelate_block.max(1),
        Item::Blur { radius, .. } => *radius = style.blur_radius.max(1),
    }
}

fn distance(a: Point, b: Point) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn blend_pixel(image: &mut RgbaImage, x: i32, y: i32, source: RgbaColor) {
    if x < 0 || y < 0 || x as u32 >= image.width() || y as u32 >= image.height() {
        return;
    }
    let destination = image.get_pixel(x as u32, y as u32).0;
    let alpha = source[3] as f32 / 255.0;
    let dst_alpha = destination[3] as f32 / 255.0;
    let out_alpha = alpha + dst_alpha * (1.0 - alpha);
    let mut out = [0u8; 4];
    for channel in 0..3 {
        out[channel] = if out_alpha == 0.0 {
            0
        } else {
            ((source[channel] as f32 * alpha
                + destination[channel] as f32 * dst_alpha * (1.0 - alpha))
                / out_alpha)
                .round()
                .clamp(0.0, 255.0) as u8
        };
    }
    out[3] = (out_alpha * 255.0).round() as u8;
    image.put_pixel(x as u32, y as u32, ImageRgba(out));
}

fn draw_disk(image: &mut RgbaImage, center: Point, radius: f64, color: RgbaColor) {
    if !radius.is_finite() || radius <= 0.0 {
        return;
    }
    let left = (center[0] - radius).floor() as i32;
    let right = (center[0] + radius).ceil() as i32;
    let top = (center[1] - radius).floor() as i32;
    let bottom = (center[1] + radius).ceil() as i32;
    let squared = radius * radius;
    for y in top..=bottom {
        for x in left..=right {
            if (x as f64 + 0.5 - center[0]).powi(2) + (y as f64 + 0.5 - center[1]).powi(2)
                <= squared
            {
                blend_pixel(image, x, y, color);
            }
        }
    }
}

fn stroke_segment(image: &mut RgbaImage, start: Point, end: Point, width: f64, color: RgbaColor) {
    let radius = (width / 2.0).max(0.5);
    let length = distance(start, end);
    let steps = length.ceil().max(1.0) as usize;
    for step in 0..=steps {
        let t = step as f64 / steps as f64;
        draw_disk(
            image,
            [
                start[0] + (end[0] - start[0]) * t,
                start[1] + (end[1] - start[1]) * t,
            ],
            radius,
            color,
        );
    }
}

fn fill_triangle(image: &mut RgbaImage, a: Point, b: Point, c: Point, color: RgbaColor) {
    let bounds = bounds_of_points(&[a, b, c]).unwrap();
    let sign = |p: Point, u: Point, v: Point| {
        (p[0] - v[0]) * (u[1] - v[1]) - (u[0] - v[0]) * (p[1] - v[1])
    };
    for y in (bounds[1].floor() as i32).max(0)
        ..=((bounds[1] + bounds[3]).ceil() as i32).min(image.height() as i32 - 1)
    {
        for x in (bounds[0].floor() as i32).max(0)
            ..=((bounds[0] + bounds[2]).ceil() as i32).min(image.width() as i32 - 1)
        {
            let p = [x as f64 + 0.5, y as f64 + 0.5];
            let s1 = sign(p, a, b);
            let s2 = sign(p, b, c);
            let s3 = sign(p, c, a);
            if (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0) || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0) {
                blend_pixel(image, x, y, color);
            }
        }
    }
}

fn draw_rect(
    image: &mut RgbaImage,
    rect: Rect,
    width: f64,
    stroke: RgbaColor,
    fill: Option<RgbaColor>,
    transform: &Transform,
) {
    let half = (width / 2.0).max(0.5);
    let outer = [
        rect[0] - half,
        rect[1] - half,
        rect[2] + half * 2.0,
        rect[3] + half * 2.0,
    ];
    let bounds = transformed_rect_bounds(outer, transform);
    for y in (bounds[1].floor() as i32).max(0)
        ..=((bounds[1] + bounds[3]).ceil() as i32).min(image.height() as i32 - 1)
    {
        for x in (bounds[0].floor() as i32).max(0)
            ..=((bounds[0] + bounds[2]).ceil() as i32).min(image.width() as i32 - 1)
        {
            let point = untransformed([x as f64 + 0.5, y as f64 + 0.5], transform);
            if point[0] < outer[0]
                || point[1] < outer[1]
                || point[0] >= outer[0] + outer[2]
                || point[1] >= outer[1] + outer[3]
            {
                continue;
            }
            let in_stroke = point[0] <= rect[0] + half
                || point[0] >= rect[0] + rect[2] - half
                || point[1] <= rect[1] + half
                || point[1] >= rect[1] + rect[3] - half;
            if in_stroke {
                blend_pixel(image, x, y, stroke);
            } else if let Some(fill) = fill {
                blend_pixel(image, x, y, fill);
            }
        }
    }
}

fn draw_ellipse(
    image: &mut RgbaImage,
    rect: Rect,
    width: f64,
    color: RgbaColor,
    transform: &Transform,
) {
    if rect[2] <= 0. || rect[3] <= 0. {
        return;
    }
    for pair in crate::interaction::ellipse_points(rect).windows(2) {
        stroke_segment(
            image,
            transformed(pair[0], transform),
            transformed(pair[1], transform),
            width,
            color,
        );
    }
}

fn draw_highlight(image: &mut RgbaImage, rect: Rect, mut color: RgbaColor, transform: &Transform) {
    color[3] = ((color[3] as f32) * (90.0 / 255.0)).round() as u8;
    let bounds = transformed_rect_bounds(rect, transform);
    for y in (bounds[1].floor() as i32).max(0)
        ..=((bounds[1] + bounds[3]).ceil() as i32).min(image.height() as i32 - 1)
    {
        for x in (bounds[0].floor() as i32).max(0)
            ..=((bounds[0] + bounds[2]).ceil() as i32).min(image.width() as i32 - 1)
        {
            let point = untransformed([x as f64 + 0.5, y as f64 + 0.5], transform);
            if point[0] >= rect[0]
                && point[0] <= rect[0] + rect[2]
                && point[1] >= rect[1]
                && point[1] <= rect[1] + rect[3]
            {
                // Konva uses multiply for highlights. Blend that result at the fixed
                // sidecar opacity instead of painting an opaque highlighter block.
                if x >= 0 && y >= 0 && (x as u32) < image.width() && (y as u32) < image.height() {
                    let destination = image.get_pixel(x as u32, y as u32).0;
                    let alpha = color[3] as f32 / 255.0;
                    let multiplied = [
                        destination[0] as f32 * color[0] as f32 / 255.0,
                        destination[1] as f32 * color[1] as f32 / 255.0,
                        destination[2] as f32 * color[2] as f32 / 255.0,
                    ];
                    image.put_pixel(
                        x as u32,
                        y as u32,
                        ImageRgba([
                            (destination[0] as f32 * (1.0 - alpha) + multiplied[0] * alpha).round()
                                as u8,
                            (destination[1] as f32 * (1.0 - alpha) + multiplied[1] * alpha).round()
                                as u8,
                            (destination[2] as f32 * (1.0 - alpha) + multiplied[2] * alpha).round()
                                as u8,
                            destination[3],
                        ]),
                    );
                }
            }
        }
    }
}

fn stroke_circle(image: &mut RgbaImage, center: Point, radius: f64, width: f64, color: RgbaColor) {
    let outer = radius + width / 2.0;
    let inner = (radius - width / 2.0).max(0.0);
    for y in (center[1] - outer).floor() as i32..=(center[1] + outer).ceil() as i32 {
        for x in (center[0] - outer).floor() as i32..=(center[0] + outer).ceil() as i32 {
            let d = distance([x as f64 + 0.5, y as f64 + 0.5], center);
            if d >= inner && d <= outer {
                blend_pixel(image, x, y, color);
            }
        }
    }
}

fn overlay_patch(image: &mut RgbaImage, x: u32, y: u32, patch: &RgbaImage) {
    for (px, py, color) in patch.enumerate_pixels() {
        if x + px < image.width() && y + py < image.height() {
            image.put_pixel(x + px, y + py, *color);
        }
    }
}

const INTER_TTF: &[u8] = include_bytes!("../assets/Inter.ttf");
const JETBRAINS_MONO_TTF: &[u8] = include_bytes!("../assets/JetBrainsMono.ttf");

fn font_for_family(family: &str) -> &'static FontArc {
    static INTER: OnceLock<FontArc> = OnceLock::new();
    static MONO: OnceLock<FontArc> = OnceLock::new();
    let family = family.to_ascii_lowercase();
    if family.contains("mono") || family.contains("jetbrains") || family.contains("code") {
        MONO.get_or_init(|| {
            FontArc::try_from_slice(JETBRAINS_MONO_TTF).expect("bundled JetBrains Mono is valid")
        })
    } else {
        INTER.get_or_init(|| FontArc::try_from_slice(INTER_TTF).expect("bundled Inter is valid"))
    }
}

fn text_line_width(font: &FontArc, scale: PxScale, line: &str) -> f32 {
    let scaled = font.as_scaled(scale);
    let mut last = None;
    let mut width = 0.0;
    for character in line.chars() {
        let glyph = font.glyph_id(character);
        if let Some(previous) = last {
            width += scaled.kern(previous, glyph);
        }
        width += scaled.h_advance(glyph);
        last = Some(glyph);
    }
    width
}

/// Rasterize the same Unicode text written to the sidecar. The bundled fonts
/// cover normal UI text, while `ab_glyph` uses each face's .notdef glyph for a
/// character outside that specific font rather than silently dropping it.
fn draw_text(
    image: &mut RgbaImage,
    text: &str,
    color: RgbaColor,
    point_size: f64,
    bold: bool,
    text_width: f64,
    align: &str,
    transform: &Transform,
    family: &str,
) {
    let font = font_for_family(family);
    let scale = PxScale::from(point_size.max(1.0) as f32);
    let scaled = font.as_scaled(scale);
    let line_height = scaled.height().max(point_size as f32);
    let lines: Vec<&str> = text.split('\n').collect();
    for (line_index, line) in lines.iter().enumerate() {
        let logical_width = text_line_width(font, scale, line);
        let box_width = if text_width > 0.0 {
            text_width as f32
        } else {
            logical_width
        };
        let align_offset = match align {
            "center" => (box_width - logical_width) / 2.0,
            "right" => box_width - logical_width,
            _ => 0.0,
        };
        let mut pen_x = align_offset;
        let pen_y = line_index as f32 * line_height + scaled.ascent();
        let mut last: Option<GlyphId> = None;
        for character in line.chars() {
            let glyph_id = font.glyph_id(character);
            if let Some(previous) = last {
                pen_x += scaled.kern(previous, glyph_id);
            }
            let glyph = glyph_id.with_scale_and_position(scale, point(pen_x, pen_y));
            draw_glyph(image, font, glyph, color, bold, transform);
            pen_x += scaled.h_advance(glyph_id);
            last = Some(glyph_id);
        }
    }
}

fn draw_glyph(
    image: &mut RgbaImage,
    font: &FontArc,
    glyph: ab_glyph::Glyph,
    color: RgbaColor,
    bold: bool,
    transform: &Transform,
) {
    let Some(outline) = font.outline_glyph(glyph) else {
        return;
    };
    let bounds = outline.px_bounds();
    // Inter's bundled face is regular. A one-pixel local overpaint produces a
    // faithful enough bold face at screenshot sizes while preserving advances.
    let weight = bold.then_some(1.0_f64);
    outline.draw(|x, y, coverage| {
        let local = [
            bounds.min.x as f64 + x as f64,
            bounds.min.y as f64 + y as f64,
        ];
        blend_coverage(image, transformed(local, transform), color, coverage);
        if let Some(weight) = weight {
            blend_coverage(
                image,
                transformed([local[0] + weight, local[1]], transform),
                color,
                coverage,
            );
        }
    });
}

fn blend_coverage(image: &mut RgbaImage, point: Point, mut color: RgbaColor, coverage: f32) {
    color[3] = (color[3] as f32 * coverage.clamp(0.0, 1.0)).round() as u8;
    blend_pixel(
        image,
        point[0].round() as i32,
        point[1].round() as i32,
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> RgbaImage {
        RgbaImage::from_pixel(80, 60, ImageRgba([240, 240, 240, 255]))
    }

    #[test]
    fn common_annotations_render_and_undo() {
        let mut document = Document::from_image(PathBuf::from("test.png"), image());
        let style = EditStyle {
            color: "#ff0000ff".into(),
            width: 4,
            ..Default::default()
        };
        document
            .add_annotation(Tool::Arrow, &[[5.0, 5.0], [65.0, 20.0]], &style)
            .unwrap();
        document
            .add_annotation(Tool::Box, &[[12.0, 22.0], [50.0, 48.0]], &style)
            .unwrap();
        document
            .add_annotation(
                Tool::Pen,
                &[[2.0, 55.0], [25.0, 45.0], [45.0, 55.0]],
                &style,
            )
            .unwrap();
        let rendered = document.render_export().unwrap();
        assert_ne!(rendered, image());
        assert!(document.can_undo());
        assert!(document.undo());
        assert_eq!(document.items().len(), 2);
        assert!(document.redo());
        assert_eq!(document.items().len(), 3);
    }

    #[test]
    fn bundled_fonts_rasterize_unicode_and_honor_alignment() {
        let base = image();
        let inter_style = EditStyle {
            color: "#101010ff".into(),
            text: "café Ω".into(),
            family: "Inter".into(),
            point_size: 18,
            text_width: 70.0,
            align: "right".into(),
            ..Default::default()
        };
        let mono_style = EditStyle {
            family: "JetBrains Mono".into(),
            ..inter_style.clone()
        };
        let mut inter = Document::from_image(PathBuf::from("test.png"), base.clone());
        let mut mono = Document::from_image(PathBuf::from("test.png"), base.clone());
        inter
            .add_annotation(Tool::Text, &[[2.0, 3.0]], &inter_style)
            .unwrap();
        mono.add_annotation(Tool::Text, &[[2.0, 3.0]], &mono_style)
            .unwrap();
        let inter_pixels = inter.render_export().unwrap();
        let mono_pixels = mono.render_export().unwrap();
        assert_ne!(inter_pixels, base, "Unicode text creates raster pixels");
        assert_ne!(mono_pixels, base, "the mono face creates raster pixels");
        assert_ne!(
            inter_pixels, mono_pixels,
            "family selection reaches the bundled face"
        );
    }

    #[test]
    fn shape_strokes_extend_half_the_width_outside_the_sidecar_geometry() {
        let clear = RgbaImage::from_pixel(32, 32, ImageRgba([0, 0, 0, 0]));
        let style = EditStyle {
            color: "#ff0000ff".into(),
            width: 8,
            ..Default::default()
        };
        let mut rect = Document::from_image(PathBuf::from("rect.png"), clear.clone());
        rect.add_annotation(Tool::Box, &[[10.0, 10.0], [20.0, 20.0]], &style)
            .unwrap();
        let rendered = rect.render_export().unwrap();
        assert_eq!(rendered.get_pixel(6, 15)[3], 255);
        assert_eq!(rendered.get_pixel(23, 15)[3], 255);
        assert_eq!(rendered.get_pixel(5, 15)[3], 0);

        let mut ellipse = Document::from_image(PathBuf::from("ellipse.png"), clear);
        ellipse
            .add_annotation(Tool::Ellipse, &[[10.0, 10.0], [20.0, 20.0]], &style)
            .unwrap();
        let rendered = ellipse.render_export().unwrap();
        assert_eq!(rendered.get_pixel(23, 15)[3], 255);
        assert_eq!(rendered.get_pixel(24, 15)[3], 0);
    }

    #[test]
    fn reshape_selection_is_one_undoable_edit() {
        let mut document = Document::from_image(PathBuf::from("test.png"), image());
        document
            .add_annotation(
                Tool::Box,
                &[[10.0, 10.0], [30.0, 20.0]],
                &EditStyle::default(),
            )
            .unwrap();
        assert!(document.reshape_selection([40.0, 20.0, 40.0, 20.0]));
        let bounds = document.selection_bounds().unwrap();
        assert!((bounds[0] - 40.0).abs() < 0.01);
        assert!((bounds[1] - 20.0).abs() < 0.01);
        assert!((bounds[2] - 40.0).abs() < 0.01);
        assert!((bounds[3] - 20.0).abs() < 0.01);
        assert!(document.undo());
        assert_eq!(document.selection_bounds().unwrap(), [8.0, 8.0, 24.0, 14.0]);
        assert!(document.redo(), "reshape adds one redoable history entry");
    }

    #[test]
    fn every_persisted_tool_has_a_native_raster_path() {
        let mut base = image();
        for y in 0..base.height() {
            for x in 0..base.width() {
                base.put_pixel(x, y, ImageRgba([(x * 3) as u8, (y * 4) as u8, 120, 255]));
            }
        }
        let mut document = Document::from_image(PathBuf::from("test.png"), base.clone());
        let style = EditStyle {
            color: "#e3242bff".into(),
            fill: Some("#00ff0080".into()),
            text: "Test 7".into(),
            ..Default::default()
        };
        for (tool, points) in [
            (Tool::Arrow, vec![[2.0, 2.0], [22.0, 8.0]]),
            (Tool::Line, vec![[3.0, 15.0], [25.0, 15.0]]),
            (Tool::Box, vec![[30.0, 2.0], [48.0, 18.0]]),
            (Tool::Ellipse, vec![[52.0, 2.0], [72.0, 18.0]]),
            (Tool::Highlight, vec![[2.0, 22.0], [20.0, 34.0]]),
            (Tool::Pen, vec![[25.0, 30.0], [30.0, 22.0], [36.0, 32.0]]),
            (Tool::Text, vec![[42.0, 23.0]]),
            (Tool::Step, vec![[70.0, 38.0]]),
            (Tool::Pixelate, vec![[2.0, 42.0], [20.0, 58.0]]),
            (Tool::Blur, vec![[24.0, 42.0], [42.0, 58.0]]),
        ] {
            assert!(
                document
                    .add_annotation(tool, &points, &style)
                    .unwrap()
                    .is_some()
            );
        }
        document.set_effects(Effects {
            rounded: true,
            corner_radius: 6,
            fade: true,
            fade_height: 8,
        });
        let rendered = document.render_export().unwrap();
        assert_ne!(rendered, base);
        assert_eq!(
            rendered.get_pixel(0, 0)[3],
            0,
            "rounded effect applies after annotations"
        );
        assert!(
            rendered.get_pixel(0, 59)[3] < 255,
            "fade effect applies after annotations"
        );
    }

    #[test]
    fn crop_flattens_annotations_and_is_undoable() {
        let mut document = Document::from_image(PathBuf::from("test.png"), image());
        document
            .add_annotation(
                Tool::Box,
                &[[4.0, 4.0], [20.0, 20.0]],
                &EditStyle::default(),
            )
            .unwrap();
        document.crop([10.0, 10.0, 40.0, 30.0]).unwrap();
        assert_eq!(document.canvas_size(), (40, 30));
        assert!(document.items().is_empty());
        assert!(document.undo());
        assert_eq!(document.canvas_size(), (80, 60));
        assert_eq!(document.items().len(), 1);
    }

    #[test]
    fn autosave_reopens_editable_base_and_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("capture.png");
        image().save(&path).unwrap();
        let mut document = Document::open(&path).unwrap();
        let style = EditStyle {
            color: "#0033ffff".into(),
            ..Default::default()
        };
        document
            .add_annotation(Tool::Line, &[[2.0, 2.0], [60.0, 40.0]], &style)
            .unwrap();
        document.autosave_atomic().unwrap();
        assert!(sidecar::base_path(&path, 0).exists());
        assert!(sidecar::sidecar_path(&path).exists());
        let reopened = Document::open(&path).unwrap();
        assert!(!reopened.is_flattened_fallback());
        assert_eq!(reopened.items().len(), 1);
        assert_eq!(reopened.base(), &image());
        assert_eq!(reopened.render_export().unwrap(), load_rgba(&path).unwrap());
    }

    #[test]
    fn mismatched_sidecar_base_is_archived_before_editing_the_saved_image() {
        for (width, height) in [(80, 60), (40, 30)] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("capture.png");
            let original = image();
            original.save(&path).unwrap();
            Document::open(&path).unwrap().autosave_atomic().unwrap();
            let sidecar_before = fs::read(sidecar::sidecar_path(&path)).unwrap();
            let stale = RgbaImage::from_pixel(width, height, ImageRgba([10, 20, 30, 255]));
            stale.save(sidecar::base_path(&path, 0)).unwrap();
            let mut reopened = Document::open(&path).unwrap();
            assert!(reopened.is_flattened_fallback());
            assert!(reopened.write_block_reason().is_none());
            assert_eq!(reopened.render_preview().unwrap(), original);
            assert_eq!(load_rgba(&sidecar::base_path(&path, 0)).unwrap(), stale);
            reopened
                .add_annotation(Tool::Blur, &[[5., 5.], [30., 30.]], &EditStyle::default())
                .unwrap();
            reopened.autosave_atomic().unwrap();
            let backup = reopened.recovery_backup.get().unwrap();
            assert_eq!(
                fs::read(backup.join("capture.png.json")).unwrap(),
                sidecar_before
            );
            assert_eq!(
                load_rgba(&backup.join("capture.png.base.0.png")).unwrap(),
                stale
            );
            assert_eq!(load_rgba(&backup.join("capture.png")).unwrap(), original);
            let saved = Document::open(&path).unwrap();
            assert!(!saved.is_flattened_fallback());
            assert_eq!(saved.items().len(), 1);
            assert_eq!(saved.base(), &original);
        }
    }

    #[test]
    fn text_drafts_preview_without_saving_and_commit_as_one_undoable_edit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("text.png");
        let original = RgbaImage::from_pixel(240, 160, ImageRgba([240, 240, 240, 255]));
        original.save(&path).unwrap();
        let mut document = Document::open(&path).unwrap();
        let style = EditStyle {
            text: "Hello".into(),
            ..EditStyle::default()
        };
        let (draft, _) = document
            .text_draft_preview(None, [20., 20.], "Hello", &style)
            .unwrap();
        assert_ne!(draft, original);
        assert_eq!(document.items().len(), 0);
        assert!(!document.can_undo());
        assert_eq!(load_rgba(&path).unwrap(), original);
        let index = document
            .add_annotation(Tool::Text, &[[20., 20.]], &style)
            .unwrap()
            .unwrap();
        document.autosave_atomic().unwrap();
        let committed = document.render_export().unwrap();
        assert_eq!(draft, committed);
        let (replacement, _) = document
            .text_draft_preview(Some(index), [20., 20.], "Hello\nworld", &style)
            .unwrap();
        assert_ne!(replacement, committed);
        assert_eq!(load_rgba(&path).unwrap(), committed);
        assert!(document.set_text(index, "Hello\nworld".into()));
        document.autosave_atomic().unwrap();
        assert_eq!(load_rgba(&path).unwrap(), replacement);
        assert_eq!(Document::open(&path).unwrap().selected_text(), None);
        assert!(document.undo());
        assert_eq!(document.render_export().unwrap(), committed);
        assert!(document.redo());
        assert_eq!(document.render_export().unwrap(), replacement);
    }

    #[test]
    fn dragged_shapes_use_the_final_pointer_sample() {
        let points = [[5., 5.], [5.2, 5.1], [12., 10.], [70., 50.]];
        for tool in [
            Tool::Box,
            Tool::Ellipse,
            Tool::Highlight,
            Tool::Pixelate,
            Tool::Blur,
        ] {
            let item = item_for(tool, &points, &EditStyle::default(), &[])
                .unwrap()
                .unwrap();
            let rect = match item {
                Item::Rect { rect, .. }
                | Item::Ellipse { rect, .. }
                | Item::Highlight { rect, .. }
                | Item::Pixelate { rect, .. }
                | Item::Blur { rect, .. } => rect,
                _ => panic!("rectangle expected"),
            };
            assert_eq!(rect, [5., 5., 65., 45.], "{tool:?}");
        }
        for tool in [Tool::Line, Tool::Arrow] {
            let item = item_for(tool, &points, &EditStyle::default(), &[])
                .unwrap()
                .unwrap();
            match item {
                Item::Line { p1, p2, .. } | Item::Arrow { p1, p2, .. } => {
                    assert_eq!(p1, points[0]);
                    assert_eq!(p2, points[3]);
                }
                _ => panic!("line expected"),
            }
        }
        // Freehand retains every sample rather than reducing a drawn path.
        let item = item_for(Tool::Pen, &points, &EditStyle::default(), &[])
            .unwrap()
            .unwrap();
        assert!(matches!(item, Item::Freehand { points: path, .. } if path == points));
    }

    #[test]
    fn screenshot_blur_changes_saved_pixels_and_survives_reopening_and_undo() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("blur.png");
        let original = RgbaImage::from_fn(120, 100, |x, y| {
            let value = if (x / 3 + y / 3) % 2 == 0 { 0 } else { 255 };
            ImageRgba([value, value, value, 255])
        });
        original.save(&path).unwrap();
        let mut document = Document::open(&path).unwrap();
        document
            .add_annotation(
                Tool::Blur,
                &[[20., 20.], [20.2, 20.1], [40., 35.], [90., 80.]],
                &EditStyle::default(),
            )
            .unwrap();
        document.autosave_atomic().unwrap();
        let saved = load_rgba(&path).unwrap();
        assert_ne!(saved.get_pixel(40, 40), original.get_pixel(40, 40));
        assert_eq!(saved.get_pixel(5, 5), original.get_pixel(5, 5));
        let reopened = Document::open(&path).unwrap();
        assert_eq!(reopened.render_export().unwrap(), saved);
        assert!(document.undo());
        assert_eq!(document.render_export().unwrap(), original);
        assert!(document.redo());
        assert_eq!(document.render_export().unwrap(), saved);
    }

    #[test]
    fn unknown_sidecar_is_never_rewritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("capture.png");
        image().save(&path).unwrap();
        fs::create_dir_all(sidecar::sidecar_dir(&path)).unwrap();
        fs::write(
            sidecar::sidecar_path(&path),
            r#"{"version":1,"bases":1,"items":[],"effects":{},"future_field":{"keep":true}}"#,
        )
        .unwrap();
        image().save(sidecar::base_path(&path, 0)).unwrap();
        let document = Document::open(&path).unwrap();
        assert!(document.is_flattened_fallback());
        assert!(document.autosave_atomic().is_err());
        assert!(
            fs::read_to_string(sidecar::sidecar_path(&path))
                .unwrap()
                .contains("future_field")
        );
    }

    #[test]
    fn selection_drag_previews_move_before_commit_and_preserve_one_undo_step() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("drag.png");
        let base = RgbaImage::from_fn(160, 120, |x, y| {
            let value = if (x / 3 + y / 3) % 2 == 0 { 0 } else { 255 };
            ImageRgba([value, value, value, 255])
        });
        for tool in [Tool::Box, Tool::Text, Tool::Blur, Tool::Pixelate] {
            base.save(&path).unwrap();
            let mut document = Document::from_image(path.clone(), base.clone());
            document
                .add_annotation(
                    tool,
                    &[[10., 10.], [40., 40.]],
                    &EditStyle {
                        text: "Drag".into(),
                        ..EditStyle::default()
                    },
                )
                .unwrap();
            document.autosave_atomic().unwrap();
            let original = document.render_export().unwrap();
            let original_bounds = document.selection_bounds().unwrap();
            let undo_count = document.undo.len();
            let snapshot = document.selection_drag_preview().unwrap();
            for delta in [[12., 5.], [25., 15.], [40., 20.]] {
                let (preview, bounds) = snapshot.render(delta).unwrap();
                assert_ne!(preview, original, "{tool:?}");
                assert_eq!(
                    bounds,
                    [
                        original_bounds[0] + delta[0],
                        original_bounds[1] + delta[1],
                        original_bounds[2],
                        original_bounds[3]
                    ]
                );
                assert_eq!(document.render_export().unwrap(), original);
                assert_eq!(load_rgba(&path).unwrap(), original);
                assert_eq!(document.undo.len(), undo_count);
            }
            assert!(!document.translate_selection([0., 0.]));
            assert_eq!(document.undo.len(), undo_count);
            let (final_preview, _) = snapshot.render([40., 20.]).unwrap();
            assert!(document.translate_selection([40., 20.]));
            assert_eq!(document.undo.len(), undo_count + 1);
            assert_eq!(document.render_export().unwrap(), final_preview);
            document.autosave_atomic().unwrap();
            assert_eq!(load_rgba(&path).unwrap(), final_preview);
            assert!(document.undo());
            assert_eq!(document.render_export().unwrap(), original);
            assert!(document.redo());
            assert_eq!(document.render_export().unwrap(), final_preview);
        }
    }

    #[test]
    fn resize_rotated_annotations_tracks_target_dimensions_and_preserves_centered_rotation() {
        for degrees in [0., 30., 90., 180., 270.] {
            let mut document = Document::from_image(PathBuf::from("test.png"), image());
            document
                .add_annotation(
                    Tool::Blur,
                    &[[100., 100.], [240., 180.]],
                    &EditStyle::default(),
                )
                .unwrap();
            document.set_selection_rotation(degrees);
            let [x, y, w, h] = document.selection_bounds().unwrap();
            let target = if degrees == 30. {
                [x, y, w * 1.2, h * 1.2]
            } else {
                [x, y, w * 1.5, h * 0.8]
            };
            let snapshot = document.selection_drag_preview().unwrap();
            let (pixels, _) = snapshot.render_edit(SelectionEdit::Resize(target)).unwrap();
            assert!(document.reshape_selection(target));
            let actual = document.selection_bounds().unwrap();
            for i in 0..4 {
                assert!(
                    (actual[i] - target[i]).abs() < 0.01,
                    "{degrees}: {actual:?} vs {target:?}"
                );
            }
            assert_eq!(document.render_export().unwrap(), pixels);
            assert!(document.undo());
            assert_eq!(document.selection_bounds(), Some([x, y, w, h]));
        }
    }

    #[test]
    fn eccentric_ellipse_hit_testing_rejects_empty_space_at_every_zoom() {
        let mut document = Document::from_image(PathBuf::from("test.png"), image());
        document
            .add_annotation(
                Tool::Ellipse,
                &[[100., 100.], [500., 120.]],
                &EditStyle::default(),
            )
            .unwrap();
        for scale in [0.1, 0.5, 1., 4.] {
            let tolerance = 6. / scale;
            assert_eq!(
                document.select_at_with_tolerance([500. + tolerance + 10., 110.], tolerance),
                None
            );
            assert_eq!(
                document.select_at_with_tolerance([500. + tolerance * 0.8, 110.], tolerance),
                Some(0)
            );
        }
        assert_eq!(document.select_at_with_tolerance([600., 110.], 6.), None);
        document.base = RgbaImage::from_pixel(700, 200, ImageRgba([255, 255, 255, 255]));
        let rendered = document.render_export().unwrap();
        assert_eq!(rendered.get_pixel(480, 110).0, [255, 255, 255, 255]);
        assert_ne!(rendered.get_pixel(499, 110).0, [255, 255, 255, 255]);
    }

    #[test]
    fn nonzero_origin_transform_roundtrip_rotated_reselection_and_text_caret() {
        let transform = Transform {
            pos: [230., 140.],
            origin: [75., 48.],
            rotation: 45.,
        };
        for p in [[0., 0.], [75., 48.], [300., 150.]] {
            let actual = untransformed(transformed(p, &transform), &transform);
            assert!((actual[0] - p[0]).abs() < 1e-8 && (actual[1] - p[1]).abs() < 1e-8);
        }
        let mut document = Document::from_image(PathBuf::from("test.png"), image());
        document
            .add_annotation(
                Tool::Box,
                &[[100., 100.], [240., 180.]],
                &EditStyle::default(),
            )
            .unwrap();
        document.set_selection_rotation(45.);
        let item = &document.items[0];
        let edge = transformed([170., 100.], super::transform(item));
        assert_eq!(document.select_at(edge), Some(0));
        document
            .add_annotation(
                Tool::Text,
                &[[300., 200.]],
                &EditStyle {
                    text: "Rotate me".into(),
                    ..EditStyle::default()
                },
            )
            .unwrap();
        document.set_selection_rotation(45.);
        let index = document.selected_index().unwrap();
        let text = "Rotate me";
        let (_, caret, height) = document
            .text_draft_geometry(Some(index), [300., 200.], text, 3, &EditStyle::default())
            .unwrap();
        let theta = 45_f64.to_radians();
        let click = [
            caret[0] - theta.sin() * height / 2.,
            caret[1] + theta.cos() * height / 2.,
        ];
        assert_eq!(
            document.text_cursor_at(
                Some(index),
                [300., 200.],
                text,
                &EditStyle::default(),
                click
            ),
            Some(3)
        );
        let quads = document
            .text_selection_quads(Some(index), [300., 200.], text, 0..3, &EditStyle::default())
            .unwrap();
        assert_eq!(quads.len(), 3);
        for quad in quads {
            let edge = [quad[1][0] - quad[0][0], quad[1][1] - quad[0][1]];
            assert!((edge[0] - edge[1]).abs() < 1e-6);
        }
    }

    #[test]
    fn translated_selection_changes_hit_bounds() {
        let mut document = Document::from_image(PathBuf::from("test.png"), image());
        document
            .add_annotation(
                Tool::Ellipse,
                &[[10.0, 10.0], [30.0, 30.0]],
                &EditStyle::default(),
            )
            .unwrap();
        assert_eq!(document.select_at([30.0, 20.0]), Some(0));
        assert!(document.translate_selection([30.0, 0.0]));
        assert_eq!(document.select_at([20.0, 20.0]), None);
        assert_eq!(document.select_at([60.0, 20.0]), Some(0));
    }
}
