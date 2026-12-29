//! Read-only preview for `file://` links inside an explicit directory allowlist.
//!
//! Used by both the desktop shell and headless server so Markdown artifact links
//! (such as `~/.gemini/antigravity-cli/brain/.../learning_proposal.md`) can be
//! opened without asking the model to repeat the file contents in chat.

use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Serialize;
use tokio::fs;
use tokio::io::AsyncReadExt;
use url::Url;

use crate::attachments::image_mime;

pub const MAX_FILE_BYTES: u64 = 512 * 1024;
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalFilePreview {
    pub path: String,
    pub content: String,
    pub size: u64,
    pub truncated: bool,
    pub binary: bool,
    pub mime: Option<String>,
    pub data_url: Option<String>,
}

/// Convert a `file://` URL into a local filesystem path, stripping fragments
/// (like `#L10-L20`) and rejecting non-`file` schemes, remote hosts, or NUL bytes.
pub fn parse_file_url(raw: &str) -> Result<PathBuf, String> {
    let parsed = Url::parse(raw.trim()).map_err(|_| "Invalid file URL.".to_string())?;
    if parsed.scheme() != "file" {
        return Err("Only file:// links can be previewed.".into());
    }
    let path = parsed
        .to_file_path()
        .map_err(|_| "Invalid file URL.".to_string())?;
    if path.to_string_lossy().contains('\0') {
        return Err("Invalid file path.".into());
    }
    Ok(path)
}

/// Canonicalized Antigravity artifact directories that currently exist on disk.
pub fn default_artifact_roots() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else {
        return Vec::new();
    };
    let home = PathBuf::from(home);
    let candidates = [
        home.join(".gemini").join("antigravity-cli").join("brain"),
        home.join(".gemini").join("antigravity").join("brain"),
    ];
    candidates
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect()
}

fn display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        return stripped.to_owned();
    }
    raw.into_owned()
}

