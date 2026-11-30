use image::RgbaImage;
use std::{io::Cursor, path::Path};
use wondershot_core::{ai, bgremove, graph, settings::Settings, sidecar};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiTool {
    Redact,
    Simplify,
    RemoveBackground,
}

pub enum AiOutput {
    Redactions(Vec<ai::RectPx>),
    Simplified(Vec<ai::SimplifyRegion>),
    BackgroundRemoved(RgbaImage),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_devices_groups_known_capture_kinds_and_ignores_unknown_ones() {
        assert_eq!(
            MediaDevices::from_capture_devices(vec![
                ("audioinput".into(), "Desk mic".into()),
                ("videoinput".into(), "USB camera".into()),
                ("monitor".into(), "Not selectable".into()),
            ]),
            MediaDevices {
                microphone: vec!["Desk mic".into()],
                camera: vec!["USB camera".into()],
            }
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaDevices {
    pub microphone: Vec<String>,
    pub camera: Vec<String>,
}

impl MediaDevices {
    fn from_capture_devices(devices: Vec<(String, String)>) -> Self {
        let mut media = Self::default();
        for (kind, label) in devices {
            match kind.as_str() {
                "audioinput" => media.microphone.push(label),
                "videoinput" => media.camera.push(label),
                _ => {}
            }
        }
        media
    }
}

/// Enumerate selectable recording inputs using the same backend that resolves
/// microphone and camera labels during recording. It never prompts a browser
/// media permission request; unavailable platform backends yield empty lists.
pub fn media_devices() -> Result<MediaDevices, String> {
    Ok(MediaDevices::from_capture_devices(
        wondershot_core::record::recorder::list_capture_devices(),
    ))
}

pub fn ai_configured(settings: &Settings) -> bool {
    ["ai_endpoint", "ai_model"].iter().all(|key| {
        settings
            .extra
            .get(*key)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// Verify the configured OpenAI-compatible endpoint without submitting an AI
/// edit. Run this off GPUI's UI thread because it performs network I/O.
pub fn test_ai_connection(settings: &Settings) -> Result<String, String> {
    ai::test_endpoint(
        settings
            .extra
            .get("ai_endpoint")
            .map(String::as_str)
            .unwrap_or_default(),
        settings
            .extra
            .get("ai_model")
            .map(String::as_str)
            .unwrap_or_default(),
        settings
            .extra
            .get("ai_api_key")
            .map(String::as_str)
            .unwrap_or_default(),
    )
}

/// Resolve the Entra client ID configured in the shared Settings file.
pub fn graph_client_id(settings: &Settings) -> String {
    graph::configured_client_id(
        settings
            .extra
            .get("graph_client_id")
            .map(String::as_str)
            .unwrap_or_default(),
    )
}

/// Begin browser-based Microsoft authentication. The caller opens
/// [`graph::InteractiveAuth::authorize_url`] and must pass the deep-link
/// callback to [`finish_graph_interactive_auth`] from a worker thread.
pub fn begin_graph_interactive_auth(settings: &Settings) -> graph::InteractiveAuth {
    graph::InteractiveAuth::begin(&graph_client_id(settings))
}

/// Validate the `wondershot://auth` callback and exchange its code. The caller
/// saves the result if the sign-in attempt is still current.
pub fn finish_graph_interactive_auth(
    auth: &graph::InteractiveAuth,
    callback: &str,
) -> Result<graph::GraphConnection, String> {
    auth.exchange(callback)
}

/// Search SharePoint sites using the connected Microsoft account. The returned
/// site IDs feed [`sharepoint_site_drives`].
pub fn sharepoint_sites(query: &str) -> Result<Vec<serde_json::Value>, String> {
    graph::discover_sites(query)
}

/// Return SharePoint document libraries for a site. Persist a selected drive's
/// `id` as `graph_drive_id` to make OneDrive sharing target that library.
pub fn sharepoint_site_drives(site_id: &str) -> Result<Vec<serde_json::Value>, String> {
    graph::discover_site_drives(site_id)
}

pub fn edit_with_ai(tool: AiTool, path: &Path, settings: &Settings) -> Result<AiOutput, String> {
    let base = sidecar::base_path(path, 0);
    let image = image::open(if base.is_file() { &base } else { path })
        .map_err(|e| e.to_string())?
        .into_rgba8();
    if tool == AiTool::RemoveBackground {
        let model = bgremove::ensure_model(|_| {})?;
        let mask = bgremove::remove_background(&image, &model)?;
        return Ok(AiOutput::BackgroundRemoved(mask));
    }
    if !ai_configured(settings) {
        return Err("Configure an AI endpoint and model in Settings".into());
    }
    let key = settings
        .extra
        .get("ai_api_key")
        .map(String::as_str)
        .unwrap_or_default();
    let endpoint = &settings.extra["ai_endpoint"];
    let model = &settings.extra["ai_model"];
    let mut buffer = Cursor::new(Vec::new());
    image
        .write_to(&mut buffer, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    let png = buffer.into_inner();
    match tool {
        AiTool::Redact => ai::redact_regions(
            &png,
            image.width() as i32,
            image.height() as i32,
            endpoint,
            key,
            model,
        )
        .map(AiOutput::Redactions),
        AiTool::Simplify => {
            ai::simplify_regions(&image, &png, endpoint, key, model).map(AiOutput::Simplified)
        }
        AiTool::RemoveBackground => unreachable!(),
    }
}
