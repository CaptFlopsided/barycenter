#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod aec;
mod agent;
mod autostart;
mod coding_tools;
mod connect_apps;
mod conversation;
mod desktop_control;
mod diagnostics;
mod durable_runs;
mod extensions;
mod handsfree;
mod identity;
mod integrations;
mod llm;
mod memory;
mod os_voice;
mod pet;
mod setup_detect;
mod subagents;
mod scheduler;
mod sessions;
mod skills;
mod speech;
mod tools;
mod voice;

use coding_tools::{CommandOutput, DirEntryItem, FileReadResult, PatchResult, SearchHit};
use connect_apps::{ConnectApp, ConnectAppStatus};
use conversation::{ChatMessage, ConversationStore, PersonalitySettings};
use llm::{LlmConfig, LlmRouter, LlmStatus, ProviderTestResult};
use pet::{PetBounds, PetState};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub static ALLOW_EXIT: AtomicBool = AtomicBool::new(false);
pub static CHAT_CANCEL: AtomicBool = AtomicBool::new(false);
pub static CHAT_BUSY: AtomicBool = AtomicBool::new(false);

struct ChatBusyGuard;
impl Drop for ChatBusyGuard {
    fn drop(&mut self) {
        CHAT_BUSY.store(false, Ordering::SeqCst);
    }
}
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State, WindowEvent};

pub struct AppState {
    conversation: Mutex<ConversationStore>,
    sessions: Mutex<sessions::SessionStore>,
    pub llm: LlmRouter,
    pub memory: memory::MemoryStore,
    pub scheduler: scheduler::SchedulerStore,
    pub approvals: agent::ApprovalManager,
    pub pet: PetState,
}

#[derive(Debug, Serialize)]
pub struct ChatReply {
    pub text: String,
    pub speech: String,
    pub provider: String,
    pub used_search: bool,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub cancelled: bool,
}

pub fn data_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("Barycenter");
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    #[cfg(target_os = "macos")]
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Barycenter");
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            let p = PathBuf::from(xdg).join("Barycenter");
            let _ = std::fs::create_dir_all(&p);
            return p;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home).join(".local").join("share").join("Barycenter");
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    let p = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("data");
    let _ = std::fs::create_dir_all(&p);
    p
}

/// barycenter-ui.log never grows past this; when it does it is rotated to a single
/// barycenter-ui.prev.log (overwriting the previous one), so logs stay bounded even
/// with background jobs running 24/7.
pub const MAX_UI_LOG_BYTES: u64 = 512 * 1024;
static UI_LOG_LOCK: Mutex<()> = Mutex::new(());

/// Rotate the log at path to prev (replacing any existing prev) if it exceeds max_bytes.
pub fn rotate_log_if_needed(path: &Path, prev: &Path, max_bytes: u64) -> bool {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size <= max_bytes {
        return false;
    }
    let _ = std::fs::remove_file(prev);
    if std::fs::rename(path, prev).is_err() {
        // Fall back to truncating in place so the log can never grow unbounded.
        let _ = std::fs::write(path, b"");
    }
    true
}

pub fn log_ui_diag(msg: &str) {
    let _guard = UI_LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = data_dir();
    let path = dir.join("barycenter-ui.log");
    rotate_log_if_needed(&path, &dir.join("barycenter-ui.prev.log"), MAX_UI_LOG_BYTES);
    let ts = chrono::Local::now().format("%H:%M:%S%.3f");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "[{}] {}", ts, msg);
    }
}

#[tauri::command]
fn ui_diag_log(msg: String) {
    log_ui_diag(&msg);
}

#[tauri::command]
fn get_sanitized_diagnostics(app: AppHandle, state: State<AppState>) -> String {
    diagnostics::collect_sanitized_diagnostics(&app, &state)
}

#[tauri::command]
fn open_feedback_issue(kind: String, state: State<AppState>) -> Result<String, String> {
    diagnostics::open_feedback_issue(&kind, &state)
}

#[tauri::command]
async fn get_connect_apps_status(state: State<'_, AppState>) -> Result<Vec<ConnectAppStatus>, String> {
    let has_key = state.llm.status().config.openai_api.has_api_key;
    Ok(connect_apps::probe_connect_statuses(&data_dir(), has_key).await)
}

#[tauri::command]
fn list_microphones() -> Vec<voice::MicDevice> {
    voice::list_microphones()
}

#[tauri::command]
fn set_microphone(mic_id: i32) -> i32 {
    let id = voice::set_selected_mic(&data_dir(), mic_id);
    handsfree::notify_mic_changed();
    id
}

#[tauri::command]
fn start_recording() -> Result<voice::MicStatus, String> {
    voice::start_recording()
}

#[tauri::command]
fn cancel_recording() {
    voice::cancel_recording();
}

#[tauri::command]
fn get_mic_status() -> voice::MicStatus {
    voice::get_mic_status()
}

#[tauri::command]
async fn stop_and_transcribe() -> Result<voice::TranscribeResult, String> {
    voice::stop_and_transcribe().await
}