/// Read a `file://` URL only if its canonicalized target sits inside one of
/// `allowed_roots`. Symlinks and `..` segments pointing outside are rejected.
pub async fn read_local_file_url(
    raw_url: &str,
    allowed_roots: &[PathBuf],
) -> Result<LocalFilePreview, String> {
    let raw_path = parse_file_url(raw_url)?;
    let canonical = raw_path
        .canonicalize()
        .map_err(|_| "File was not found.".to_string())?;
    let inside = allowed_roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| canonical.starts_with(&root));
    if !inside {
        return Err("File path is outside the allowed preview folders.".into());
    }

    let metadata = fs::metadata(&canonical)
        .await
        .map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("Path is not a file.".into());
    }
    let size = metadata.len();
    let mut head = [0u8; 16];
    let head_len = fs::File::open(&canonical)
        .await
        .map_err(|error| error.to_string())?
        .read(&mut head)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(mime) = image_mime(&head[..head_len]) {
        let data_url = if size > MAX_IMAGE_BYTES {
            None
        } else {
            let mut bytes = Vec::with_capacity(size as usize);
            fs::File::open(&canonical)
                .await
                .map_err(|error| error.to_string())?
                .take(MAX_IMAGE_BYTES + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|error| error.to_string())?;
            if bytes.len() as u64 > MAX_IMAGE_BYTES {
                None
            } else {
                Some(format!(
                    "data:{mime};base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                ))
            }
        };
        return Ok(LocalFilePreview {
            path: display_path(&canonical),
            content: String::new(),
            size,
            truncated: false,
            binary: true,
            mime: Some(mime.to_owned()),
            data_url,
        });
    }

    let mut bytes = Vec::with_capacity(MAX_FILE_BYTES as usize + 1);
    fs::File::open(&canonical)
        .await
        .map_err(|error| error.to_string())?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| error.to_string())?;
    let truncated = bytes.len() as u64 > MAX_FILE_BYTES;
    if truncated {
        bytes.truncate(MAX_FILE_BYTES as usize);
    }
    let binary = bytes.contains(&0);
    let content = if binary {
        String::new()
    } else {
        String::from_utf8_lossy(&bytes).to_string()
    };
    Ok(LocalFilePreview {
        path: display_path(&canonical),
        content,
        size,
        truncated,
        binary,
        mime: None,
        data_url: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn file_url(path: &std::path::Path) -> String {
        Url::from_file_path(path).expect("valid file url").into()
    }

    #[test]
    fn parse_file_url_strips_fragments_and_decodes_spaces() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("my note.md");
        let url = format!("{}#L10-L20", file_url(&target));
        let parsed = parse_file_url(&url).expect("parse");
        assert_eq!(parsed, target);
    }

    #[test]
    fn parse_file_url_rejects_non_file_schemes() {
        assert!(parse_file_url("https://example.com/a.md").is_err());
        assert!(parse_file_url("mailto:test@example.com").is_err());
        assert!(parse_file_url("not a url").is_err());
    }

    #[tokio::test]
    async fn reads_file_inside_allowed_root_and_secondary_root() {
        let workspace = tempdir().expect("workspace");
        let brain = tempdir().expect("brain");
        let ws_file = workspace.path().join("notes.md");
        let brain_file = brain.path().join("learning_proposal.md");
        fs::write(&ws_file, "# Workspace").await.expect("write ws");
        fs::write(&brain_file, "# Proposal")
            .await
            .expect("write brain");

        let roots = vec![workspace.path().to_path_buf(), brain.path().to_path_buf()];
        let first = read_local_file_url(&file_url(&ws_file), &roots)
            .await
            .expect("read ws");
        assert_eq!(first.content, "# Workspace");
        assert!(!first.truncated);
        assert!(!first.binary);

        let second = read_local_file_url(&format!("{}#L1-L2", file_url(&brain_file)), &roots)
            .await
            .expect("read brain");
        assert_eq!(second.content, "# Proposal");
    }

    #[tokio::test]
    async fn rejects_outside_paths_and_parent_traversal() {
        let allowed = tempdir().expect("allowed");
        let outside = tempdir().expect("outside");
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "nope").await.expect("write secret");

        let roots = vec![allowed.path().to_path_buf()];
        assert!(
            read_local_file_url(&file_url(&secret), &roots)
                .await
                .is_err()
        );

        let traversal = format!(
            "{}/../{}/secret.txt",
            file_url(allowed.path()).trim_end_matches('/'),
            outside
                .path()
                .file_name()
                .expect("dir name")
                .to_string_lossy()
        );
        assert!(read_local_file_url(&traversal, &roots).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_escaping_allowed_root() {
        let allowed = tempdir().expect("allowed");
        let outside = tempdir().expect("outside");
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "nope").await.expect("write secret");
        let link = allowed.path().join("escape.txt");
        std::os::unix::fs::symlink(&secret, &link).expect("symlink");

        let roots = vec![allowed.path().to_path_buf()];
        assert!(read_local_file_url(&file_url(&link), &roots).await.is_err());
    }

    #[tokio::test]
    async fn truncates_large_text_and_flags_binary_files() {
        let allowed = tempdir().expect("allowed");
        let large = allowed.path().join("large.txt");
        fs::write(&large, vec![b'a'; MAX_FILE_BYTES as usize + 128])
            .await
            .expect("write large");
        let bin = allowed.path().join("data.bin");
        fs::write(&bin, [1u8, 2, 0, 3]).await.expect("write bin");

        let roots = vec![allowed.path().to_path_buf()];
        let large_preview = read_local_file_url(&file_url(&large), &roots)
            .await
            .expect("read large");
        assert!(large_preview.truncated);
        assert_eq!(large_preview.content.len(), MAX_FILE_BYTES as usize);

        let bin_preview = read_local_file_url(&file_url(&bin), &roots)
            .await
            .expect("read bin");
        assert!(bin_preview.binary);
        assert!(bin_preview.content.is_empty());
        assert!(bin_preview.data_url.is_none());
    }
}
