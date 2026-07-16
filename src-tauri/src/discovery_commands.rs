use std::sync::Arc;

use crate::{lock_workspace_root, WorkspaceState};
use crate::{
    cognitive_push, discovery_confirm, latent_paragraphs, link_recommendation,
    rebuild_progress, semantic_index, topic_network, vault_config, vault_thoughts_db,
};

// ---------------------------------------------------------------------------
// Embeddings & semantic search
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn rebuild_embeddings(
    resume: Option<bool>,
    app: tauri::AppHandle,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<semantic_index::IndexBuildResult, String> {
    let root = lock_workspace_root(&state)?;
    let resume = resume.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || semantic_index::rebuild_index(&root, &app, resume))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn get_embedding_rebuild_progress(
    state: tauri::State<'_, WorkspaceState>,
) -> Result<Option<rebuild_progress::RebuildProgress>, String> {
    let root = lock_workspace_root(&state)?;
    Ok(semantic_index::read_embedding_rebuild_progress(&root))
}

#[tauri::command]
pub(crate) async fn get_embedding_status(
    app: tauri::AppHandle,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<semantic_index::IndexStatus, String> {
    let root = lock_workspace_root(&state)?;
    let cache = semantic_index::default_model_cache_dir();
    let bundle = semantic_index::resolve_bundle_model_dir(&app);
    tauri::async_runtime::spawn_blocking(move || semantic_index::get_index_status(&root, &cache, &bundle))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn semantic_search(
    args: semantic_index::SemanticSearchArgs,
    app: tauri::AppHandle,
    state: tauri::State<'_, WorkspaceState>,
    embed_cache: tauri::State<'_, Arc<semantic_index::EmbeddingCache>>,
) -> Result<Vec<semantic_index::SemanticSearchHit>, String> {
    let root = lock_workspace_root(&state)?;
    let cache = semantic_index::default_model_cache_dir();
    let bundle = semantic_index::resolve_bundle_model_dir(&app);
    let embed_cache_arc = Arc::clone(embed_cache.inner());
    tauri::async_runtime::spawn_blocking(move || semantic_index::run_semantic_search(&root, &cache, &bundle, args, &embed_cache_arc))
        .await
        .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Link recommendation
// ---------------------------------------------------------------------------

/// Semantic link recommendation; returns explicit error when no valid doc-vector index exists.
#[tauri::command]
pub(crate) async fn suggest_related_notes(
    rel_path: String,
    max_results: Option<usize>,
    include_reasons: Option<bool>,
    editor_markdown_override: Option<String>,
    state: tauri::State<'_, WorkspaceState>,
    http_client: tauri::State<'_, Arc<reqwest::Client>>,
    embed_cache: tauri::State<'_, Arc<semantic_index::EmbeddingCache>>,
) -> Result<Vec<link_recommendation::LinkRecommendation>, String> {
    let canonical_root = lock_workspace_root(&state)?;
    let rel_path = rel_path.trim().to_string();
    if rel_path.is_empty() {
        return Err("rel_path is empty".to_string());
    }
    let max_results = max_results.unwrap_or(5).min(50).max(1);
    let include_reasons = include_reasons.unwrap_or(false);

    let root = canonical_root.clone();
    let rel = rel_path.clone();
    let md_override = editor_markdown_override.clone();
    let embed_cache_arc = Arc::clone(embed_cache.inner());
    let mut out = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<link_recommendation::LinkRecommendation>, String> {
        let emb = semantic_index::open_embedding_db(&root)?;
        let thoughts = vault_thoughts_db::open_thoughts_db(&root)?;
        link_recommendation::suggest_related_notes(
            &root,
            &rel,
            &emb,
            &thoughts,
            max_results,
            md_override.as_deref(),
            &embed_cache_arc,
        )
    })
    .await
    .map_err(|e| e.to_string())??;

    if include_reasons && !out.is_empty() {
        let ai = vault_config::load_ai_config_internal(&canonical_root)?;
        let root2 = canonical_root.clone();
        let rel2 = rel_path.clone();
        let excerpt = tauri::async_runtime::spawn_blocking(move || {
            link_recommendation::load_note_excerpt_for_reasons(&root2, &rel2)
        })
        .await
        .map_err(|e| e.to_string())??;
        link_recommendation::enrich_recommendations_with_reasons(&mut out, &excerpt, &ai, http_client.inner()).await?;
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Topic network
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn build_topic_network(
    app: tauri::AppHandle,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<topic_network::TopicNetworkForUi, String> {
    let root = lock_workspace_root(&state)?;
    topic_network::build_topic_network(&root, &app).await
}

#[tauri::command]
pub(crate) async fn get_topic_cache_status(
    state: tauri::State<'_, WorkspaceState>,
) -> Result<topic_network::TopicCacheStatus, String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = topic_network::open_topic_db(&root)?;
        topic_network::get_topic_cache_status(&conn)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn export_topic_index_markdown(
    state: tauri::State<'_, WorkspaceState>,
) -> Result<topic_network::TopicMarkdownExportSummary, String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = topic_network::open_topic_db(&root)?;
        topic_network::export_topic_index_markdown(&root, &conn)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn add_manual_topic_semantic(
    display_name: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<topic_network::AddManualTopicResult, String> {
    let root = lock_workspace_root(&state)?;
    let name = display_name.trim().to_string();
    if name.is_empty() {
        return Err("display_name is empty".to_string());
    }
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || topic_network::add_manual_topic_semantic_blocking(&root, &app2, &name))
        .await
        .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Latent paragraphs / Discovery
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn list_latent_candidates(
    state: tauri::State<'_, WorkspaceState>,
    limit: Option<usize>,
) -> Result<Vec<latent_paragraphs::CandidateForUi>, String> {
    let root = lock_workspace_root(&state)?;
    let limit = limit.unwrap_or(100).min(500);
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::list_candidates(&conn, limit)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn trigger_latent_scan(
    state: tauri::State<'_, WorkspaceState>,
    embed_cache: tauri::State<'_, std::sync::Arc<semantic_index::EmbeddingCache>>,
) -> Result<Vec<latent_paragraphs::CandidateForUi>, String> {
    let root = lock_workspace_root(&state)?;
    let ec = embed_cache.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::scan_vault(&conn, &ec, &root)?;
        latent_paragraphs::list_candidates(&conn, 100)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn promote_candidate_to_thought(
    candidate_id: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<String, String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let embed_conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::promote_candidate(&embed_conn, &root, &candidate_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn dismiss_latent_candidate(
    candidate_id: String,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::dismiss_candidate(&conn, &candidate_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn list_discovery_candidates(
    state: tauri::State<'_, WorkspaceState>,
    filter: latent_paragraphs::DiscoveryFilter,
) -> Result<latent_paragraphs::DiscoveryListResponse, String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::list_candidates_filtered(&conn, &filter, &root)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn confirm_discovery_batch(
    state: tauri::State<'_, WorkspaceState>,
    http_client: tauri::State<'_, Arc<reqwest::Client>>,
    candidate_ids: Vec<String>,
) -> Result<Vec<discovery_confirm::ConfirmResult>, String> {
    let root = lock_workspace_root(&state)?;
    let root2 = root.clone();
    let client = Arc::clone(http_client.inner());

    // Load candidates and check caps in blocking context
    let candidates = tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root2)?;
        let today_count = discovery_confirm::today_confirm_count(&conn)?;
        if today_count >= 30 {
            return Ok(Vec::new());
        }
        let needs = discovery_confirm::filter_needing_confirmation(&conn, &candidate_ids)?;
        let batch: Vec<String> = needs.into_iter().take(5).collect();
        discovery_confirm::load_candidates_for_confirm(&conn, &batch)
    })
    .await
    .map_err(|e| e.to_string())??;

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // Call LLM (async)
    let results = discovery_confirm::confirm_batch_with_llm(&candidates, &root, &client).await?;

    // Persist results
    let results_for_persist = results.clone();
    let root3 = root.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root3)?;
        discovery_confirm::persist_confirm_results(&conn, &results_for_persist)
    })
    .await
    .map_err(|e| e.to_string())??;

    Ok(results)
}

#[tauri::command]
pub(crate) async fn batch_dismiss_candidates(
    state: tauri::State<'_, WorkspaceState>,
    candidate_ids: Vec<String>,
) -> Result<usize, String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::batch_dismiss(&conn, &candidate_ids)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn batch_promote_candidates(
    state: tauri::State<'_, WorkspaceState>,
    candidate_ids: Vec<String>,
) -> Result<Vec<String>, String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::batch_promote(&conn, &root, &candidate_ids)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn list_discovery_daily_picks(
    state: tauri::State<'_, WorkspaceState>,
) -> Result<Vec<latent_paragraphs::CandidateForUi>, String> {
    let root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let conn = semantic_index::open_embedding_db(&root)?;
        latent_paragraphs::list_daily_picks(&conn, &root)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Cognitive push
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn check_cognitive_push_now(
    state: tauri::State<'_, WorkspaceState>,
    app_handle: tauri::AppHandle,
) -> Result<Vec<cognitive_push::PushSummary>, String> {
    let root = lock_workspace_root(&state)?;
    let config = vault_config::load_cognitive_merged(&root)
        .map_err(|e| format!("failed to load config: {e}"))?;
    let notifications = cognitive_push::check_and_build_notifications(&root, &config);

    use tauri_plugin_notification::NotificationExt;
    for n in &notifications {
        let _ = app_handle
            .notification()
            .builder()
            .title(&n.title)
            .body(&n.body)
            .show();
    }

    // Update last_sent
    if !notifications.is_empty() {
        let now_str = chrono::Local::now().to_rfc3339();
        let patch = vault_config::VaultConfigPatch {
            cognitive: Some(vault_config::CognitiveConfigPatch {
                cognitive_push_last_sent: Some(Some(now_str)),
                ..Default::default()
            }),
            ..Default::default()
        };
        if let Err(e) = vault_config::save_patch(&root, patch) {
            eprintln!("[cognitive_push] failed to update last_sent: {e}");
        }
    }

    Ok(notifications)
}