#[tauri::command]
async fn speak_native(text: String, output_device_id: Option<i32>, volume: Option<f32>, state: State<'_, AppState>) -> Result<(), String> {
    if state.pet.muted.load(Ordering::SeqCst) {
        return Err("Muted".to_string());
    }
    let clean = speech::normalize_speech(&text);
    match os_voice::speak_with_fallback(&clean).await? {
        Some(raw_wav) => {
            let wav = voice::master_tts_wav(&raw_wav).map(|(w, _)| w).unwrap_or(raw_wav);
            tokio::task::spawn_blocking(move || voice::play_wav_with_output(wav, output_device_id, volume))
                .await
                .map_err(|e| e.to_string())?
                .map(|_| ())
        }
        None => Ok(()),
    }
}


#[tauri::command]
fn list_audio_outputs() -> Vec<voice::AudioOutputDevice> {
    voice::list_audio_outputs()
}

#[tauri::command]
fn get_audio_output_settings() -> voice::AudioOutputSettings {
    voice::get_audio_output_settings()
}

#[tauri::command]
fn set_audio_output_settings(
    output_device_id: Option<i32>,
    volume: Option<f32>,
) -> voice::AudioOutputSettings {
    voice::set_audio_output_settings(&data_dir(), output_device_id, volume)
}

#[tauri::command]
async fn test_audio_output(
    output_device_id: Option<i32>,
    volume: Option<f32>,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    if state.pet.muted.load(Ordering::SeqCst) {
        return Err("Muted".to_string());
    }
    let (wav, source) = match os_voice::speak_with_fallback("Barycenter audio output check. Volume and output device are set.").await {
        Ok(Some(w)) => (voice::master_tts_wav(&w).map(|(m, _)| m).unwrap_or(w), "local TTS"),
        Ok(None) => (voice::make_chime_wav(), "os voice"),
        Err(_) => (voice::make_chime_wav(), "chime"),
    };
    let opened = tokio::task::spawn_blocking(move || voice::play_wav_with_output(wav, output_device_id, volume))
        .await
        .map_err(|e| e.to_string())??;
    Ok(serde_json::json!({ "opened_device_id": opened, "source": source }))
}


#[tauri::command]
fn get_handsfree_status() -> handsfree::HandsFreeStatus {
    handsfree::get_status()
}

#[tauri::command]
fn set_handsfree_enabled(app: AppHandle, enabled: bool) -> handsfree::HandsFreeStatus {
    handsfree::set_enabled(&app, enabled)
}

pub async fn process_chat_prompt_with_timing(
    app: &AppHandle,
    prompt: String,
    stt_ms: u64,
) -> Result<ChatReply, String> {
    let state = app.state::<AppState>();
    run_chat_stream(app, &state, prompt, "handsfree", true, Some(stt_ms)).await
}

#[tauri::command]
fn stop_speaking(app: AppHandle) {
    CHAT_CANCEL.store(true, Ordering::SeqCst);
    voice::stop_speaking();
    let _ = app.emit("voice-speaking", false);
}

#[tauri::command]
fn get_connect_apps() -> Vec<ConnectApp> {
    connect_apps::list_connect_apps()
}

#[tauri::command]
fn open_connect_app(app_id: String, secondary: Option<bool>) -> Result<String, String> {
    connect_apps::open_connect_app(&app_id, secondary.unwrap_or(false))
}

#[tauri::command]
fn set_active_provider(state: State<AppState>, provider: String) -> Result<LlmStatus, String> {
    state.llm.set_active_provider(&provider)
}

#[tauri::command]
fn set_thinking_enabled(state: State<AppState>, enabled: bool) -> Result<LlmStatus, String> {
    state.llm.set_thinking_enabled(enabled)
}

#[tauri::command]
fn memory_list(state: State<AppState>) -> Vec<memory::MemoryEntry> {
    state.memory.list()
}

#[tauri::command]
fn memory_add(state: State<AppState>, category: String, content: String) -> Result<memory::MemoryEntry, String> {
    state.memory.remember(&category, &content)
}

#[tauri::command]
fn memory_delete(state: State<AppState>, id: String) -> Result<bool, String> {
    state.memory.delete_by_id(&id)
}

#[tauri::command]
fn memory_search(state: State<AppState>, query: String) -> Vec<memory::MemoryEntry> {
    state.memory.recall(&query, 25)
}

#[tauri::command]
fn skills_list() -> Vec<skills::SkillSummary> {
    skills::list_skills(&data_dir())
}

#[tauri::command]
fn skills_get(name: String) -> Result<skills::SkillDetail, String> {
    skills::get_skill(&data_dir(), &name)
}

#[tauri::command]
fn skills_save(
    name: String,
    description: String,
    triggers: Vec<String>,
    body: String,
) -> Result<skills::SkillDetail, String> {
    skills::save_skill(&data_dir(), &name, &description, triggers, &body)
}

#[tauri::command]
fn skills_delete(name: String) -> Result<bool, String> {
    skills::delete_skill(&data_dir(), &name)
}

#[tauri::command]
fn jobs_list(state: State<AppState>) -> Vec<scheduler::ScheduledJob> {
    state.scheduler.list()
}

#[tauri::command]
fn jobs_save(state: State<AppState>, job: scheduler::SaveJobInput) -> Result<scheduler::ScheduledJob, String> {
    state.scheduler.save_job(job)
}

#[tauri::command]
fn jobs_toggle(state: State<AppState>, id: String, enabled: bool) -> Result<scheduler::ScheduledJob, String> {
    state.scheduler.toggle_job(&id, enabled)
}

#[tauri::command]
fn jobs_delete(state: State<AppState>, id: String) -> Result<bool, String> {
    state.scheduler.delete_job(&id)
}

