use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};
use tauri::Emitter;

use crate::{
    is_markdown_path, join_under_root, lock_workspace_root, normalize_client_sha256_hex,
    rel_path_components_ok, sanitize_io_error, sha256_hex_bytes, MarkdownFileSignature,
    WorkspaceState,
};
use crate::{semantic_index, thought_parser, thought_reconcile, vault_config};

// ---------------------------------------------------------------------------
// Markdown file read / write / delete
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn read_markdown_file(
    rel_path: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<String, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = rel_path.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let joined = join_under_root(&canonical_root, &rel_path)?;
        let canonical_file =
            fs::canonicalize(&joined).map_err(|e| sanitize_io_error(e, "resolving file path"))?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err("path escapes root".to_string());
        }
        if !is_markdown_path(&canonical_file) {
            return Err("not a markdown file".to_string());
        }
        fs::read_to_string(&canonical_file).map_err(|e| sanitize_io_error(e, "reading file"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn get_markdown_file_signature(
    rel_path: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<MarkdownFileSignature, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = rel_path.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let joined = join_under_root(&canonical_root, &rel_path)?;
        let canonical_file =
            fs::canonicalize(&joined).map_err(|e| sanitize_io_error(e, "resolving file path"))?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err("path escapes root".to_string());
        }
        if !is_markdown_path(&canonical_file) {
            return Err("not a markdown file".to_string());
        }
        let meta = fs::metadata(&canonical_file)
            .map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
        let modified = meta
            .modified()
            .map_err(|e| sanitize_io_error(e, "reading file modified time"))?;
        let modified_ns = modified
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "file modified time is before unix epoch".to_string())?
            .as_nanos()
            .to_string();
        Ok(MarkdownFileSignature {
            size_bytes: meta.len(),
            modified_ns,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn write_markdown_file(
    rel_path: String,
    content: String,
    disk_baseline_sha256: Option<String>,
    state: tauri::State<'_, WorkspaceState>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = rel_path.trim().to_string();
    let last_self_write = Arc::clone(&state.last_self_write);
    let re_root = canonical_root.clone();
    let re_rel = rel_path.clone();
    let app_re = app_handle.clone();
    let promotions = tauri::async_runtime::spawn_blocking({
        let rel_path_for_key = rel_path.clone();
        move || {
            let inner = (|| -> Result<Vec<thought_parser::ThoughtMaturityChangedPayload>, String> {
                let joined = join_under_root(&canonical_root, &rel_path)?;

                let mut old_content: Option<String> = None;

                if joined.exists() {
                    // Existing file: canonicalize to resolve symlinks and verify safety
                    let canonical_file = fs::canonicalize(&joined)
                        .map_err(|e| sanitize_io_error(e, "resolving file path"))?;
                    if !canonical_file.starts_with(&canonical_root) {
                        return Err("path escapes root".to_string());
                    }
                    if !is_markdown_path(&canonical_file) {
                        return Err("not a markdown file".to_string());
                    }
                    let disk_bytes =
                        fs::read(&canonical_file).map_err(|e| sanitize_io_error(e, "reading file"))?;
                    let actual_hash = sha256_hex_bytes(&disk_bytes);
                    let baseline_raw = disk_baseline_sha256.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let expected_hash = baseline_raw
                        .ok_or_else(|| {
                            "DISK_BASELINE_REQUIRED: diskBaselineSha256 is required when overwriting an existing file"
                                .to_string()
                        })
                        .and_then(normalize_client_sha256_hex)?;
                    if actual_hash != expected_hash {
                        return Err(
                            "DISK_CONFLICT: file changed on disk before save; reload the note and merge if needed"
                                .to_string(),
                        );
                    }
                    let old_s = String::from_utf8(disk_bytes)
                        .map_err(|_| "DISK_READ_UTF8: file is not valid UTF-8".to_string())?;
                    old_content = Some(old_s);
                    fs::write(&canonical_file, &content)
                        .map_err(|e| sanitize_io_error(e, "writing file"))?;
                } else {
                    // New file: canonicalize parent to prevent symlink escape
                    if !is_markdown_path(&joined) {
                        return Err("not a markdown file".to_string());
                    }
                    if let Some(parent) = joined.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|e| sanitize_io_error(e, "creating parent directories"))?;
                        let canonical_parent = fs::canonicalize(parent)
                            .map_err(|e| sanitize_io_error(e, "resolving parent directory path"))?;
                        if !canonical_parent.starts_with(&canonical_root) {
                            return Err("path escapes root".to_string());
                        }
                        let file_name = joined
                            .file_name()
                            .ok_or_else(|| "invalid file name".to_string())?;
                        let canonical_file = canonical_parent.join(file_name);
                        fs::write(&canonical_file, &content)
                            .map_err(|e| sanitize_io_error(e, "writing file"))?;
                    } else {
                        return Err("invalid path".to_string());
                    }
                }

                let promos = if let Some(old) = old_content {
                    thought_parser::detect_thought_maturity_promotions(&rel_path, &old, &content)
                } else {
                    Vec::new()
                };
                Ok(promos)
            })();

            if inner.is_ok() {
                let mut lw = match last_self_write.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *lw = Some((rel_path_for_key, Instant::now()));
            }

            inner
        }
    })
    .await
    .map_err(|e| e.to_string())??;

    tauri::async_runtime::spawn(async move {
        let _ = tauri::async_runtime::spawn_blocking(move || {
            semantic_index::incremental_reindex_note(&re_root, &app_re, &re_rel)
        })
        .await;
    });

    for p in promotions {
        let _ = app_handle.emit("thought-maturity-changed", p);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn delete_markdown_file(
    rel_path: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = rel_path.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let joined = join_under_root(&canonical_root, &rel_path)?;
        let meta = fs::symlink_metadata(&joined).map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
        if meta.file_type().is_symlink() {
            return Err("cannot delete symlink".to_string());
        }
        if !meta.is_file() {
            return Err("not a file".to_string());
        }
        if !is_markdown_path(&joined) {
            return Err("not a markdown file".to_string());
        }
        let canon = fs::canonicalize(&joined).map_err(|e| sanitize_io_error(e, "resolving file path"))?;
        if !canon.starts_with(&canonical_root) {
            return Err("path escapes root".to_string());
        }
        fs::remove_file(&joined).map_err(|e| sanitize_io_error(e, "deleting file"))
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Image asset persistence
// ---------------------------------------------------------------------------

/// Determine the MIME type and file extension from raw image bytes (magic-number detection).
fn detect_image_type(data: &[u8]) -> Option<(&'static str, &'static str)> {
    if data.starts_with(b"\x89PNG") {
        Some(("image/png", "png"))
    } else if data.starts_with(b"\xFF\xD8\xFF") {
        Some(("image/jpeg", "jpg"))
    } else if data.starts_with(b"GIF8") {
        Some(("image/gif", "gif"))
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some(("image/webp", "webp"))
    } else if data.starts_with(b"<svg") || data.starts_with(b"<?xml") {
        Some(("image/svg+xml", "svg"))
    } else {
        None
    }
}

/// Compute a relative path from `from_dir` to `to_path` (both workspace-root-relative, `/`-separated).
/// Example: from_dir="notes/sub", to_path="attachments/img.png" → "../../attachments/img.png"
pub(crate) fn relative_path_between(from_dir: &str, to_path: &str) -> String {
    let from_parts: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to_parts: Vec<&str> = to_path.split('/').filter(|s| !s.is_empty()).collect();

    // Find common prefix length
    let common = from_parts
        .iter()
        .zip(to_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let ups = from_parts.len() - common;
    let mut result = String::new();
    for _ in 0..ups {
        result.push_str("../");
    }
    let remaining: Vec<&str> = to_parts[common..].to_vec();
    result.push_str(&remaining.join("/"));
    if result.is_empty() {
        ".".to_string()
    } else {
        result
    }
}

/// Save image bytes to the configurable attachments folder.
///
/// Storage layout (default `attachments_folder = "attachments"`):
///   workspace/attachments/a3f2c8d1e9b04f72.png
///
/// Returns a **path relative to the document** for use in Markdown,
/// e.g. `../attachments/a3f2c8d1e9b04f72.png` (compatible with other editors).
#[tauri::command]
pub(crate) async fn save_image_asset(
    doc_rel_path: String,
    image_data: Vec<u8>,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<String, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let doc_rel_path = doc_rel_path.trim().to_string();

    tauri::async_runtime::spawn_blocking(move || {
        if image_data.is_empty() {
            return Err("empty image data".to_string());
        }
        let (_, ext) = detect_image_type(&image_data)
            .ok_or_else(|| "unsupported image format".to_string())?;

        // Read attachments folder from vault config
        let editor_cfg = vault_config::load_editor_config(&canonical_root).unwrap_or_default();
        let attachments_folder = editor_cfg.attachments_folder;

        // Compute content hash for deduplication and stable naming
        let hash = hex::encode(&Sha256::digest(&image_data)[..8]); // 16 hex chars
        let asset_file_name = format!("{}.{}", hash, ext);
        let asset_root_rel = format!("{}/{}", attachments_folder, asset_file_name);

        // Validate final path stays within workspace
        let attach_dir_abs = join_under_root(&canonical_root, &attachments_folder)?;
        let asset_abs = attach_dir_abs.join(&asset_file_name);
        if !asset_abs.starts_with(&canonical_root) {
            return Err("path escapes workspace root".to_string());
        }

        // Create attachments directory if needed
        fs::create_dir_all(&attach_dir_abs)
            .map_err(|e| format!("failed to create attachments directory: {e}"))?;

        // Write file (skip if identical content already exists)
        if !asset_abs.exists() {
            fs::write(&asset_abs, &image_data)
                .map_err(|e| format!("failed to write image asset: {e}"))?;
        }

        // Return path relative to the document (for Markdown portability)
        let doc_dir = Path::new(&doc_rel_path)
            .parent()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("");
        Ok(relative_path_between(doc_dir, &asset_root_rel))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Read an image asset from the workspace and return it as a `data:` URL.
///
/// `asset_path` is the path stored in Markdown (relative to the document).
/// `doc_rel_path` is the document's workspace-root-relative path, used to resolve the image.
#[tauri::command]
pub(crate) async fn read_image_asset(
    asset_path: String,
    doc_rel_path: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<String, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let asset_path = asset_path.trim().to_string();
    let doc_rel_path = doc_rel_path.trim().to_string();

    tauri::async_runtime::spawn_blocking(move || {
        // Resolve asset_path (relative to document) into workspace-root-relative
        let doc_dir = Path::new(&doc_rel_path)
            .parent()
            .unwrap_or(Path::new(""));
        let resolved = doc_dir.join(&asset_path);

        // Normalize the path (resolve ../), then validate it stays under root
        let mut parts: Vec<&str> = Vec::new();
        for component in resolved.components() {
            match component {
                std::path::Component::ParentDir => { parts.pop(); }
                std::path::Component::Normal(s) => {
                    if let Some(s) = s.to_str() {
                        parts.push(s);
                    }
                }
                _ => {}
            }
        }
        let normalized_rel = parts.join("/");
        if normalized_rel.is_empty() {
            return Err("invalid asset path".to_string());
        }

        let joined = join_under_root(&canonical_root, &normalized_rel)?;
        // Canonicalize to resolve symlinks, then check it's still under root
        let canonical_file =
            fs::canonicalize(&joined).map_err(|e| sanitize_io_error(e, "resolving asset path"))?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err("path escapes workspace root".to_string());
        }

        let data = fs::read(&canonical_file)
            .map_err(|e| sanitize_io_error(e, "reading image asset"))?;
        let (mime, _) = detect_image_type(&data)
            .unwrap_or(("application/octet-stream", "bin"));

        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
        Ok(format!("data:{};base64,{}", mime, b64))
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Folder operations
// ---------------------------------------------------------------------------

/// Create a single-level folder under `parent_rel`; empty `parent_rel` means workspace root.
#[tauri::command]
pub(crate) async fn create_workspace_folder(
    parent_rel: String,
    folder_name: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let parent_rel = parent_rel.trim();
    let folder_name = folder_name.trim();
    if folder_name.is_empty() {
        return Err("empty folder name".to_string());
    }
    if folder_name.contains('/') || folder_name.contains('\\') {
        return Err("invalid folder name".to_string());
    }
    if folder_name == "." || folder_name == ".." {
        return Err("invalid folder name".to_string());
    }
    let rel_path = if parent_rel.is_empty() {
        folder_name.to_string()
    } else {
        rel_path_components_ok(parent_rel)?;
        format!("{}/{}", parent_rel.trim_end_matches('/'), folder_name)
    };
    rel_path_components_ok(&rel_path)?;

    tauri::async_runtime::spawn_blocking(move || {
        let joined = join_under_root(&canonical_root, &rel_path)?;
        if joined.exists() {
            return Err("File already exists".to_string());
        }
        let parent = joined
            .parent()
            .ok_or_else(|| "invalid path".to_string())?;
        fs::create_dir_all(parent).map_err(|e| sanitize_io_error(e, "creating parent directories"))?;
        let canon_parent =
            fs::canonicalize(parent).map_err(|e| sanitize_io_error(e, "resolving parent directory path"))?;
        if !canon_parent.starts_with(&canonical_root) {
            return Err("path escapes root".to_string());
        }
        fs::create_dir(&joined).map_err(|e| sanitize_io_error(e, "creating folder"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Recursively check that a directory tree has no regular files; error if it does.
fn assert_dir_tree_has_no_files(dir: &Path) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| sanitize_io_error(e, "listing workspace directory"))?;
    for entry in entries {
        let entry = entry.map_err(|e| sanitize_io_error(e, "reading directory entry"))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
        if meta.file_type().is_symlink() {
            return Err("Folder contains a symlink; remove it before deleting".to_string());
        }
        if meta.is_file() {
            return Err("Folder contains files; delete or move them first".to_string());
        }
        if meta.is_dir() {
            assert_dir_tree_has_no_files(&path)?;
        }
    }
    Ok(())
}

/// Delete an empty directory tree (no regular files); `rel_path` is relative to workspace root.
fn delete_workspace_folder_sync(canonical_root: &Path, rel_path: &str) -> Result<(), String> {
    rel_path_components_ok(rel_path)?;
    let joined = join_under_root(canonical_root, rel_path)?;
    let meta = fs::symlink_metadata(&joined).map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
    if meta.file_type().is_symlink() {
        return Err("cannot delete symlink".to_string());
    }
    if !meta.is_dir() {
        return Err("not a directory".to_string());
    }
    let canon = fs::canonicalize(&joined).map_err(|e| sanitize_io_error(e, "resolving folder path"))?;
    if !canon.starts_with(canonical_root) {
        return Err("path escapes root".to_string());
    }
    assert_dir_tree_has_no_files(&canon)?;
    fs::remove_dir_all(&canon).map_err(|e| sanitize_io_error(e, "deleting folder"))
}

/// Delete an empty folder (sub-directories may be empty directory trees).
#[tauri::command]
pub(crate) async fn delete_workspace_folder(rel_path: String, state: tauri::State<'_, WorkspaceState>) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = rel_path.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || delete_workspace_folder_sync(&canonical_root, &rel_path))
        .await
        .map_err(|e| e.to_string())?
}

/// Move/rename a Markdown file within the workspace (creates parent dirs for `to_rel` if needed).
fn move_workspace_path_sync(
    canonical_root: &Path,
    from_rel: &str,
    to_rel: &str,
) -> Result<(), String> {
    rel_path_components_ok(from_rel)?;
    rel_path_components_ok(to_rel)?;
    if from_rel == to_rel {
        return Ok(());
    }

    let from_joined = join_under_root(canonical_root, from_rel)?;
    let to_joined = join_under_root(canonical_root, to_rel)?;

    let from_meta = fs::symlink_metadata(&from_joined).map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
    if from_meta.file_type().is_symlink() {
        return Err("cannot move symlink".to_string());
    }
    if !from_meta.is_file() {
        return Err("not a file".to_string());
    }
    if !is_markdown_path(&from_joined) || !is_markdown_path(&to_joined) {
        return Err("not a markdown file".to_string());
    }
    if to_joined.exists() {
        return Err("File already exists".to_string());
    }

    let from_canon =
        fs::canonicalize(&from_joined).map_err(|e| sanitize_io_error(e, "resolving source file path"))?;
    if !from_canon.starts_with(canonical_root) {
        return Err("path escapes root".to_string());
    }

    if let Some(parent) = to_joined.parent() {
        fs::create_dir_all(parent).map_err(|e| sanitize_io_error(e, "creating parent directories"))?;
        let canon_parent =
            fs::canonicalize(parent).map_err(|e| sanitize_io_error(e, "resolving parent directory path"))?;
        if !canon_parent.starts_with(canonical_root) {
            return Err("path escapes root".to_string());
        }
    }

    fs::rename(&from_joined, &to_joined).map_err(|e| sanitize_io_error(e, "moving file"))?;
    let _ = thought_reconcile::refresh_note_rel_path_after_file_move(canonical_root, to_rel);
    Ok(())
}

/// Rename a directory (non-symlink) within the workspace.
fn rename_workspace_folder_sync(canonical_root: &Path, from_rel: &str, to_rel: &str) -> Result<(), String> {
    rel_path_components_ok(from_rel)?;
    rel_path_components_ok(to_rel)?;
    if from_rel == to_rel {
        return Ok(());
    }

    let from_joined = join_under_root(canonical_root, from_rel)?;
    let to_joined = join_under_root(canonical_root, to_rel)?;

    let from_meta = fs::symlink_metadata(&from_joined).map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
    if from_meta.file_type().is_symlink() {
        return Err("cannot rename symlink".to_string());
    }
    if !from_meta.is_dir() {
        return Err("not a directory".to_string());
    }
    if to_joined.exists() {
        return Err("File already exists".to_string());
    }

    let from_canon =
        fs::canonicalize(&from_joined).map_err(|e| sanitize_io_error(e, "resolving source folder path"))?;
    if !from_canon.starts_with(canonical_root) {
        return Err("path escapes root".to_string());
    }

    if let Some(parent) = to_joined.parent() {
        fs::create_dir_all(parent).map_err(|e| sanitize_io_error(e, "creating parent directories"))?;
        let canon_parent =
            fs::canonicalize(parent).map_err(|e| sanitize_io_error(e, "resolving parent directory path"))?;
        if !canon_parent.starts_with(canonical_root) {
            return Err("path escapes root".to_string());
        }
    }

    fs::rename(&from_joined, &to_joined).map_err(|e| sanitize_io_error(e, "renaming folder"))
}

#[tauri::command]
pub(crate) async fn rename_workspace_folder(
    from_rel: String,
    to_rel: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let from_rel = from_rel.trim().to_string();
    let to_rel = to_rel.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || rename_workspace_folder_sync(&canonical_root, &from_rel, &to_rel))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn move_workspace_entry(
    from_rel: String,
    to_rel: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let from_rel = from_rel.trim().to_string();
    let to_rel = to_rel.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || {
        move_workspace_path_sync(&canonical_root, &from_rel, &to_rel)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod relative_path_tests {
    use super::relative_path_between;

    #[test]
    fn doc_at_root() {
        // doc: "my-doc.md" → dir: ""
        // target: "attachments/img.png"
        assert_eq!(
            relative_path_between("", "attachments/img.png"),
            "attachments/img.png"
        );
    }

    #[test]
    fn doc_one_level_deep() {
        // doc: "notes/my-doc.md" → dir: "notes"
        // target: "attachments/img.png"
        assert_eq!(
            relative_path_between("notes", "attachments/img.png"),
            "../attachments/img.png"
        );
    }

    #[test]
    fn doc_two_levels_deep() {
        // doc: "notes/sub/my-doc.md" → dir: "notes/sub"
        // target: "attachments/img.png"
        assert_eq!(
            relative_path_between("notes/sub", "attachments/img.png"),
            "../../attachments/img.png"
        );
    }

    #[test]
    fn doc_and_target_share_prefix() {
        // doc: "notes/my-doc.md" → dir: "notes"
        // target: "notes/attachments/img.png"
        assert_eq!(
            relative_path_between("notes", "notes/attachments/img.png"),
            "attachments/img.png"
        );
    }

    #[test]
    fn doc_at_root_target_at_root() {
        assert_eq!(
            relative_path_between("", "img.png"),
            "img.png"
        );
    }
}
