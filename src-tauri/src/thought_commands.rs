use serde::{Deserialize, Serialize};
use std::fs;
use tauri::Emitter;

use crate::{
    is_markdown_path, join_under_root, lock_workspace_root, sanitize_io_error,
    MarkdownDiskChangedPayload, WorkspaceState,
};
use crate::{
    challenge_review, growth_story, thought_parser, thought_retrieval, vault_thoughts_db,
};

// ---------------------------------------------------------------------------
// parse / insert / append thoughts
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn parse_note_thoughts(
    rel_path: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<thought_parser::ParseNoteThoughtsResponse, String> {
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
        let content =
            fs::read_to_string(&canonical_file).map_err(|e| sanitize_io_error(e, "reading file"))?;
        Ok(thought_parser::parse_note_thoughts_for_workspace(
            &canonical_root,
            &rel_path,
            &content,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn insert_thought_to_note(
    args: thought_parser::InsertThoughtArgs,
    state: tauri::State<'_, WorkspaceState>,
    app_handle: tauri::AppHandle,
) -> Result<thought_parser::InsertThoughtResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = args.rel_path.trim().to_string();
    let content = args.content;
    let temporary = args.temporary;
    let after_line = args.after_line;

    let rel_for_emit = rel_path.clone();
    let resp = tauri::async_runtime::spawn_blocking(move || {
        let joined = join_under_root(&canonical_root, &rel_path)?;
        if !is_markdown_path(&joined) {
            return Err("not a markdown file".to_string());
        }
        let existing = if joined.exists() {
            let canonical_file = fs::canonicalize(&joined)
                .map_err(|e| sanitize_io_error(e, "resolving file path"))?;
            if !canonical_file.starts_with(&canonical_root) {
                return Err("path escapes root".to_string());
            }
            fs::read_to_string(&canonical_file)
                .map_err(|e| sanitize_io_error(e, "reading file"))?
        } else {
            String::new()
        };
        let existing_resp = thought_parser::parse_note_thoughts_for_workspace(
            &canonical_root,
            &rel_path,
            &existing,
        );
        let count = existing_resp.meta.len().max(existing_resp.blocks.len());
        let (new_markdown, resp) = thought_parser::insert_thought_into_markdown(
            &canonical_root,
            &rel_path,
            &existing,
            &content,
            temporary,
            after_line,
            count,
        )?;
        if joined.exists() {
            let canonical_file = fs::canonicalize(&joined)
                .map_err(|e| sanitize_io_error(e, "resolving file path"))?;
            fs::write(&canonical_file, &new_markdown)
                .map_err(|e| sanitize_io_error(e, "writing file"))?;
        } else if let Some(parent) = joined.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| sanitize_io_error(e, "creating parent directories"))?;
            let canonical_parent = fs::canonicalize(parent)
                .map_err(|e| sanitize_io_error(e, "resolving parent directory path"))?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err("path escapes root".to_string());
            }
            let file_name = joined.file_name().ok_or_else(|| "invalid file name".to_string())?;
            let canonical_file = canonical_parent.join(file_name);
            fs::write(&canonical_file, &new_markdown)
                .map_err(|e| sanitize_io_error(e, "writing file"))?;
        } else {
            return Err("invalid path".to_string());
        }
        Ok(resp)
    })
    .await
    .map_err(|e| e.to_string())??;

    let _ = app_handle.emit(
        "markdown-disk-changed",
        MarkdownDiskChangedPayload { rel_path: rel_for_emit },
    );

    Ok(resp)
}