#[tauri::command]
async fn jobs_run_now(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<scheduler::ScheduledJob, String> {
    let job = state
        .scheduler
        .get(&id)
        .ok_or_else(|| format!("Job '{}' not found.", id))?;
    scheduler::execute_job(&app, job).await
}

#[tauri::command]
fn approve_tool_call(state: State<AppState>, id: String, approved: bool) -> Result<bool, String> {
    Ok(state.approvals.resolve(&id, approved))
}

#[tauri::command]
async fn screen_copilot(question: Option<String>) -> Result<tools::ScreenCopilotResult, String> {
    tools::screen_copilot(question.as_deref().unwrap_or("")).await
}

#[tauri::command]
fn start_pet_drag(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("pet") {
        win.start_dragging().map_err(|e| e.to_string())?;
    }
    Ok(())
}
#[tauri::command]
fn get_llm_status(state: State<AppState>) -> LlmStatus {
    state.llm.status()
}

#[tauri::command]
fn set_llm_config(
    state: State<AppState>,
    config: LlmConfig,
    openai_api_key: Option<String>,
    custom_api_key: Option<String>,
) -> Result<LlmStatus, String> {
    state.llm.save_config(&config, openai_api_key, custom_api_key)?;
    Ok(state.llm.status())
}

#[tauri::command]
fn complete_setup(state: State<AppState>) -> Result<LlmStatus, String> {
    state.llm.mark_setup_complete()
}

#[tauri::command]
fn get_integrations() -> integrations::IntegrationsStatus {
    integrations::status(&data_dir())
}

#[tauri::command]
fn set_integrations(
    config: integrations::IntegrationsConfig,
    ha_token: Option<String>,
) -> Result<integrations::IntegrationsStatus, String> {
    integrations::save_config(&data_dir(), &config, ha_token)?;
    Ok(integrations::status(&data_dir()))
}

#[tauri::command]
async fn test_llm_provider(state: State<'_, AppState>, provider: Option<String>) -> Result<ProviderTestResult, String> {
    Ok(state.llm.test_provider(provider).await)
}

#[tauri::command]
async fn ha_check_status() -> Result<tools::HaStatus, String> {
    Ok(tools::ha_check_status(&data_dir()).await)
}

#[tauri::command]
async fn ha_list_entities(domain: Option<String>) -> Result<Vec<tools::HaEntity>, String> {
    tools::ha_list_entities(&data_dir(), domain.as_deref()).await
}

#[tauri::command]
async fn ha_call_service(domain: String, service: String, entity_id: String) -> Result<String, String> {
    tools::ha_call_service(&data_dir(), &domain, &service, &entity_id).await
}

#[tauri::command]
async fn web_search(query: String) -> Result<Vec<tools::SearchResultItem>, String> {
    tools::web_search_ddg(&query).await
}

#[tauri::command]
async fn detect_local_backends() -> Vec<setup_detect::DetectedBackend> {
    setup_detect::detect_local_backends().await
}

#[tauri::command]
async fn test_setup_connection(state: State<'_, AppState>) -> Result<setup_detect::ConnectionCheck, String> {
    Ok(setup_detect::test_setup_connection(&state.llm).await)
}

#[tauri::command]
fn get_autostart() -> Result<bool, String> {
    autostart::get_autostart()
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<bool, String> {
    autostart::set_autostart(enabled)
}

#[tauri::command]
fn get_assistant_identity() -> identity::AssistantIdentity {
    identity::current_identity()
}

#[tauri::command]
fn set_assistant_identity(
    app: AppHandle,
    assistant_name: String,
    wake_word: Option<String>,
) -> Result<identity::AssistantIdentity, String> {
    let wake = wake_word.unwrap_or_default();
    let saved = identity::save_identity(&data_dir(), &assistant_name, &wake)?;
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_title(&saved.assistant_name);
    }
    let _ = app.emit("assistant-identity", &saved);
    Ok(saved)
}

#[tauri::command]
fn list_subagents() -> Vec<subagents::SubAgentSummary> {
    subagents::list_subagents(&data_dir())
}

#[tauri::command]
fn get_subagent(id: String) -> Result<subagents::SubAgentProfile, String> {
    subagents::get_subagent(&data_dir(), &id)
}

#[tauri::command]
fn save_subagent(profile: subagents::SubAgentProfile) -> Result<subagents::SubAgentProfile, String> {
    subagents::save_subagent(&data_dir(), profile)
}

#[tauri::command]
fn delete_subagent(id: String) -> Result<(), String> {
    subagents::delete_subagent(&data_dir(), &id)
}

#[tauri::command]
async fn chat_subagent(state: State<'_, AppState>, id: String, prompt: String) -> Result<String, String> {
    let profile = subagents::get_subagent(&data_dir(), &id)?;
    agent::run_subagent_task(&state.llm, &data_dir(), &profile.name, &prompt).await
}

#[tauri::command]
fn get_personality(state: State<AppState>) -> PersonalitySettings {
    state.conversation.lock().unwrap().settings.clone()
}

#[tauri::command]
fn set_personality(state: State<AppState>, settings: PersonalitySettings) -> PersonalitySettings {
    let mut guard = state.conversation.lock().unwrap();
    guard.settings = settings.clone();
    settings
}

#[tauri::command]
fn get_messages(state: State<AppState>) -> Vec<ChatMessage> {
    state.conversation.lock().unwrap().messages.clone()
}

#[tauri::command]
fn clear_chat(state: State<AppState>) -> Vec<ChatMessage> {
    let mut guard = state.conversation.lock().unwrap();
    guard.clear();
    let _ = state.sessions.lock().unwrap().new_session(None);
    Vec::new()
}

#[tauri::command]
async fn send_chat(state: State<'_, AppState>, prompt: String) -> Result<ChatReply, String> {
    let trimmed = prompt.trim().to_string();
    if trimmed.is_empty() {
        return Err("Empty message".to_string());
    }
    if CHAT_BUSY.swap(true, Ordering::SeqCst) {
        return Err("Barycenter is still answering the previous message.".to_string());
    }
    let _busy = ChatBusyGuard;

    let mut used_search = false;
    {
        let entry_id = state.sessions.lock().unwrap().append_message("user", &trimmed).ok().map(|e| e.id);
        let mut guard = state.conversation.lock().unwrap();
        guard.push_with_id("user", trimmed.clone(), entry_id);
    }

    if let Some(ha_summary) = tools::maybe_handle_ha_context(&data_dir(), &trimmed).await {
        let mut guard = state.conversation.lock().unwrap();
        guard.push_tool_summary("home_assistant", &ha_summary);
    }

    if tools::should_web_search(&trimmed) {
        if let Ok(items) = tools::web_search_ddg(&trimmed).await {
            if !items.is_empty() {
                used_search = true;
                let summary = items
                    .iter()
                    .take(3)
                    .map(|it| format!("{}: {}", it.title, it.snippet))
                    .collect::<Vec<_>>()
                    .join(" | ");
                let mut guard = state.conversation.lock().unwrap();
                guard.push_tool_summary("web_search", &summary);
            }
        }
    }

    let (api_messages, discretion) = {
        let guard = state.conversation.lock().unwrap();
        (guard.build_api_messages(), guard.settings.discretion)
    };

    let active = state.llm.load_config().active_provider;
    let reply_text = state.llm.chat(api_messages).await?;
    let speech_text = speech::safe_line(&reply_text, discretion);

    let messages = {
        let entry_id = state.sessions.lock().unwrap().append_message("assistant", &reply_text).ok().map(|e| e.id);
        let mut guard = state.conversation.lock().unwrap();
        guard.push_with_id("assistant", reply_text.clone(), entry_id);
        guard.messages.clone()
    };

    Ok(ChatReply {
        text: reply_text,
        speech: speech_text,
        provider: active,
        used_search,
        messages,
        cancelled: false,
    })
}


#[tauri::command]
fn cancel_chat() {
    CHAT_CANCEL.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn send_chat_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    prompt: String,
    speak: Option<bool>,
    stt_ms: Option<u64>,
) -> Result<ChatReply, String> {
    run_chat_stream(&app, &state, prompt, "ui", speak.unwrap_or(false), stt_ms).await
}

async fn run_chat_stream(
    app: &AppHandle,
    state: &AppState,
    prompt: String,
    source: &str,
    speak: bool,
    stt_ms: Option<u64>,
) -> Result<ChatReply, String> {
    let trimmed = prompt.trim().to_string();
    if trimmed.is_empty() {
        return Err("Empty message".to_string());
    }
    if CHAT_BUSY.swap(true, Ordering::SeqCst) {
        return Err("Barycenter is still answering the previous message.".to_string());
    }
    let _busy = ChatBusyGuard;
    CHAT_CANCEL.store(false, Ordering::SeqCst);

    let result = send_chat_stream_inner(app, state, trimmed, source, speak, stt_ms).await;
    if let Err(ref e) = result {
        let _ = app.emit("chat-stream-error", e.clone());
    }
    result
}

async fn send_chat_stream_inner(
    app: &AppHandle,
    state: &AppState,
    trimmed: String,
    source: &str,
    speak: bool,
    stt_ms: Option<u64>,
) -> Result<ChatReply, String> {
    let turn_start = std::time::Instant::now();
    let mut used_search = false;
    {
        let entry_id = state.sessions.lock().unwrap().append_message("user", &trimmed).ok().map(|e| e.id);
        let mut guard = state.conversation.lock().unwrap();
        guard.push_with_id("user", trimmed.clone(), entry_id);
    }

    if let Some(ha_summary) = tools::maybe_handle_ha_context(&data_dir(), &trimmed).await {
        let mut guard = state.conversation.lock().unwrap();
        guard.push_tool_summary("home_assistant", &ha_summary);
    }

    if tools::should_web_search(&trimmed) {
        if let Ok(items) = tools::web_search_ddg(&trimmed).await {
            if !items.is_empty() {
                used_search = true;
                let summary = items
                    .iter()
                    .take(3)
                    .map(|it| format!("{}: {}", it.title, it.snippet))
                    .collect::<Vec<_>>()
                    .join(" | ");
                let mut guard = state.conversation.lock().unwrap();
                guard.push_tool_summary("web_search", &summary);
            }
        }
    }

    let dir = data_dir();
    let mut extra_blocks: Vec<String> = Vec::new();
    if let Some(mem_block) = state.memory.prompt_block(&trimmed, 8) {
        extra_blocks.push(mem_block);
    }
    if let Some(skill_block) = skills::catalog_prompt_block(&dir) {
        extra_blocks.push(skill_block);
    }
    extra_blocks.push(agent::tool_system_prompt());

    let (api_messages, discretion) = {
        let guard = state.conversation.lock().unwrap();
        (guard.build_api_messages_with_context(speak, &extra_blocks), guard.settings.discretion)
    };

    let active = state.llm.load_config().active_provider;
    let _ = app.emit("chat-stream-start", serde_json::json!({ "provider": active, "prompt": trimmed, "source": source }));

    let voice_active = speak && !state.pet.muted.load(Ordering::SeqCst);
    let mut chunker = speech::SpeechChunker::new(discretion);
    let mut tts_session = if voice_active {
        let app_first = app.clone();
        let app_done = app.clone();
        let is_hf = source == "handsfree";
        Some(voice::StreamingTtsSession::start(
            turn_start,
            Some(Box::new(move || {
                let _ = app_first.emit("voice-speaking", true);
                if is_hf {
                    handsfree::set_speaking_state(&app_first);
                }
            })),
            Some(Box::new(move || {
                let _ = app_done.emit("voice-speaking", false);
            })),
        ))
    } else {
        None
    };

    let mut llm_ttft_ms: Option<u64> = None;
    let outcome = agent::run_agent_stream(
        app,
        &state.llm,
        &state.memory,
        &state.approvals,
        &dir,
        api_messages,
        &CHAT_CANCEL,
        |delta| {
            if llm_ttft_ms.is_none() && !delta.is_empty() {
                llm_ttft_ms = Some(turn_start.elapsed().as_millis() as u64);
            }
            let _ = app.emit("chat-stream-delta", delta.to_string());
            if let Some(ref tts) = tts_session {
                for chunk in chunker.push_delta(delta) {
                    tts.push_chunk(chunk);
                }
            }
        },
    )
    .await;

    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            if tts_session.is_some() {
                voice::stop_speaking();
                let _ = app.emit("voice-speaking", false);
            }
            return Err(e);
        }
    };

    if let Some(ref mut tts) = tts_session {
        if !outcome.cancelled {
            if let Some(tail) = chunker.finish() {
                tts.push_chunk(tail);
            }
        }
        tts.finish_input();
    }

    if outcome.used_search {
        used_search = true;
    }
    if outcome.steps > 0 {
        log_ui_diag(&format!("AGENT_TURN source={} steps={}", source, outcome.steps));
    }
    let reply_text = outcome.text;
    let speech_text = speech::safe_line(&reply_text, discretion);
    let messages = {
        let entry_id = if !reply_text.trim().is_empty() {
            state.sessions.lock().unwrap().append_message("assistant", &reply_text).ok().map(|e| e.id)
        } else {
            None
        };
        let mut guard = state.conversation.lock().unwrap();
        if !reply_text.trim().is_empty() {
            guard.push_with_id("assistant", reply_text.clone(), entry_id);
        }
        guard.messages.clone()
    };

    let reply = ChatReply {
        text: reply_text,
        speech: speech_text,
        provider: active,
        used_search,
        messages,
        cancelled: outcome.cancelled,
    };
    let _ = app.emit("chat-stream-done", &reply);

    if let Some(tts) = tts_session {
        let src = source.to_string();
        let stt_val = stt_ms.unwrap_or(0);
        let ttft_val = llm_ttft_ms.unwrap_or(0);
        if source == "handsfree" {
            let metrics = tts.wait_done().await;
            log_ui_diag(&format!(
                "VOICE_TIMING source={} stt_ms={} llm_ttft_ms={} first_chunk_tts_ms={} first_audio_ms={} total_chunks={}",
                src,
                stt_val,
                ttft_val,
                metrics.first_chunk_tts_ms.unwrap_or(0),
                metrics.first_audio_ms.unwrap_or(0),
                metrics.total_chunks
            ));
        } else {
            tokio::spawn(async move {
                let metrics = tts.wait_done().await;
                log_ui_diag(&format!(
                    "VOICE_TIMING source={} stt_ms={} llm_ttft_ms={} first_chunk_tts_ms={} first_audio_ms={} total_chunks={}",
                    src,
                    stt_val,
                    ttft_val,
                    metrics.first_chunk_tts_ms.unwrap_or(0),
                    metrics.first_audio_ms.unwrap_or(0),
                    metrics.total_chunks
                ));
            });
        }
    }

    Ok(reply)
}

