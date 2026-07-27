use notify_debouncer_mini::{
    new_debouncer,
    notify::RecursiveMode,
    DebounceEventResult,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    is_markdown_path, lock_workspace_root, sanitize_io_error, TreeNode, WorkspaceState,
};
use crate::{
    cognitive_push, latent_paragraphs, note_privacy, semantic_index, skills, thought_reconcile,
    tools, vault_config,
};

/// Files visible in the workspace file tree: markdown, images, PDFs, and other common document types.
fn is_tree_visible_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let e = e.to_ascii_lowercase();
            matches!(
                e.as_str(),
                // Markdown
                "md" | "markdown"
                // Images
                | "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "bmp" | "ico" | "tiff" | "tif"
                // PDF
                | "pdf"
                // Other documents
                | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "csv" | "txt" | "rtf"
                // Audio / Video
                | "mp3" | "mp4" | "wav" | "ogg" | "webm" | "mov"
            )
        })
        .unwrap_or(false)
}

/// Recursively build the workspace Markdown tree: Markdown files are leaves;
/// directories always appear (including empty ones) so newly-created folders are visible immediately.
fn build_md_tree(canonical_root: &Path, dir: &Path) -> Result<Vec<TreeNode>, String> {
    let mut nodes = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| sanitize_io_error(e, "listing workspace directory"))?;

    for entry in entries {
        let entry = entry.map_err(|e| sanitize_io_error(e, "reading directory entry"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
        // Skip symlinks to avoid escaping workspace boundary or infinite loops
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(canonical_root)
            .map_err(|_| "entry not under root".to_string())?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        if meta.is_dir() {
            let children = build_md_tree(canonical_root, &path)?;
            nodes.push(TreeNode {
                name,
                rel_path: rel_str,
                children: Some(children),
                kf_private: None,
            });
        } else if meta.is_file() && is_tree_visible_file(&path) {
            let kf_private = if is_markdown_path(&path) {
                Some(note_privacy::peek_kf_private_from_md_file(&path))
            } else {
                None
            };
            nodes.push(TreeNode {
                name,
                rel_path: rel_str,
                children: None,
                kf_private,
            });
        }
    }

    nodes.sort_by(|a, b| {
        let a_dir = a.children.is_some();
        let b_dir = b.children.is_some();
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    Ok(nodes)
}

async fn cleanup_expired_tool_results(workspace_root: &Path) {
    let results_dir = workspace_root.join(".knowforge").join("tool-results");
    let mut entries = match tokio::fs::read_dir(&results_dir).await {
        Ok(e) => e,
        Err(_) => return,
    };

    let cutoff = std::time::SystemTime::now() - Duration::from_secs(7 * 24 * 3600);
    let mut removed = 0u32;

    while let Ok(Some(entry)) = entries.next_entry().await {
        let meta = match entry.metadata().await {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.is_dir() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if modified < cutoff {
            if let Err(e) = tokio::fs::remove_dir_all(entry.path()).await {
                eprintln!(
                    "[cleanup] failed to remove expired tool-results dir {}: {}",
                    entry.path().display(),
                    e
                );
            } else {
                removed += 1;
            }
        }
    }

    if removed > 0 {
        eprintln!(
            "[cleanup] removed {} expired tool-results session dir(s) from {}",
            removed,
            results_dir.display()
        );
    }
}

/// Check and send cognitive review push notifications.
async fn check_and_send_cognitive_push(root: &Path, app_handle: &tauri::AppHandle) {
    let config = match vault_config::load_cognitive_merged(root) {
        Ok(c) => c,
        Err(_) => return,
    };
    let notifications = cognitive_push::check_and_build_notifications(root, &config);

    if notifications.is_empty() {
        return;
    }

    use tauri_plugin_notification::NotificationExt;
    for n in &notifications {
        let _ = app_handle
            .notification()
            .builder()
            .title(&n.title)
            .body(&n.body)
            .show();
    }

    // Update last_sent timestamp
    let now_str = chrono::Local::now().to_rfc3339();
    let patch = vault_config::VaultConfigPatch {
        cognitive: Some(vault_config::CognitiveConfigPatch {
            cognitive_push_last_sent: Some(Some(now_str)),
            ..Default::default()
        }),
        ..Default::default()
    };
    if let Err(e) = vault_config::save_patch(root, patch) {
        eprintln!("[cognitive_push] failed to update last_sent: {e}");
    }
}

#[tauri::command]
pub(crate) async fn open_workspace(
    root: String,
    state: tauri::State<'_, WorkspaceState>,
    skill_registry: tauri::State<'_, Arc<skills::SkillRegistry>>,
    tool_registry: tauri::State<'_, Arc<tools::ToolRegistry>>,
    semaphore: tauri::State<'_, Arc<tokio::sync::Semaphore>>,
    app_handle: AppHandle,
) -> Result<Vec<TreeNode>, String> {
    {
        {
            let mut w = match state.markdown_watchers.lock() {
                Ok(g) => g,
                Err(poisoned) => {
                    eprintln!("[workspace] markdown_watchers mutex was poisoned, recovering");
                    poisoned.into_inner()
                }
            };
            w.clear();
        }
        {
            let mut dw = match state.directory_watcher.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *dw = None; // drop previous directory watcher
        }
        let mut guard = match state.root.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                eprintln!("[workspace] mutex was poisoned, recovering inner data");
                poisoned.into_inner()
            }
        };
        *guard = None;
    }

    let root = root.trim().to_string();
    let (canonical_root, nodes) = tauri::async_runtime::spawn_blocking(move || {
        let root_path = PathBuf::from(root);
        let canonical_root =
            fs::canonicalize(&root_path).map_err(|e| sanitize_io_error(e, "resolving workspace path"))?;
        let meta = fs::metadata(&canonical_root).map_err(|e| sanitize_io_error(e, "reading workspace folder"))?;
        if !meta.is_dir() {
            return Err("root is not a directory".to_string());
        }
        let nodes = build_md_tree(&canonical_root, &canonical_root)?;
        Ok::<(PathBuf, Vec<TreeNode>), String>((canonical_root, nodes))
    })
    .await
    .map_err(|e| e.to_string())??;

    let mut guard = match state.root.lock() {
        Ok(g) => g,
        Err(poisoned) => {
            eprintln!("[workspace] mutex was poisoned, recovering inner data");
            poisoned.into_inner()
        }
    };
    *guard = Some(canonical_root.clone());
    drop(guard);

    // Allow the asset protocol to serve files from the workspace directory
    if let Err(e) = app_handle.asset_protocol_scope().allow_directory(&canonical_root, true) {
        eprintln!("[workspace] failed to add asset protocol scope: {e}");
    }

    // Load custom Skills from workspace (setup phase has no workspace root yet, must be here)
    {
        let skills_dir = canonical_root.join(".knowforge").join("skills");
        if skills_dir.is_dir() {
            // Switching workspace: clear previously registered custom skills
            let current = skill_registry.list();
            for skill in &current {
                if !skill_registry.is_builtin(&skill.id) {
                    let _ = crate::skills::skill_tool::unregister_skill_tool(
                        &skill.id,
                        &tool_registry,
                    );
                    let _ = skill_registry.unregister(&skill.id);
                }
            }

            // Load custom Skills from new workspace
            let results =
                crate::skills::load_custom_skills(&skills_dir, &skill_registry, &tool_registry);
            for r in &results {
                match r {
                    crate::skills::SkillLoadResult::Loaded(id) => {
                        if let Some(manifest) = skill_registry.get(id) {
                            let _ = crate::skills::skill_tool::register_single_skill_tool(
                                &app_handle,
                                &manifest,
                                &tool_registry,
                                Arc::clone(&semaphore),
                            );
                        }
                    }
                    crate::skills::SkillLoadResult::Failed { file, error } => {
                        eprintln!("[skills] failed to load '{}': {}", file, error);
                    }
                }
            }
        }
    }

    let reconcile_root = canonical_root.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(e) = thought_reconcile::reconcile_thought_rel_paths_blocking(&reconcile_root) {
            eprintln!("[thought_reconcile] skipped: {e}");
        }
    });

    let cleanup_root = canonical_root.clone();
    tokio::spawn(async move {
        cleanup_expired_tool_results(&cleanup_root).await;
    });

    // Latent paragraph scan: run when embedding index exists but candidates
    // are empty or were generated by an outdated filter version.
    {
        let scan_root = canonical_root.clone();
        let scan_app = app_handle.clone();
        std::thread::spawn(move || {
            let conn = match semantic_index::open_embedding_db(&scan_root) {
                Ok(c) => c,
                Err(_) => return, // no embedding DB yet, skip
            };
            let has_chunks: bool = conn
                .query_row("SELECT count(*) FROM doc_chunks", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                > 0;
            if !has_chunks {
                return;
            }
            // Check filter version — clears outdated candidates if needed
            let version_changed = latent_paragraphs::invalidate_if_filter_changed(&conn).unwrap_or(false);
            let has_candidates: bool = conn
                .query_row(
                    "SELECT count(*) FROM thought_candidates WHERE dismissed_at IS NULL AND promoted_thought_id IS NULL",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                > 0;
            if !has_candidates {
                use tauri::Manager;
                eprintln!(
                    "[open_workspace] triggering latent scan (version_changed={version_changed}, no active candidates)"
                );
                if let Some(ec) = scan_app.try_state::<std::sync::Arc<semantic_index::EmbeddingCache>>() {
                    if let Err(e) = latent_paragraphs::scan_vault(&conn, &ec, &scan_root) {
                        eprintln!("[open_workspace] latent scan error: {e}");
                    }
                }
            }
        });
    }

    // Cognitive review push: check once at startup, then every 30 minutes
    {
        let push_root = canonical_root.clone();
        let push_app = app_handle.clone();
        tokio::spawn(async move {
            check_and_send_cognitive_push(&push_root, &push_app).await;
            let mut interval =
                tokio::time::interval(tokio::time::Duration::from_secs(30 * 60));
            loop {
                interval.tick().await;
                check_and_send_cognitive_push(&push_root, &push_app).await;
            }
        });
    }

    // Recursive directory watcher: detect external file creation/deletion/rename
    // so the sidebar tree updates automatically (like Obsidian).
    {
        let watch_root = canonical_root.clone();
        let app_for_watcher = app_handle.clone();
        match new_debouncer(Duration::from_millis(500), move |res: DebounceEventResult| {
            let Ok(events) = res else { return; };
            let knowforge_dir = watch_root.join(".knowforge");
            let git_dir = watch_root.join(".git");
            let has_relevant = events.iter().any(|e| {
                let p = &e.path;
                !p.starts_with(&knowforge_dir)
                    && !p.starts_with(&git_dir)
                    && !p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with('.'))
                        .unwrap_or(false)
            });
            if has_relevant {
                let _ = app_for_watcher.emit("workspace-tree-changed", ());
            }
        }) {
            Ok(mut debouncer) => {
                if let Err(e) = debouncer.watcher().watch(&canonical_root, RecursiveMode::Recursive) {
                    eprintln!("[workspace] failed to start directory watcher: {e}");
                } else {
                    let mut dw = match state.directory_watcher.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    *dw = Some(debouncer);
                }
            }
            Err(e) => {
                eprintln!("[workspace] failed to create directory watcher: {e}");
            }
        }
    }

    Ok(nodes)
}

/// Re-scan the disk to build the Markdown tree without changing the open workspace or file watchers.
#[tauri::command]
pub(crate) async fn refresh_md_tree(state: tauri::State<'_, WorkspaceState>) -> Result<Vec<TreeNode>, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || build_md_tree(&canonical_root, &canonical_root))
        .await
        .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tree_node_tests {
    use crate::TreeNode;
    use serde_json::json;

    #[test]
    fn tree_node_serializes_kf_private_camel() {
        let n = TreeNode {
            name: "x.md".into(),
            rel_path: "d/x.md".into(),
            children: None,
            kf_private: Some(true),
        };
        let v = serde_json::to_value(&n).unwrap();
        assert_eq!(v.get("kfPrivate"), Some(&json!(true)));
    }
}