#[tauri::command]
pub(crate) async fn apply_challenge_pass_to_thought(
    args: challenge_review::ApplyChallengePassArgs,
    state: tauri::State<'_, WorkspaceState>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_for_emit = args.rel_path.trim().to_string();
    let maturity_change = tauri::async_runtime::spawn_blocking(move || {
        challenge_review::apply_challenge_pass_blocking(&canonical_root, args)
    })
    .await
    .map_err(|e| e.to_string())??;

    let _ = app_handle.emit(
        "markdown-disk-changed",
        MarkdownDiskChangedPayload {
            rel_path: rel_for_emit.clone(),
        },
    );

    if let Some(core) = maturity_change {
        let payload = thought_parser::ThoughtMaturityChangedPayload {
            rel_path: rel_for_emit.clone(),
            thought_id: core.thought_id,
            from_maturity: core.from_maturity,
            to_maturity: core.to_maturity,
            start_line: core.start_line,
        };
        let _ = app_handle.emit("thought-maturity-changed", payload);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn append_ai_thought_reference(
    args: thought_parser::AppendAiThoughtReferenceArgs,
    state: tauri::State<'_, WorkspaceState>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = args.rel_path.trim().to_string();
    let thought_id = args.thought_id.trim().to_string();
    let context = args.context;
    let relevance = args.relevance;
    let rel_for_emit = rel_path.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let joined = join_under_root(&canonical_root, &rel_path)?;
        if !is_markdown_path(&joined) {
            return Err("not a markdown file".to_string());
        }
        let canonical_file =
            fs::canonicalize(&joined).map_err(|e| sanitize_io_error(e, "resolving file path"))?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err("path escapes root".to_string());
        }
        let existing = fs::read_to_string(&canonical_file)
            .map_err(|e| sanitize_io_error(e, "reading file"))?;
        let new_md = thought_parser::append_ai_thought_reference_to_markdown(
            &existing,
            &thought_id,
            &context,
            &relevance,
        )?;
        if new_md != existing {
            fs::write(&canonical_file, new_md).map_err(|e| sanitize_io_error(e, "writing file"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;

    let _ = app_handle.emit(
        "markdown-disk-changed",
        MarkdownDiskChangedPayload {
            rel_path: rel_for_emit,
        },
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Vault thoughts CRUD
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListVaultThoughtsArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default = "default_vault_thought_list_limit")]
    limit: usize,
    #[serde(default)]
    offset: usize,
    /// `all` | `standalone` | `linked` | `temporary`
    #[serde(default)]
    filter: Option<String>,
}

fn default_vault_thought_list_limit() -> usize {
    400
}

#[tauri::command]
pub(crate) async fn list_vault_thoughts(
    args: ListVaultThoughtsArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<vault_thoughts_db::VaultThoughtListPage, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let q = args.query.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let limit = args.limit;
    let offset = args.offset;
    let filt = args
        .filter
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    tauri::async_runtime::spawn_blocking(move || {
        let conn = vault_thoughts_db::open_thoughts_db(&canonical_root)?;
        vault_thoughts_db::list_vault_thought_rows_paged(
            &conn,
            limit,
            offset,
            q.as_deref(),
            filt.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateStandaloneThoughtArgs {
    body: String,
    #[serde(default)]
    summary: Option<String>,
}

#[tauri::command]
pub(crate) async fn create_standalone_thought(
    args: CreateStandaloneThoughtArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<String, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = vault_thoughts_db::open_thoughts_db(&canonical_root)?;
        vault_thoughts_db::create_standalone_thought(&conn, args.body.trim(), args.summary.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateThoughtBodyArgs {
    thought_id: String,
    body: String,
    #[serde(default)]
    summary: Option<String>,
}

#[tauri::command]
pub(crate) async fn update_thought_body(
    args: UpdateThoughtBodyArgs,
    state: tauri::State<'_, WorkspaceState>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    let tid = args.thought_id.trim().to_string();
    if tid.is_empty() {
        return Err("thought_id is empty".to_string());
    }
    let body = args.body;
    let summary = args.summary;
    let rel_emit = tauri::async_runtime::spawn_blocking(move || {
        let conn = vault_thoughts_db::open_thoughts_db(&canonical_root)?;
        let detail = vault_thoughts_db::get_thought_detail(&conn, &tid)?
            .ok_or_else(|| "找不到该想法".to_string())?;
        vault_thoughts_db::update_thought_body_by_id(&conn, &tid, &body, summary.as_deref())?;
        if detail.standalone {
            return Ok::<Option<String>, String>(None);
        }
        let rel_path = detail.note_rel_path.clone();
        let joined = join_under_root(&canonical_root, &rel_path)?;
        if !is_markdown_path(&joined) {
            return Err("not a markdown file".to_string());
        }
        let canonical_file = fs::canonicalize(&joined)
            .map_err(|e| sanitize_io_error(e, "resolving file path"))?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err("path escapes root".to_string());
        }
        let existing = fs::read_to_string(&canonical_file)
            .map_err(|e| sanitize_io_error(e, "reading file"))?;
        let new_md = thought_parser::bump_kf_thought_updated_in_markdown(&existing, &tid)?;
        if new_md != existing {
            fs::write(&canonical_file, &new_md).map_err(|e| sanitize_io_error(e, "writing file"))?;
        }
        Ok(Some(rel_path))
    })
    .await
    .map_err(|e| e.to_string())??;

    if let Some(rel_path) = rel_emit {
        let _ = app_handle.emit(
            "markdown-disk-changed",
            MarkdownDiskChangedPayload { rel_path },
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeleteThoughtResponse {
    deleted: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    orphan_callout_may_remain: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeleteThoughtArgs {
    thought_id: String,
}

#[tauri::command]
pub(crate) async fn delete_thought(
    args: DeleteThoughtArgs,
    state: tauri::State<'_, WorkspaceState>,
    app_handle: tauri::AppHandle,
) -> Result<DeleteThoughtResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let tid = args.thought_id.trim().to_string();
    if tid.is_empty() {
        return Err("thought_id is empty".to_string());
    }
    let (rel_emit, row_deleted, orphan) = tauri::async_runtime::spawn_blocking(move || {
        let conn = vault_thoughts_db::open_thoughts_db(&canonical_root)?;
        let detail = match vault_thoughts_db::get_thought_detail(&conn, &tid)? {
            Some(d) => d,
            None => {
                return Ok::<(Option<String>, bool, bool), String>((None, false, false));
            }
        };
        if detail.standalone {
            let deleted = vault_thoughts_db::delete_thought_by_id(&conn, &tid)?;
            return Ok((None, deleted, false));
        }
        let rel_path = detail.note_rel_path.clone();
        let joined = join_under_root(&canonical_root, &rel_path)?;
        if !is_markdown_path(&joined) {
            return Err("not a markdown file".to_string());
        }
        let canonical_file = fs::canonicalize(&joined)
            .map_err(|e| sanitize_io_error(e, "resolving file path"))?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err("path escapes root".to_string());
        }
        let existing = fs::read_to_string(&canonical_file)
            .map_err(|e| sanitize_io_error(e, "reading file"))?;
        let outcome = thought_parser::remove_thought_from_markdown(&existing, &tid)?;
        fs::write(&canonical_file, &outcome.markdown)
            .map_err(|e| sanitize_io_error(e, "writing file"))?;
        let deleted = vault_thoughts_db::delete_thought_by_id(&conn, &tid)?;
        Ok((
            Some(rel_path),
            deleted,
            outcome.orphan_callout_may_remain,
        ))
    })
    .await
    .map_err(|e| e.to_string())??;

    if let Some(rel_path) = rel_emit {
        let _ = app_handle.emit(
            "markdown-disk-changed",
            MarkdownDiskChangedPayload { rel_path },
        );
    }
    Ok(DeleteThoughtResponse {
        deleted: row_deleted,
        orphan_callout_may_remain: orphan,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetThoughtDetailArgs {
    thought_id: String,
}

#[tauri::command]
pub(crate) async fn get_thought_detail(
    args: GetThoughtDetailArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<Option<vault_thoughts_db::ThoughtDetail>, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let tid = args.thought_id.trim().to_string();
    if tid.is_empty() {
        return Err("thought_id is empty".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let conn = vault_thoughts_db::open_thoughts_db(&canonical_root)?;
        vault_thoughts_db::get_thought_detail(&conn, &tid)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn search_thought_for_invite(
    args: thought_retrieval::SearchThoughtArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<thought_retrieval::SearchThoughtResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        thought_retrieval::search_thought_blocking(&canonical_root, args)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Growth story
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn get_thought_growth_story(
    thought_id: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<growth_story::GrowthStory, String> {
    let root = lock_workspace_root(&state)?;
    let tid = thought_id.trim().to_string();
    if tid.is_empty() {
        return Err("thought_id is empty".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || growth_story::build_growth_story(&root, &tid))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn export_growth_story_as_image(
    thought_id: String,
    _markdown: String,
    state: tauri::State<'_, WorkspaceState>,
    app: tauri::AppHandle,
) -> Result<String, String> {
    #[allow(unused_imports)]
    use tauri::Manager; // required for WebviewWindowBuilder::new(&app, ...)
    use tauri::Listener;

    let root = lock_workspace_root(&state)?;
    let tid = thought_id.trim().to_string();
    if tid.is_empty() {
        return Err("thought_id is empty".to_string());
    }

    let tid_clone = tid.clone();
    let story = tauri::async_runtime::spawn_blocking(move || growth_story::build_growth_story(&root, &tid_clone))
        .await
        .map_err(|e| e.to_string())??;

    let html = growth_story::to_html_card(&story);

    // Create a hidden webview to render the HTML
    let label = format!("kf-growth-story-{}", uuid::Uuid::new_v4());
    let event_name = format!("kf-growth-story-result-{}", label);

    let (tx, rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
    let tx = std::sync::Mutex::new(Some(tx));

    let listener_id = app.listen(&event_name, move |event: tauri::Event| {
        if let Some(tx) = tx.lock().unwrap().take() {
            if let Ok(data) = serde_json::from_str::<Vec<u8>>(event.payload()) {
                let _ = tx.send(data);
            }
        }
    });

    // Create a data URL from the HTML
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(html.as_bytes());
    let data_url = format!("data:text/html;base64,{}", encoded);

    let url: url::Url = data_url.parse().map_err(|e| format!("invalid data URL: {e}"))?;

    let extract_event_name = event_name.clone();
    let webview = tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::External(url))
        .visible(false)
        .focused(false)
        .inner_size(680.0, 800.0)
        .on_page_load(move |wv, payload| {
            if let tauri::webview::PageLoadEvent::Finished = payload.event() {
                let ev = extract_event_name.clone();
                let wv = wv.clone();
                tauri::async_runtime::spawn(async move {
                    // Wait for rendering
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    // Capture the page as PNG
                    let js = format!(
                        r#"(async function(){{
                            try {{
                                // Use canvas to capture
                                const canvas = await html2canvas(document.body, {{ scale: 2 }});
                                const dataUrl = canvas.toDataURL('image/png');
                                const base64 = dataUrl.split(',')[1];
                                window.__TAURI_INTERNALS__.invoke('plugin:event|emit', {{
                                    event: '{ev}',
                                    payload: JSON.stringify(Array.from(atob(base64), c => c.charCodeAt(0)))
                                }}).catch(function() {{}});
                            }} catch(e) {{
                                // Fallback: send empty array
                                window.__TAURI_INTERNALS__.invoke('plugin:event|emit', {{
                                    event: '{ev}',
                                    payload: JSON.stringify([])
                                }}).catch(function() {{}});
                            }}
                        }})()"#,
                        ev = ev
                    );
                    let _ = wv.eval(&js);
                });
            }
        })
        .build()
        .map_err(|e| format!("webview creation failed: {e}"))?;

    let result = tokio::time::timeout(std::time::Duration::from_secs(10), rx).await;

    app.unlisten(listener_id);
    let _ = webview.destroy();

    match result {
        Ok(Ok(data)) if !data.is_empty() => {
            // Show save dialog
            use tauri_plugin_dialog::DialogExt;
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.dialog()
                .file()
                .set_title("保存成长故事图片")
                .set_file_name(&format!("growth-story-{}.png", tid))
                .add_filter("PNG Image", &["png"])
                .save_file(move |file_path| {
                    let _ = tx.send(file_path);
                });

            let file_path = rx.await
                .map_err(|e| format!("dialog channel error: {e}"))?
                .ok_or("save dialog cancelled")?;

            let path = file_path.into_path()
                .map_err(|e| format!("convert file path failed: {e}"))?;
            std::fs::write(&path, &data).map_err(|e| format!("write file failed: {e}"))?;
            Ok(path.to_string_lossy().to_string())
        }
        _ => Err("capture failed or timed out".to_string()),
    }
}