#[tauri::command]
async fn probe_fleet() -> Result<Vec<tools::FleetNodeStatus>, String> {
    Ok(tools::probe_fleet(data_dir()).await)
}

#[tauri::command]
fn media_control(action: String) -> Result<String, String> {
    tools::media_control(&action)
}

#[tauri::command]
async fn speak_tts(text: String, state: State<'_, AppState>) -> Result<String, String> {
    if state.pet.muted.load(Ordering::SeqCst) {
        return Err("Muted".to_string());
    }
    let clean = speech::normalize_speech(&text);
    match os_voice::speak_with_fallback(&clean).await? {
        Some(_) => tools::tts_speak_data_url(&clean).await,
        None => Ok(String::new()),
    }
}

// --- Native Coding Tools ---

#[tauri::command]
fn code_list_dir(path: String, max_depth: Option<usize>) -> Result<Vec<DirEntryItem>, String> {
    coding_tools::code_list_dir(&path, max_depth)
}

#[tauri::command]
fn code_read_file(path: String, offset: Option<usize>, limit: Option<usize>) -> Result<FileReadResult, String> {
    coding_tools::code_read_file(&path, offset, limit)
}

#[tauri::command]
fn code_write_file(path: String, content: String) -> Result<usize, String> {
    coding_tools::code_write_file(&path, &content)
}

