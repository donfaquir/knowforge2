use notify_debouncer_mini::{
    new_debouncer,
    notify::{RecursiveMode, RecommendedWatcher},
    DebounceEventResult, Debouncer,
};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

use crate::{
    is_markdown_path, join_under_root, lock_workspace_root, sanitize_io_error,
    MarkdownDiskChangedPayload, WorkspaceState,
};

/// Create a debounced watcher for a single relative path; returns Err on failure (caller may skip).
fn spawn_markdown_file_watcher(
    rel_emit: String,
    canonical_root: &Path,
    app: AppHandle,
    last_arc: Arc<Mutex<Option<(String, Instant)>>>,
) -> Result<Debouncer<RecommendedWatcher>, String> {
    let joined = join_under_root(canonical_root, &rel_emit)?;
    let meta = fs::symlink_metadata(&joined).map_err(|e| sanitize_io_error(e, "reading file metadata"))?;
    if meta.file_type().is_symlink() {
        return Err("cannot watch symlink target".to_string());
    }
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    if !is_markdown_path(&joined) {
        return Err("not a markdown file".to_string());
    }
    let canonical_file =
        fs::canonicalize(&joined).map_err(|e| sanitize_io_error(e, "resolving file path"))?;
    if !canonical_file.starts_with(canonical_root) {
        return Err("path escapes root".to_string());
    }

    let watch_target = canonical_file.clone();
    let rel_for_cb = rel_emit.clone();
    let app_h = app.clone();

    let mut debouncer = new_debouncer(Duration::from_millis(220), move |res: DebounceEventResult| {
        let Ok(events) = res else {
            return;
        };
        for e in events {
            if e.path != watch_target {
                continue;
            }
            let ignore = {
                let guard = match last_arc.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if let Some((ref p, t)) = *guard {
                    p == &rel_for_cb && t.elapsed() < Duration::from_millis(1600)
                } else {
                    false
                }
            };
            if ignore {
                continue;
            }
            let payload = MarkdownDiskChangedPayload {
                rel_path: rel_for_cb.clone(),
            };
            let _ = app_h.emit("markdown-disk-changed", payload);
        }
    })
    .map_err(|e| e.to_string())?;

    debouncer
        .watcher()
        .watch(&canonical_file, RecursiveMode::NonRecursive)
        .map_err(|e| e.to_string())?;

    Ok(debouncer)
}

/// Sync file watchers with the currently open tab list; empty `rel_paths` stops all.
#[tauri::command]
pub(crate) fn sync_open_markdown_watchers(
    rel_paths: Vec<String>,
    app: AppHandle,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let wanted: HashSet<String> = rel_paths
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if wanted.is_empty() {
        let mut guard = match state.markdown_watchers.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                eprintln!("[workspace] markdown_watchers mutex was poisoned, recovering");
                poisoned.into_inner()
            }
        };
        guard.clear();
        return Ok(());
    }

    let canonical_root = lock_workspace_root(&state)?;
    let last_arc = Arc::clone(&state.last_self_write);

    let mut guard = match state.markdown_watchers.lock() {
        Ok(g) => g,
        Err(poisoned) => {
            eprintln!("[workspace] markdown_watchers mutex was poisoned, recovering");
            poisoned.into_inner()
        }
    };

    let stale_keys: Vec<String> = guard
        .keys()
        .filter(|k| !wanted.contains(*k))
        .cloned()
        .collect();
    for k in stale_keys {
        guard.remove(&k);
    }

    for rel in wanted {
        if guard.contains_key(&rel) {
            continue;
        }
        match spawn_markdown_file_watcher(rel.clone(), &canonical_root, app.clone(), Arc::clone(&last_arc)) {
            Ok(d) => {
                guard.insert(rel, d);
            }
            Err(e) => {
                eprintln!("[workspace] skip watcher for {rel}: {e}");
            }
        }
    }

    Ok(())
}
