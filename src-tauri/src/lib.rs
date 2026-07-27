use notify_debouncer_mini::{
    notify::RecommendedWatcher,
    Debouncer,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::Manager;

mod ai_conversations;
mod challenge_feedback;
mod challenge_prompts;
mod challenge_review;
mod depth_decisions;
mod cognitive_report;
mod cognitive_push;
mod growth_story;
mod knowforge_analytics;
mod llm;
mod note_privacy;
mod passive_highlight;
mod writing_coach;
mod thought_parser;
mod thought_reconcile;
mod thought_retrieval;
mod vault_config;
mod vault_thoughts_db;
mod vault_context_search;
mod builtin_embed;
mod rebuild_progress;
mod semantic_index;
mod workspace_text_search;
mod understanding_graph;
mod latent_paragraphs;
mod discovery_confirm;
mod link_recommendation;
mod topic_network;
mod tools;
mod onboarding;
mod skills;
mod discovery_commands;
mod thought_commands;
mod workspace_files;
mod workspace_init;
mod workspace_watchers;

/// 供前端展示的文件树节点（目录带 children，Markdown 文件为叶子）
#[derive(Debug, Clone, Serialize)]
pub struct TreeNode {
    pub name: String,
    /// 相对根目录的路径，统一使用 `/` 分隔
    pub rel_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<TreeNode>>,
    /// 仅叶子：由文件头解析 `kf-private`；目录为 `None`。
    #[serde(rename = "kfPrivate", skip_serializing_if = "Option::is_none")]
    pub kf_private: Option<bool>,
}

/// 推送到前端的磁盘变更事件载荷（camelCase 与 TS 对齐）
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkdownDiskChangedPayload {
    rel_path: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkdownFileSignature {
    size_bytes: u64,
    modified_ns: String,
}

pub(crate) struct WorkspaceState {
    /// 当前已授权工作区根目录，仅允许命令访问这里
    root: Mutex<Option<PathBuf>>,
    /// 本应用已成功写入的路径与时间，用于忽略紧随其后的 notify
    last_self_write: Arc<Mutex<Option<(String, Instant)>>>,
    /// 每个已打开 Tab 对应一个 debounced 文件监听（非活动标签也能感知外部修改）
    markdown_watchers: Mutex<HashMap<String, Debouncer<RecommendedWatcher>>>,
    /// Recursive directory watcher on the workspace root for tree refresh on external changes
    directory_watcher: Mutex<Option<Debouncer<RecommendedWatcher>>>,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            root: Mutex::new(None),
            last_self_write: Arc::new(Mutex::new(None)),
            markdown_watchers: Mutex::new(HashMap::new()),
            directory_watcher: Mutex::new(None),
        }
    }
}

pub(crate) fn is_markdown_path(path: &Path) -> bool {
    path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let e = e.to_ascii_lowercase();
            e == "md" || e == "markdown"
        })
        .unwrap_or(false)
}



fn rel_path_components_ok(rel_path: &str) -> Result<(), String> {
    if rel_path.is_empty() {
        return Err("empty relative path".to_string());
    }
    for part in rel_path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err("invalid relative path".to_string());
        }
    }
    Ok(())
}





pub(crate) fn join_under_root(canonical_root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    rel_path_components_ok(rel_path)?;
    let mut out = canonical_root.to_path_buf();
    for part in rel_path.split('/').filter(|p| !p.is_empty()) {
        out.push(part);
    }
    Ok(out)
}

fn sha256_hex_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// 校验前端传入的 SHA-256 十六进制串（小写比较）
fn normalize_client_sha256_hex(s: &str) -> Result<String, String> {
    let t = s.trim().to_ascii_lowercase();
    if t.len() != 64 {
        return Err("DISK_BASELINE_INVALID: expected 64 hex characters".to_string());
    }
    if !t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("DISK_BASELINE_INVALID: non-hex character in sha256".to_string());
    }
    Ok(t)
}




/// 将 I/O 错误转为前端可展示的英文文案；权限拒绝时附带操作上下文便于排查
pub(crate) fn sanitize_io_error(err: std::io::Error, permission_context: &'static str) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "File not found".to_string(),
        std::io::ErrorKind::PermissionDenied => {
            format!("Permission denied ({permission_context})")
        }
        std::io::ErrorKind::AlreadyExists => "File already exists".to_string(),
        _ => "Operation failed".to_string(),
    }
}

pub(crate) fn lock_workspace_root(state: &tauri::State<'_, WorkspaceState>) -> Result<PathBuf, String> {
    let guard = match state.root.lock() {
        Ok(g) => g,
        Err(poisoned) => {
            eprintln!("[workspace] mutex was poisoned, recovering inner data");
            poisoned.into_inner()
        }
    };
    guard
        .clone()
        .ok_or_else(|| "workspace is not initialized".to_string())
}

