#[tauri::command]
fn code_patch_file(path: String, old_str: String, new_str: String) -> Result<PatchResult, String> {
    coding_tools::code_patch_file(&path, &old_str, &new_str)
}

#[tauri::command]
fn code_search(dir: String, pattern: String, max_results: Option<usize>) -> Result<Vec<SearchHit>, String> {
    coding_tools::code_search(&dir, &pattern, max_results)
}

#[tauri::command]
async fn code_git_status(repo_dir: String) -> Result<CommandOutput, String> {
    tokio::task::spawn_blocking(move || coding_tools::code_git_status(&repo_dir))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn code_git_diff(repo_dir: String, staged: Option<bool>) -> Result<CommandOutput, String> {
    let s = staged.unwrap_or(false);
    tokio::task::spawn_blocking(move || coding_tools::code_git_diff(&repo_dir, s))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn code_git_log(repo_dir: String, limit: Option<usize>) -> Result<CommandOutput, String> {
    tokio::task::spawn_blocking(move || coding_tools::code_git_log(&repo_dir, limit))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn code_run_command(
    command: String,
    cwd: Option<String>,
    timeout_secs: Option<u64>,
) -> Result<CommandOutput, String> {
    tokio::task::spawn_blocking(move || coding_tools::code_run_command(&command, cwd.as_deref(), timeout_secs))
        .await
        .map_err(|e| e.to_string())?
}

// --- 3D Desktop Pet Window Commands ---

#[tauri::command]
fn minimize_to_pet(app: AppHandle, state: State<AppState>) -> Result<(), String> {
    pet::minimize_to_pet(&app, &state.pet)
}

#[tauri::command]
fn restore_from_pet(app: AppHandle, state: State<AppState>) -> Result<(), String> {
    pet::restore_from_pet(&app, &state.pet)
}

#[tauri::command]
fn get_pet_bounds(app: AppHandle, state: State<AppState>) -> PetBounds {
    pet::get_pet_bounds(&app, &state.pet)
}

#[tauri::command]
fn set_pet_position(app: AppHandle, x: i32, y: i32) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("pet") {
        win.set_position(PhysicalPosition::new(x, y)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn toggle_pet_stay(state: State<AppState>) -> bool {
    let prev = state.pet.stay_on_monitor.load(Ordering::SeqCst);
    let next = !prev;
    state.pet.stay_on_monitor.store(next, Ordering::SeqCst);
    next
}

#[tauri::command]
fn get_pet_allow_all_monitors(state: State<AppState>) -> bool {
    state.pet.allow_all_monitors.load(Ordering::SeqCst)
}

/// Settings toggle "Allow companion on all monitors". Persisted to
/// pet_settings.json and applied to the live companion immediately.
#[tauri::command]
fn set_pet_allow_all_monitors(app: AppHandle, state: State<AppState>, enabled: bool) -> Result<bool, String> {
    let scale = state.pet.scale();
    pet::save_pet_settings(
        &data_dir(),
        &pet::PetSettings {
            pet_allow_all_monitors: enabled,
            pet_scale: scale,
        },
    )?;
    pet::apply_allow_all_monitors(&app, &state.pet, enabled);
    Ok(enabled)
}

#[tauri::command]
fn get_pet_scale(state: State<AppState>) -> f32 {
    state.pet.scale()
}

#[tauri::command]
fn set_pet_scale(app: AppHandle, state: State<AppState>, scale: f32) -> Result<f32, String> {
    let applied = pet::apply_pet_scale(&app, &state.pet, scale, true);
    let allow_all = state.pet.allow_all_monitors.load(Ordering::SeqCst);
    pet::save_pet_settings(
        &data_dir(),
        &pet::PetSettings {
            pet_allow_all_monitors: allow_all,
            pet_scale: applied,
        },
    )?;
    Ok(applied)
}

// === Audio Mode & Real-Time Echo Cancellation (AEC) commands ===

#[tauri::command]
fn get_audio_mode() -> aec::AudioModeSettings {
    aec::get_audio_mode()
}

#[tauri::command]
fn set_audio_mode(
    app: AppHandle,
    speaker_mode: Option<bool>,
    aec_enabled: Option<bool>,
    speaker_cooldown_ms: Option<u64>,
) -> Result<aec::AudioModeSettings, String> {
    let mut cur = aec::get_audio_mode();
    if let Some(v) = speaker_mode {
        cur.speaker_mode = v;
    }
    if let Some(v) = aec_enabled {
        cur.aec_enabled = v;
    }
    if let Some(v) = speaker_cooldown_ms {
        cur.speaker_cooldown_ms = v;
    }
    let saved = aec::set_audio_mode(&data_dir(), cur)?;
    let _ = app.emit("audio-mode-changed", &saved);
    Ok(saved)
}

// === Branching JSONL Session commands ===

#[tauri::command]
fn session_get_state(state: State<AppState>) -> sessions::SessionStateView {
    state.sessions.lock().unwrap().state_view()
}

#[tauri::command]
fn session_fork(
    state: State<AppState>,
    entry_id: String,
    branch_name: Option<String>,
) -> Result<sessions::SessionStateView, String> {
    let view = state
        .sessions
        .lock()
        .unwrap()
        .fork_from(&entry_id, branch_name.as_deref())?;
    state
        .conversation
        .lock()
        .unwrap()
        .sync_from_session_entries(&view.entries);
    Ok(view)
}

#[tauri::command]
fn session_switch_branch(
    state: State<AppState>,
    branch_name: String,
) -> Result<sessions::SessionStateView, String> {
    let view = state.sessions.lock().unwrap().switch_branch(&branch_name)?;
    state
        .conversation
        .lock()
        .unwrap()
        .sync_from_session_entries(&view.entries);
    Ok(view)
}

#[tauri::command]
fn session_rewind(
    state: State<AppState>,
    entry_id: String,
) -> Result<sessions::SessionStateView, String> {
    let view = state.sessions.lock().unwrap().rewind_to(&entry_id)?;
    state
        .conversation
        .lock()
        .unwrap()
        .sync_from_session_entries(&view.entries);
    Ok(view)
}

#[tauri::command]
fn session_compact(
    state: State<AppState>,
    keep_recent: Option<usize>,
) -> Result<sessions::SessionStateView, String> {
    let view = state
        .sessions
        .lock()
        .unwrap()
        .compact_active_branch(keep_recent.unwrap_or(sessions::DEFAULT_KEEP_RECENT))?;
    state
        .conversation
        .lock()
        .unwrap()
        .sync_from_session_entries(&view.entries);
    Ok(view)
}

#[tauri::command]
fn session_new(
    state: State<AppState>,
    title: Option<String>,
) -> Result<sessions::SessionStateView, String> {
    let view = state.sessions.lock().unwrap().new_session(title.as_deref())?;
    state
        .conversation
        .lock()
        .unwrap()
        .sync_from_session_entries(&view.entries);
    Ok(view)
}

#[tauri::command]
fn session_switch(
    state: State<AppState>,
    session_id: String,
) -> Result<sessions::SessionStateView, String> {
    let view = state.sessions.lock().unwrap().switch_session(&session_id)?;
    state
        .conversation
        .lock()
        .unwrap()
        .sync_from_session_entries(&view.entries);
    Ok(view)
}

// === Hot-Loadable Tool Extension commands ===

#[tauri::command]
fn extensions_list() -> Vec<extensions::ToolExtension> {
    extensions::list_extensions(&data_dir())
}

#[tauri::command]
fn extensions_save(input: extensions::SaveExtensionInput) -> Result<extensions::ToolExtension, String> {
    extensions::save_extension(&data_dir(), input)
}

#[tauri::command]
fn extensions_toggle(slug: String, enabled: bool) -> Result<extensions::ToolExtension, String> {
    extensions::toggle_extension(&data_dir(), &slug, enabled)
}

#[tauri::command]
fn extensions_delete(slug: String) -> Result<bool, String> {
    extensions::delete_extension(&data_dir(), &slug)
}

#[tauri::command]
async fn extensions_test(
    slug: String,
    args: Option<serde_json::Value>,
) -> Result<String, String> {
    let payload = args.unwrap_or_else(|| serde_json::json!({}));
    extensions::execute_extension(&data_dir(), &slug, &payload).await
}

// === Durable Resumable Run commands ===

#[tauri::command]
fn durable_runs_list() -> Vec<durable_runs::DurableRun> {
    durable_runs::list_runs(&data_dir())
}

#[tauri::command]
fn durable_runs_recoverable() -> Vec<durable_runs::DurableRun> {
    durable_runs::list_recoverable_runs(&data_dir())
}

#[tauri::command]
async fn durable_runs_resume(
    app: AppHandle,
    state: State<'_, AppState>,
    run_id: String,
) -> Result<ChatReply, String> {
    let dir = data_dir();
    let run = durable_runs::get_run(&dir, &run_id)?;
    let prompt = durable_runs::build_resume_prompt(&run);
    let _ = durable_runs::update_status(
        &dir,
        &run_id,
        durable_runs::RunStatus::Running,
        Some("Resuming run".to_string()),
        None,
    );
    let res = run_chat_stream(&app, &state, prompt, "resume", false, None).await;
    match &res {
        Ok(reply) if !reply.cancelled => {
            let _ = durable_runs::update_status(
                &dir,
                &run_id,
                durable_runs::RunStatus::Completed,
                None,
                None,
            );
        }
        Ok(_) => {
            let _ = durable_runs::update_status(
                &dir,
                &run_id,
                durable_runs::RunStatus::Interrupted,
                Some("Resume cancelled turn".to_string()),
                None,
            );
        }
        Err(e) => {
            let _ = durable_runs::update_status(
                &dir,
                &run_id,
                durable_runs::RunStatus::Failed,
                None,
                Some(e.clone()),
            );
        }
    }
    res
}

#[tauri::command]
fn durable_runs_dismiss(run_id: String) -> Result<durable_runs::DurableRun, String> {
    durable_runs::dismiss_run(&data_dir(), &run_id)
}

#[tauri::command]
fn durable_runs_delete(run_id: String) -> Result<bool, String> {
    durable_runs::delete_run(&data_dir(), &run_id)
}

#[tauri::command]
fn toggle_pet_mute(state: State<AppState>) -> bool {
    let prev = state.pet.muted.load(Ordering::SeqCst);
    let next = !prev;
    state.pet.muted.store(next, Ordering::SeqCst);
    next
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    ALLOW_EXIT.store(true, Ordering::SeqCst);
    app.exit(0);
}

fn main() {
    // Hard constraint: ZERO desktop GPU usage in WebView2
    std::env::set_var(
        "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
        "--disable-gpu",
    );

    let dir = data_dir();
    voice::load_voice_config(&dir);
    voice::load_audio_output_config(&dir);
    aec::load_audio_mode(&dir);
    let _ = durable_runs::recover_interrupted_runs(&dir);
    skills::ensure_starter_skills(&dir);
    let identity = identity::load_identity(&dir);
    handsfree::set_wake_word(&identity.wake_word);
    let llm = LlmRouter::new(dir.clone());
    let memory = memory::MemoryStore::new(dir.clone());
    let scheduler = scheduler::SchedulerStore::new(dir.clone());
    let sessions_store = sessions::SessionStore::load_or_init(dir.clone());
    let mut conv_store = ConversationStore::default();
    conv_store.sync_from_session_entries(&sessions_store.state_view().entries);
    let pet_settings = pet::load_pet_settings(&dir);
    let pet_state = PetState::default();
    pet_state.allow_all_monitors.store(
        pet_settings.pet_allow_all_monitors,
        Ordering::SeqCst,
    );
    pet_state.set_scale_atomic(pet_settings.pet_scale);
    let app_state = AppState {
        conversation: Mutex::new(conv_store),
        sessions: Mutex::new(sessions_store),
        llm,
        memory,
        scheduler,
        approvals: agent::ApprovalManager::default(),
        pet: pet_state,
    };

    tauri::Builder::default()
        .manage(app_state)
        .setup(|app| {
            handsfree::start_handsfree_service(app.handle().clone());
            scheduler::start_scheduler(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                match event {
                    WindowEvent::Resized(size) => {
                        let is_min = (size.width == 0 && size.height == 0)
                            || window.is_minimized().unwrap_or(false);
                        if is_min {
                            let app = window.app_handle();
                            let state = app.state::<AppState>();
                            if !state.pet.visible.load(Ordering::SeqCst) {
                                let _ = pet::minimize_to_pet(app, &state.pet);
                            }
                        }
                    }
                    WindowEvent::Focused(false) => {
                        if window.is_minimized().unwrap_or(false) {
                            let app = window.app_handle();
                            let state = app.state::<AppState>();
                            if !state.pet.visible.load(Ordering::SeqCst) {
                                let _ = pet::minimize_to_pet(app, &state.pet);
                            }
                        }
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let app = window.app_handle();
                        let state = app.state::<AppState>();
                        let _ = pet::minimize_to_pet(app, &state.pet);
                    }
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_connect_apps,
            ui_diag_log,
            get_sanitized_diagnostics,
            open_feedback_issue,
            get_connect_apps_status,
            list_microphones,
            set_microphone,
            start_recording,
            cancel_recording,
            get_mic_status,
            stop_and_transcribe,
            speak_native,
            stop_speaking,
            get_handsfree_status,
            set_handsfree_enabled,
            list_audio_outputs,
            get_audio_output_settings,
            set_audio_output_settings,
            test_audio_output,
            open_connect_app,
            set_active_provider,
            set_thinking_enabled,
            memory_list,
            memory_add,
            memory_delete,
            memory_search,
            skills_list,
            skills_get,
            skills_save,
            skills_delete,
            jobs_list,
            jobs_save,
            jobs_toggle,
            jobs_delete,
            jobs_run_now,
            approve_tool_call,
            screen_copilot,
            start_pet_drag,
            get_llm_status,
            set_llm_config,
            test_llm_provider,
            complete_setup,
            get_integrations,
            set_integrations,
            ha_check_status,
            ha_list_entities,
            ha_call_service,
            web_search,
            get_personality,
            set_personality,
            get_assistant_identity,
            set_assistant_identity,
            list_subagents,
            get_subagent,
            save_subagent,
            delete_subagent,
            chat_subagent,
            detect_local_backends,
            test_setup_connection,
            get_autostart,
            set_autostart,
            get_messages,
            clear_chat,
            send_chat,
            send_chat_stream,
            cancel_chat,
            probe_fleet,
            media_control,
            speak_tts,
            code_list_dir,
            code_read_file,
            code_write_file,
            code_patch_file,
            code_search,
            code_git_status,
            code_git_diff,
            code_git_log,
            code_run_command,
            minimize_to_pet,
            restore_from_pet,
            get_pet_bounds,
            set_pet_position,
            toggle_pet_stay,
            get_pet_allow_all_monitors,
            set_pet_allow_all_monitors,
            get_pet_scale,
            set_pet_scale,
            get_audio_mode,
            set_audio_mode,
            session_get_state,
            session_fork,
            session_switch_branch,
            session_rewind,
            session_compact,
            session_new,
            session_switch,
            extensions_list,
            extensions_save,
            extensions_toggle,
            extensions_delete,
            extensions_test,
            durable_runs_list,
            durable_runs_recoverable,
            durable_runs_resume,
            durable_runs_dismiss,
            durable_runs_delete,
            toggle_pet_mute,
            quit_app,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Barycenter")
        .run(|_app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                if !ALLOW_EXIT.load(Ordering::SeqCst) {
                    api.prevent_exit();
                }
            }
        });
}
