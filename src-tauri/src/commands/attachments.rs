use base64::Engine;
use tauri::State;

use mcp_chat_core::attachments::{self as attachment_files, Attachment};

use crate::error::{CmdResult, cmd_err};
use crate::state::AppState;

#[tauri::command]
pub async fn stage_attachments(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> CmdResult<Vec<Attachment>> {
    attachment_files::stage(&state.engine.attachments_dir, &paths)
        .await
        .map_err(cmd_err)
}

#[tauri::command]
pub async fn stage_attachment_bytes(
    state: State<'_, AppState>,
    data: String,
    name: Option<String>,
) -> CmdResult<Attachment> {
    attachment_files::stage_image(&state.engine.attachments_dir, &data, name.as_deref())
        .await
        .map_err(cmd_err)
}

#[tauri::command]
pub async fn read_clipboard_image(state: State<'_, AppState>) -> CmdResult<Attachment> {
    let root = state.engine.attachments_dir.clone();
    let png = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
        let image = clipboard.get_image().map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        {
            let mut encoder =
                png::Encoder::new(&mut bytes, image.width as u32, image.height as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
            writer
                .write_image_data(&image.bytes)
                .map_err(|error| error.to_string())?;
        }
        Ok(bytes)
    })
    .await
    .map_err(|error| format!("Clipboard task failed: {error}"))?
    .map_err(|error| format!("Clipboard image unavailable: {error}"))?;
    attachment_files::stage_image_bytes(&root, &png, Some("clipboard.png"))
        .await
        .map_err(cmd_err)
}

#[tauri::command]
pub async fn discard_staged_attachments(
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> CmdResult<()> {
    attachment_files::discard_pending(&state.engine.attachments_dir, &ids).await;
    Ok(())
}

/// Stage a file the browser read into memory.
///
/// The desktop normally stages by path (`stage_attachments`), but a file dropped
/// onto the window in the web build has no path: the UI reads it with
/// `FileReader` and sends a data URL. This is the same entry point the server
/// exposes under the same name.
#[tauri::command]
pub async fn stage_attachment_upload(
    state: State<'_, AppState>,
    data: String,
    name: Option<String>,
) -> CmdResult<Attachment> {
    let payload = data
        .split_once(',')
        .filter(|(prefix, _)| prefix.starts_with("data:"))
        .map(|(_, payload)| payload)
        .unwrap_or(&data);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .map_err(|_| "The upload is not valid base64.".to_string())?;
    if bytes.is_empty() {
        return Err("The file is empty.".into());
    }
    if bytes.len() as u64 > attachment_files::MAX_TOTAL_BYTES {
        return Err("The file is larger than 25 MB.".into());
    }

    let name = safe_upload_name(name.as_deref().unwrap_or("file"));
    let slot = state.data_dir.join("uploads").join(mcp_chat_core::new_id());
    tokio::fs::create_dir_all(&slot)
        .await
        .map_err(|error| error.to_string())?;
    let temp = slot.join(&name);
    tokio::fs::write(&temp, &bytes)
        .await
        .map_err(|error| error.to_string())?;
    let staged =
        attachment_files::stage(&state.engine.attachments_dir, &[temp.display().to_string()]).await;
    let _ = tokio::fs::remove_dir_all(&slot).await;

    // One upload is one file, and the caller expects a single `Attachment`.
    staged
        .map_err(cmd_err)?
        .into_iter()
        .next()
        .ok_or_else(|| "The upload produced no attachment.".to_string())
}

/// Keep only the file name, and drop characters a path cannot carry.
fn safe_upload_name(raw: &str) -> String {
    let base = std::path::Path::new(raw)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.trim().is_empty() {
        "file".to_owned()
    } else {
        cleaned
    }
}