#[tauri::command]
async fn get_vault_config_for_ui(state: tauri::State<'_, WorkspaceState>) -> Result<vault_config::VaultConfigForUi, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || vault_config::load_for_ui(&canonical_root))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_vault_config_patch(
    patch: vault_config::VaultConfigPatch,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || vault_config::save_patch(&canonical_root, patch))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_ai_conversations(
    state: tauri::State<'_, WorkspaceState>,
) -> Result<ai_conversations::ListAiConversationsResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || ai_conversations::list_ai_conversations_blocking(&canonical_root))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn create_ai_conversation(
    args: ai_conversations::CreateAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<ai_conversations::CreateAiConversationResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || ai_conversations::create_ai_conversation_blocking(&canonical_root, args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn load_ai_conversation(
    args: ai_conversations::LoadAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<ai_conversations::ConversationBodyOut, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || ai_conversations::load_ai_conversation_blocking(&canonical_root, args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_ai_conversation(
    args: ai_conversations::SaveAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || ai_conversations::save_ai_conversation_blocking(&canonical_root, args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_active_ai_conversation(
    args: ai_conversations::SetActiveAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || ai_conversations::set_active_ai_conversation_blocking(&canonical_root, args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_ai_conversation(
    args: ai_conversations::DeleteAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || ai_conversations::delete_ai_conversation_blocking(&canonical_root, args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_thought_mgmt_ai_conversations(
    state: tauri::State<'_, WorkspaceState>,
) -> Result<ai_conversations::ListAiConversationsResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        ai_conversations::list_thought_mgmt_ai_conversations_blocking(&canonical_root)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn create_thought_mgmt_ai_conversation(
    args: ai_conversations::CreateAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<ai_conversations::CreateAiConversationResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        ai_conversations::create_thought_mgmt_ai_conversation_blocking(&canonical_root, args)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn load_thought_mgmt_ai_conversation(
    args: ai_conversations::LoadAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<ai_conversations::ConversationBodyOut, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        ai_conversations::load_thought_mgmt_ai_conversation_blocking(&canonical_root, args)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_thought_mgmt_ai_conversation(
    args: ai_conversations::SaveAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        ai_conversations::save_thought_mgmt_ai_conversation_blocking(&canonical_root, args)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_active_thought_mgmt_ai_conversation(
    args: ai_conversations::SetActiveAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        ai_conversations::set_active_thought_mgmt_ai_conversation_blocking(&canonical_root, args)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_thought_mgmt_ai_conversation(
    args: ai_conversations::DeleteAiConversationArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<(), String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        ai_conversations::delete_thought_mgmt_ai_conversation_blocking(&canonical_root, args)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn search_workspace_context(
    args: vault_context_search::SearchWorkspaceContextArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<vault_context_search::SearchWorkspaceContextResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || vault_context_search::search_workspace_context_blocking(&canonical_root, args))
        .await
        .map_err(|e| e.to_string())?
}



#[tauri::command]
async fn search_workspace_text(
    args: workspace_text_search::SearchWorkspaceTextArgs,
    state: tauri::State<'_, WorkspaceState>,
) -> Result<workspace_text_search::WorkspaceTextSearchResponse, String> {
    let canonical_root = lock_workspace_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || workspace_text_search::search_workspace_text_blocking(&canonical_root, args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_depth_decisions(
    state: tauri::State<'_, WorkspaceState>,
) -> Result<Vec<depth_decisions::DepthDecisionEntry>, String> {
    let canonical_root = lock_workspace_root(&state)?;
    Ok(depth_decisions::read_recent_decisions(&canonical_root, 50))
}



pub fn run() {
    tauri::Builder::default()
        .manage(WorkspaceState::default())
        .manage(Arc::new(llm::build_shared_http_client()))
        .manage(Arc::new(semantic_index::EmbeddingCache::new()))
        .manage(Arc::new(llm::LlmSessionState::default()))
        .manage(Arc::new(llm::approval::ToolApprovalState::new()))
        .manage(Arc::new(tools::ToolRegistry::new()))
        .manage(Arc::new(skills::SkillRegistry::new()))
        .manage(Arc::new(tokio::sync::Semaphore::new(skills::SKILL_CONCURRENCY)))
        .manage({
            let audit_sink: Arc<dyn tools::context::AuditSink> = Arc::new(
                tools::audit::NullAuditSink
            );
            let privacy_filter: Arc<dyn tools::context::PrivacyFilter> = Arc::new(
                tools::privacy::KfPrivateFilter
            );
            Arc::new(tools::ToolContextFactory::new(audit_sink, privacy_filter))
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            workspace_init::open_workspace,
            workspace_init::refresh_md_tree,
            workspace_files::read_markdown_file,
            workspace_files::get_markdown_file_signature,
            workspace_files::write_markdown_file,
            workspace_files::save_image_asset,
            workspace_files::read_image_asset,
            workspace_files::move_workspace_entry,
            workspace_files::delete_markdown_file,
            workspace_watchers::sync_open_markdown_watchers,
            workspace_files::create_workspace_folder,
            workspace_files::delete_workspace_folder,
            workspace_files::rename_workspace_folder,
            get_vault_config_for_ui,
            save_vault_config_patch,
            llm::list_models,
            llm::clear_agent_memory,
            llm::apply_memory_proposals,
            llm::get_pending_memory_proposals,
            llm::dismiss_memory_proposals,
            llm::start_chat_stream,
            llm::abort_llm_stream,
            llm::respond_tool_approval,
            llm::clear_conversation_approvals,
            list_ai_conversations,
            create_ai_conversation,
            load_ai_conversation,
            save_ai_conversation,
            set_active_ai_conversation,
            delete_ai_conversation,
            list_thought_mgmt_ai_conversations,
            create_thought_mgmt_ai_conversation,
            load_thought_mgmt_ai_conversation,
            save_thought_mgmt_ai_conversation,
            set_active_thought_mgmt_ai_conversation,
            delete_thought_mgmt_ai_conversation,
            search_workspace_context,
            search_workspace_text,
            thought_commands::parse_note_thoughts,
            thought_commands::list_vault_thoughts,
            thought_commands::create_standalone_thought,
            thought_commands::update_thought_body,
            thought_commands::delete_thought,
            thought_commands::get_thought_detail,
            thought_commands::insert_thought_to_note,
            thought_commands::apply_challenge_pass_to_thought,
            thought_commands::append_ai_thought_reference,
            cognitive_report::generate_cognitive_report,
            discovery_commands::check_cognitive_push_now,
            thought_commands::get_thought_growth_story,
            thought_commands::export_growth_story_as_image,
            understanding_graph::scan_understanding_graph,
            challenge_review::generate_challenge_question,
            challenge_review::evaluate_challenge_answer,
            challenge_review::list_review_queue,
            challenge_review::count_vault_thoughts_for_review,
            challenge_feedback::submit_challenge_feedback,
            challenge_feedback::get_feedback_stats,
            thought_commands::search_thought_for_invite,
            list_depth_decisions,
            passive_highlight::detect_passive_highlight,
            passive_highlight::increment_passive_highlight_inaccuracy,
            writing_coach::analyze_writing_coach,
            knowforge_analytics::append_knowforge_analytics,
            discovery_commands::rebuild_embeddings,
            discovery_commands::get_embedding_rebuild_progress,
            discovery_commands::get_embedding_status,
            discovery_commands::semantic_search,
            discovery_commands::suggest_related_notes,
            discovery_commands::build_topic_network,
            discovery_commands::get_topic_cache_status,
            discovery_commands::export_topic_index_markdown,
            discovery_commands::add_manual_topic_semantic,
            tools::commands::list_tools,
            tools::commands::invoke_tool,
            skills::commands::list_skills,
            skills::commands::invoke_skill,
            skills::commands::create_custom_skill,
            skills::commands::update_custom_skill,
            skills::commands::delete_custom_skill,
            skills::commands::reload_custom_skills,
            skills::commands::list_available_tools,
            onboarding::seed_onboarding_content,
            discovery_commands::list_latent_candidates,
            discovery_commands::list_discovery_candidates,
            discovery_commands::confirm_discovery_batch,
            discovery_commands::batch_dismiss_candidates,
            discovery_commands::batch_promote_candidates,
            discovery_commands::list_discovery_daily_picks,
            discovery_commands::trigger_latent_scan,
            discovery_commands::promote_candidate_to_thought,
            discovery_commands::dismiss_latent_candidate
        ])
        .setup(|app| {

            let registry = app.state::<Arc<tools::ToolRegistry>>();
            tools::register_builtin_tools(&registry, Some(app.handle()))
                .expect("failed to register builtin tools");
            let skill_registry = app.state::<Arc<skills::SkillRegistry>>();
            skills::register_builtin_skills(&skill_registry, &registry)
                .expect("failed to register builtin skills");
            // 自定义 Skill 在 open_workspace 命令中加载（setup 阶段 workspace root 尚未设置）
            // Iter 5 #4: register `skill.<id>` tool wrappers AFTER skills + tools
            // are populated, so the main agent loop can auto-invoke them.
            let semaphore = app.state::<Arc<tokio::sync::Semaphore>>();
            skills::register_skill_tools(
                &app.handle().clone(),
                &skill_registry,
                &registry,
                Arc::clone(&semaphore),
            )
            .expect("failed to register skill tool wrappers");
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
