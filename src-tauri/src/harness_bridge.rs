use crate::agent::AgentApprovalRequestEvent;
use crate::project_memory::{
    format_project_detail, search_all_history, PlanStep, ProjectSaveInput,
    ProjectStatus,
};
use crate::tool_approvals::{self, ApprovalRule};
use crate::{data_dir, log_ui_diag, os_voice, speech, voice, AppState};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

pub const DEFAULT_BRIDGE_PORT: u16 = 17321;
pub const MIN_BRIDGE_PORT: u16 = 1024;
const MAX_REQUEST_BYTES: usize = 256 * 1024;
const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 60;
const MAX_APPROVAL_TIMEOUT_SECS: u64 = 300;
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const SERVER_NAME: &str = "barycenter";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessBridgeConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_port")]
    pub port: u16,
}

fn default_port() -> u16 {
    DEFAULT_BRIDGE_PORT
}

impl Default for HarnessBridgeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_BRIDGE_PORT,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HarnessBridgeStatus {
    pub enabled: bool,
    pub running: bool,
    pub bind_addr: String,
    pub port: u16,
    pub url: String,
    pub events_url: String,
    pub token_path: String,
    pub has_token: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessStatusEvent {
    pub status: String,
    pub label: String,
    pub harness: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessNotifyEvent {
    pub title: String,
    pub message: String,
    pub level: String,
    pub duration_sec: u64,
    pub harness: String,
    /// Optional event kind; "done" marks a finished task (laser show trigger).
    #[serde(default)]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalOutcome {
    pub approved: bool,
    pub timed_out: bool,
    pub auto_approved: bool,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait BridgeBackend: Send + Sync + 'static {
    fn data_dir(&self) -> PathBuf;
    fn memory_recall(&self, query: &str, limit: usize) -> Value;
    fn memory_remember(&self, category: &str, content: &str) -> Result<Value, String>;
    fn project_list(&self) -> Value;
    fn project_get(&self, slug_or_query: &str) -> Option<Value>;
    fn project_save(&self, input: ProjectSaveInput) -> Result<Value, String>;
    fn session_search(&self, query: &str, limit: usize) -> Value;
    fn speak(&self, text: String) -> BoxFuture<'_, Result<String, String>>;
    fn notify(&self, event: HarnessNotifyEvent);
    fn set_status(&self, event: HarnessStatusEvent);
    fn request_approval(
        &self,
        tool: String,
        summary: String,
        details: String,
        always_rule: Option<(ApprovalRule, String, String)>,
        timeout: Duration,
    ) -> BoxFuture<'_, ApprovalOutcome>;
}

pub struct TauriBridgeBackend {
    app: AppHandle,
    dir: PathBuf,
}

impl TauriBridgeBackend {
    pub fn new(app: AppHandle, dir: PathBuf) -> Self {
        Self { app, dir }
    }
}

impl BridgeBackend for TauriBridgeBackend {
    fn data_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn memory_recall(&self, query: &str, limit: usize) -> Value {
        let state = self.app.state::<AppState>();
        let entries = state.memory.recall(query, limit.clamp(1, 20));
        json!({ "count": entries.len(), "entries": entries })
    }

    fn memory_remember(&self, category: &str, content: &str) -> Result<Value, String> {
        let state = self.app.state::<AppState>();
        let entry = state.memory.remember(category, content)?;
        Ok(json!({ "saved": true, "entry": entry }))
    }

    fn project_list(&self) -> Value {
        let state = self.app.state::<AppState>();
        let items = state.projects.list();
        let summaries: Vec<Value> = items
            .iter()
            .map(|p| {
                json!({
                    "slug": p.slug,
                    "title": p.title,
                    "status": p.status.as_str(),
                    "goal": p.goal,
                    "next_step": p.next_step,
                    "updated_at": p.updated_at,
                })
            })
            .collect();
        json!({ "count": summaries.len(), "projects": summaries })
    }

    fn project_get(&self, slug_or_query: &str) -> Option<Value> {
        let state = self.app.state::<AppState>();
        state.projects.get(slug_or_query).map(|p| {
            let formatted = format_project_detail(&p);
            json!({ "project": p, "formatted": formatted })
        })
    }

    fn project_save(&self, input: ProjectSaveInput) -> Result<Value, String> {
        let state = self.app.state::<AppState>();
        let saved = state.projects.save(input)?;
        Ok(json!({ "saved": true, "project": saved }))
    }

    fn session_search(&self, query: &str, limit: usize) -> Value {
        let state = self.app.state::<AppState>();
        // search_all_history reads only normal sessions/*.jsonl, projects/*.json, and memory.json.
        // Hidden encrypted chats (hidden/) and off-the-record chats are never included.
        let hits = search_all_history(&self.dir, &state.memory, query, limit.clamp(1, 12));
        json!({ "count": hits.len(), "hits": hits })
    }

    fn speak(&self, text: String) -> BoxFuture<'_, Result<String, String>> {
        let app = self.app.clone();
        Box::pin(async move {
            let muted = app.state::<AppState>().pet.muted.load(Ordering::SeqCst);
            if muted {
                return Ok("muted".to_string());
            }
            let clean = speech::normalize_speech(&text);
            if clean.is_empty() {
                return Ok("empty".to_string());
            }
            let out_cfg = voice::get_audio_output_settings();
            match os_voice::speak_with_fallback(&clean).await? {
                Some(raw_wav) => {
                    let wav = voice::master_tts_wav(&raw_wav)
                        .map(|(w, _)| w)
                        .unwrap_or(raw_wav);
                    let dev_id = out_cfg.audio_output_id;
                    let vol = out_cfg.audio_output_volume;
                    let _ = tokio::task::spawn_blocking(move || {
                        voice::play_wav_with_output(wav, dev_id, Some(vol))
                    })
                    .await;
                    Ok("spoken".to_string())
                }
                None => Ok("spoken_os".to_string()),
            }
        })
    }

    fn notify(&self, event: HarnessNotifyEvent) {
        let done = event.kind == "done" || event.kind == "complete" || event.kind == "completed";
        let _ = self.app.emit("harness-notify", &event);
        if done {
            crate::laser_show::on_completion(&self.app, crate::laser_show::Completion::HarnessDone, "harness");
        }
    }

    fn set_status(&self, event: HarnessStatusEvent) {
        let _ = self.app.emit("harness-status", &event);
    }

    fn request_approval(
        &self,
        tool: String,
        summary: String,
        details: String,
        always_rule: Option<(ApprovalRule, String, String)>,
        timeout: Duration,
    ) -> BoxFuture<'_, ApprovalOutcome> {
        let app = self.app.clone();
        let dir = self.dir.clone();
        Box::pin(async move {
            let id = format!("harness-{}", uuid::Uuid::new_v4());
            let rx = {
                let state = app.state::<AppState>();
                let rx = state.approvals.register(id.clone());
                if let Some((ref rule, _, _)) = always_rule {
                    state.approvals.attach_rule(&id, &dir, rule.clone());
                }
                rx
            };
            let payload = AgentApprovalRequestEvent {
                id: id.clone(),
                tool,
                summary,
                details,
                always_label: always_rule.as_ref().map(|(_, l, _)| l.clone()),
                always_description: always_rule.as_ref().map(|(_, _, d)| d.clone()),
            };
            let _ = app.emit("agent-approval-request", &payload);
            let _ = app.emit(
                "harness-status",
                &HarnessStatusEvent {
                    status: "needs-attention".to_string(),
                    label: "Approval requested".to_string(),
                    harness: "bridge".to_string(),
                },
            );
            match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(approved)) => ApprovalOutcome {
                    approved,
                    timed_out: false,
                    auto_approved: false,
                },
                _ => {
                    app.state::<AppState>().approvals.remove(&id);
                    ApprovalOutcome {
                        approved: false,
                        timed_out: true,
                        auto_approved: false,
                    }
                }
            }
        })
    }
}

struct RunningBridge {
    shutdown_tx: Option<oneshot::Sender<()>>,
    bound_port: u16,
}

#[derive(Default)]
pub struct HarnessBridgeManager {
    running: Mutex<Option<RunningBridge>>,
    last_error: Mutex<Option<String>>,
}

impl HarnessBridgeManager {
    pub fn status(&self, dir: &Path) -> HarnessBridgeStatus {
        let cfg = load_config(dir);
        let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let (running, port) = match guard.as_ref() {
            Some(r) => (true, r.bound_port),
            None => (false, sanitize_port(cfg.port)),
        };
        let last_error = self
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        HarnessBridgeStatus {
            enabled: cfg.enabled,
            running,
            bind_addr: "127.0.0.1".to_string(),
            port,
            url: format!("http://127.0.0.1:{}/mcp", port),
            events_url: format!("http://127.0.0.1:{}/events", port),
            token_path: token_path(dir).to_string_lossy().to_string(),
            has_token: token_path(dir).exists(),
            last_error,
        }
    }

    pub fn stop(&self, dir: &Path) {
        let mut guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut r) = guard.take() {
            if let Some(tx) = r.shutdown_tx.take() {
                let _ = tx.send(());
            }
        }
        let _ = std::fs::remove_file(connection_info_path(dir));
        log_ui_diag("HARNESS_BRIDGE_STOPPED");
    }

    pub async fn start_if_enabled(
        &self,
        backend: Arc<dyn BridgeBackend>,
    ) -> Result<HarnessBridgeStatus, String> {
        let dir = backend.data_dir();
        let cfg = load_config(&dir);
        if !cfg.enabled {
            self.stop(&dir);
            return Ok(self.status(&dir));
        }
        self.start_with_port(backend, sanitize_port(cfg.port)).await
    }

    pub async fn start_with_port(
        &self,
        backend: Arc<dyn BridgeBackend>,
        port: u16,
    ) -> Result<HarnessBridgeStatus, String> {
        let dir = backend.data_dir();
        self.stop(&dir);
        let token = ensure_token(&dir)?;
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let listener = match TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                let msg = format!("Failed to bind 127.0.0.1:{}: {}", port, e);
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
                return Err(msg);
            }
        };
        let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = write_connection_info(&dir, bound_port);

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        {
            let mut guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(RunningBridge {
                shutdown_tx: Some(shutdown_tx),
                bound_port,
            });
        }

        log_ui_diag(&format!("HARNESS_BRIDGE_STARTED bind=127.0.0.1:{}", bound_port));

        let shared_token = Arc::new(token);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        break;
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, peer)) => {
                                if !peer.ip().is_loopback() {
                                    continue;
                                }
                                let be = Arc::clone(&backend);
                                let tok = Arc::clone(&shared_token);
                                tokio::spawn(async move {
                                    handle_connection(stream, be, tok).await;
                                });
                            }
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(self.status(&dir))
    }

    pub async fn apply_config(
        &self,
        backend: Arc<dyn BridgeBackend>,
        enabled: bool,
        port: Option<u16>,
    ) -> Result<HarnessBridgeStatus, String> {
        let dir = backend.data_dir();
        let mut cfg = load_config(&dir);
        cfg.enabled = enabled;
        if let Some(p) = port {
            cfg.port = sanitize_port(p);
        }
        save_config(&dir, &cfg)?;
        if cfg.enabled {
            self.start_with_port(backend, cfg.port).await
        } else {
            self.stop(&dir);
            Ok(self.status(&dir))
        }
    }

    pub async fn regenerate_token(
        &self,
        backend: Arc<dyn BridgeBackend>,
    ) -> Result<HarnessBridgeStatus, String> {
        let dir = backend.data_dir();
        let _ = write_new_token(&dir)?;
        let cfg = load_config(&dir);
        if cfg.enabled {
            self.start_with_port(backend, sanitize_port(cfg.port)).await
        } else {
            Ok(self.status(&dir))
        }
    }
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join("harness_bridge.json")
}

pub fn token_path(dir: &Path) -> PathBuf {
    dir.join("harness_bridge.token")
}

pub fn connection_info_path(dir: &Path) -> PathBuf {
    dir.join("harness_bridge.connection.json")
}

pub fn sanitize_port(port: u16) -> u16 {
    if port < MIN_BRIDGE_PORT {
        DEFAULT_BRIDGE_PORT
    } else {
        port
    }
}

pub fn load_config(dir: &Path) -> HarnessBridgeConfig {
    let path = config_path(dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HarnessBridgeConfig::default();
    };
    let mut cfg: HarnessBridgeConfig = serde_json::from_str(&raw).unwrap_or_default();
    cfg.port = sanitize_port(cfg.port);
    cfg
}

pub fn save_config(dir: &Path, cfg: &HarnessBridgeConfig) -> Result<(), String> {
    let _ = std::fs::create_dir_all(dir);
    let mut clean = cfg.clone();
    clean.port = sanitize_port(clean.port);
    let raw = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("Failed to serialize bridge config: {}", e))?;
    std::fs::write(config_path(dir), raw)
        .map_err(|e| format!("Failed to save bridge config: {}", e))
}

fn generate_random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

pub fn write_new_token(dir: &Path) -> Result<String, String> {
    let _ = std::fs::create_dir_all(dir);
    let token = generate_random_token();
    let path = token_path(dir);
    std::fs::write(&path, format!("{}\n", token))
        .map_err(|e| format!("Failed to write bridge token: {}", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(token)
}

pub fn ensure_token(dir: &Path) -> Result<String, String> {
    let path = token_path(dir);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let trimmed = raw.trim().to_string();
        if trimmed.len() >= 32 {
            return Ok(trimmed);
        }
    }
    write_new_token(dir)
}

pub fn read_token_if_enabled(dir: &Path) -> Result<String, String> {
    let cfg = load_config(dir);
    if !cfg.enabled {
        return Err("Harness bridge is disabled. Enable it in Settings first.".to_string());
    }
    ensure_token(dir)
}

fn write_connection_info(dir: &Path, port: u16) -> Result<(), String> {
    let info = json!({
        "bind": "127.0.0.1",
        "port": port,
        "mcp_url": format!("http://127.0.0.1:{}/mcp", port),
        "events_url": format!("http://127.0.0.1:{}/events", port),
        "token_file": token_path(dir).to_string_lossy().to_string(),
    });
    let raw = serde_json::to_string_pretty(&info)
        .map_err(|e| format!("Failed to serialize connection info: {}", e))?;
    std::fs::write(connection_info_path(dir), raw)
        .map_err(|e| format!("Failed to write connection info: {}", e))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return true;
    }
    let bare = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(bare, "127.0.0.1" | "localhost" | "::1")
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, (u16, &'static str)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut tmp))
            .await
            .map_err(|_| (408, "Request Timeout"))?
            .map_err(|_| (400, "Bad Request"))?;
        if n == 0 {
            return Err((400, "Bad Request"));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_REQUEST_BYTES + 16_384 {
            return Err((413, "Payload Too Large"));
        }
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };

    let header_str = std::str::from_utf8(&buf[..header_end]).map_err(|_| (400, "Bad Request"))?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().ok_or((400, "Bad Request"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or((400, "Bad Request"))?.to_string();
    let raw_target = parts.next().ok_or((400, "Bad Request"))?;
    let path = raw_target.split('?').next().unwrap_or("/").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_REQUEST_BYTES {
        return Err((413, "Payload Too Large"));
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut tmp))
            .await
            .map_err(|_| (408, "Request Timeout"))?
            .map_err(|_| (400, "Bad Request"))?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
        if body.len() > MAX_REQUEST_BYTES {
            return Err((413, "Payload Too Large"));
        }
    }
    body.truncate(content_length);

    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
}

async fn write_http_response(stream: &mut TcpStream, status: u16, reason: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        reason,
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    if !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.flush().await;
}

async fn handle_connection(
    mut stream: TcpStream,
    backend: Arc<dyn BridgeBackend>,
    expected_token: Arc<String>,
) {
    let req = match read_http_request(&mut stream).await {
        Ok(r) => r,
        Err((code, reason)) => {
            let body = json!({ "error": reason }).to_string();
            write_http_response(&mut stream, code, reason, body.as_bytes()).await;
            return;
        }
    };

    if let Some(host) = req.headers.get("host") {
        if !is_loopback_host(host) {
            let body = json!({ "error": "Forbidden host" }).to_string();
            write_http_response(&mut stream, 403, "Forbidden", body.as_bytes()).await;
            return;
        }
    }

    let provided_token = req
        .headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim)
        .unwrap_or("");

    if !constant_time_eq(provided_token.as_bytes(), expected_token.as_bytes()) {
        let body = json!({ "error": "Unauthorized" }).to_string();
        write_http_response(&mut stream, 401, "Unauthorized", body.as_bytes()).await;
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/health") => {
            let body = json!({
                "ok": true,
                "server": SERVER_NAME,
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": MCP_PROTOCOL_VERSION,
            })
            .to_string();
            write_http_response(&mut stream, 200, "OK", body.as_bytes()).await;
        }
        ("POST", "/mcp") => {
            let payload: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(_) => {
                    let err = json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": "Parse error" }
                    })
                    .to_string();
                    write_http_response(&mut stream, 400, "Bad Request", err.as_bytes()).await;
                    return;
                }
            };
            match handle_mcp_jsonrpc(backend.as_ref(), payload).await {
                Some(resp) => {
                    let body = resp.to_string();
                    write_http_response(&mut stream, 200, "OK", body.as_bytes()).await;
                }
                None => {
                    write_http_response(&mut stream, 202, "Accepted", b"").await;
                }
            }
        }
        ("GET", "/mcp") => {
            let body = json!({ "error": "Use POST /mcp with JSON-RPC 2.0" }).to_string();
            write_http_response(&mut stream, 405, "Method Not Allowed", body.as_bytes()).await;
        }
        ("POST", "/events") => {
            let payload: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(_) => {
                    let body = json!({ "error": "Invalid JSON body" }).to_string();
                    write_http_response(&mut stream, 400, "Bad Request", body.as_bytes()).await;
                    return;
                }
            };
            let resp = handle_harness_event(backend.as_ref(), payload).await;
            let body = resp.to_string();
            write_http_response(&mut stream, 200, "OK", body.as_bytes()).await;
        }
        _ => {
            let body = json!({ "error": "Not found" }).to_string();
            write_http_response(&mut stream, 404, "Not Found", body.as_bytes()).await;
        }
    }
}

pub fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "memory_recall",
            "description": "Search the companion's persistent user memory for saved preferences, facts, and notes. Read-only; excludes hidden chats.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query keywords" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 6 }
                },
                "required": ["query"]
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        },
        {
            "name": "memory_remember",
            "description": "Save a durable fact or preference to the companion's persistent memory. Follows the app's approval/auto-approve rules.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "category": { "type": "string", "description": "Category such as preference, project, fact, workflow", "default": "fact" },
                    "content": { "type": "string", "description": "Short factual note to remember" }
                },
                "required": ["content"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false }
        },
        {
            "name": "project_list",
            "description": "List active and saved project memory files (goals, status, next steps). Read-only.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        },
        {
            "name": "project_get",
            "description": "Read a project memory file by slug or search query. Read-only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug_or_query": { "type": "string", "description": "Project slug or title keywords" }
                },
                "required": ["slug_or_query"]
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        },
        {
            "name": "project_save",
            "description": "Create or update a project memory entry (goal, status, plan steps, milestones, next step). Follows the app's approval/auto-approve rules.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "title": { "type": "string" },
                    "goal": { "type": "string" },
                    "status": { "type": "string", "enum": ["active", "paused", "done"] },
                    "next_step": { "type": "string" },
                    "plan_steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string" },
                                "done": { "type": "boolean" }
                            },
                            "required": ["text"]
                        }
                    },
                    "completed_milestones": { "type": "array", "items": { "type": "string" } },
                    "key_refs": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["title"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false }
        },
        {
            "name": "session_search",
            "description": "Search normal past chat sessions, project notes, and memory. Read-only; hidden and off-the-record chats are excluded.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords to search for" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 12, "default": 6 }
                },
                "required": ["query"]
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        },
        {
            "name": "speak",
            "description": "Speak a short message aloud using the companion app's configured local TTS voice and audio output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Short text to speak aloud" }
                },
                "required": ["text"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false }
        },
        {
            "name": "notify",
            "description": "Show a status bubble or notification on the desktop companion and main window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short title or harness name" },
                    "message": { "type": "string", "description": "Short status or notification text" },
                    "level": { "type": "string", "enum": ["info", "success", "warning", "error"], "default": "info" },
                    "duration_sec": { "type": "integer", "minimum": 1, "maximum": 30, "default": 5 },
                    "harness": { "type": "string", "description": "Calling harness name (e.g. opencode, pi, codex)" }
                },
                "required": ["message"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false }
        },
        {
            "name": "set_status",
            "description": "Update the desktop companion's live state and animation (busy, idle, or needs-attention).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["busy", "idle", "needs-attention"] },
                    "label": { "type": "string", "description": "Short caption shown on the companion" },
                    "harness": { "type": "string", "description": "Calling harness name" }
                },
                "required": ["status"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false }
        },
        {
            "name": "request_approval",
            "description": "Pop up an Approve/Deny card in the companion app and wait for the user's decision or timeout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string", "description": "Tool or action name requesting approval" },
                    "summary": { "type": "string", "description": "Short one-line summary for the user" },
                    "details": { "type": "string", "description": "Optional extra details (command, path, diff summary)" },
                    "harness": { "type": "string", "description": "Calling harness name" },
                    "timeout_sec": { "type": "integer", "minimum": 5, "maximum": 300, "default": 60 }
                },
                "required": ["tool", "summary"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false }
        }
    ])
}

fn check_write_auto_approved(dir: &Path, tool_name: &str) -> bool {
    let Ok(store) = tool_approvals::load(dir) else {
        return false;
    };
    if store.auto_approve_all {
        return true;
    }
    let key = format!("harness:{}", tool_name);
    store.rules.iter().any(|r| r.tool == key || r.tool == tool_name)
}

async fn authorize_write(
    backend: &dyn BridgeBackend,
    tool_name: &str,
    summary: String,
    details: String,
) -> ApprovalOutcome {
    let dir = backend.data_dir();
    if check_write_auto_approved(&dir, tool_name) {
        return ApprovalOutcome {
            approved: true,
            timed_out: false,
            auto_approved: true,
        };
    }
    let rule = ApprovalRule {
        tool: format!("harness:{}", tool_name),
        scope: None,
    };
    let always_label = format!("Always allow harness {}", tool_name);
    let always_desc = format!(
        "Automatically approve {} calls from local coding harnesses.",
        tool_name
    );
    backend
        .request_approval(
            format!("harness:{}", tool_name),
            summary,
            details,
            Some((rule, always_label, always_desc)),
            Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS),
        )
        .await
}

fn tool_text_result(value: Value, is_error: bool) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        }],
        "isError": is_error
    })
}

pub async fn dispatch_tool(backend: &dyn BridgeBackend, name: &str, args: &Value) -> Value {
    match name {
        "memory_recall" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(6) as usize;
            if query.is_empty() {
                return tool_text_result(json!({ "error": "query is required" }), true);
            }
            tool_text_result(backend.memory_recall(query, limit), false)
        }
        "memory_remember" => {
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let category = args
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("fact")
                .trim();
            if content.is_empty() {
                return tool_text_result(json!({ "error": "content is required" }), true);
            }
            let outcome = authorize_write(
                backend,
                "memory_remember",
                format!("Harness wants to save memory ({})", category),
                content.chars().take(240).collect(),
            )
            .await;
            if !outcome.approved {
                return tool_text_result(
                    json!({
                        "saved": false,
                        "denied": true,
                        "timed_out": outcome.timed_out,
                    }),
                    true,
                );
            }
            match backend.memory_remember(category, content) {
                Ok(val) => tool_text_result(val, false),
                Err(e) => tool_text_result(json!({ "error": e }), true),
            }
        }
        "project_list" => tool_text_result(backend.project_list(), false),
        "project_get" => {
            let q = args
                .get("slug_or_query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if q.is_empty() {
                return tool_text_result(json!({ "error": "slug_or_query is required" }), true);
            }
            match backend.project_get(q) {
                Some(v) => tool_text_result(v, false),
                None => tool_text_result(json!({ "found": false, "query": q }), false),
            }
        }
        "project_save" => {
            let title = args.get("title").and_then(|v| v.as_str()).map(|s| s.to_string());
            let slug = args.get("slug").and_then(|v| v.as_str()).map(|s| s.to_string());
            if title.as_deref().unwrap_or("").trim().is_empty()
                && slug.as_deref().unwrap_or("").trim().is_empty()
            {
                return tool_text_result(json!({ "error": "title or slug is required" }), true);
            }
            let goal = args.get("goal").and_then(|v| v.as_str()).map(|s| s.to_string());
            let status = args
                .get("status")
                .and_then(|v| v.as_str())
                .map(ProjectStatus::parse);
            let next_step = args
                .get("next_step")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let plan_steps = args.get("plan_steps").and_then(|v| v.as_array()).map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let text = item.get("text").and_then(|t| t.as_str())?.trim().to_string();
                        if text.is_empty() {
                            return None;
                        }
                        let done = item.get("done").and_then(|d| d.as_bool()).unwrap_or(false);
                        Some(PlanStep { text, done })
                    })
                    .collect::<Vec<_>>()
            });
            let completed_milestones = args
                .get("completed_milestones")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect::<Vec<_>>()
                });
            let key_refs = args.get("key_refs").and_then(|v| v.as_array()).map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
            });

            let label = title
                .clone()
                .or_else(|| slug.clone())
                .unwrap_or_else(|| "project".to_string());
            let outcome = authorize_write(
                backend,
                "project_save",
                format!("Harness wants to update project memory: {}", label),
                goal.clone()
                    .or_else(|| next_step.clone())
                    .unwrap_or_else(|| label.clone()),
            )
            .await;
            if !outcome.approved {
                return tool_text_result(
                    json!({
                        "saved": false,
                        "denied": true,
                        "timed_out": outcome.timed_out,
                    }),
                    true,
                );
            }
            let input = ProjectSaveInput {
                slug,
                title,
                goal,
                status,
                plan_steps,
                completed_milestones,
                next_step,
                key_refs,
                session_id: Some("harness".to_string()),
            };
            match backend.project_save(input) {
                Ok(val) => tool_text_result(val, false),
                Err(e) => tool_text_result(json!({ "error": e }), true),
            }
        }
        "session_search" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(6) as usize;
            if query.is_empty() {
                return tool_text_result(json!({ "error": "query is required" }), true);
            }
            tool_text_result(backend.session_search(query, limit), false)
        }
        "speak" => {
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
            if text.is_empty() {
                return tool_text_result(json!({ "error": "text is required" }), true);
            }
            let clipped: String = text.chars().take(600).collect();
            match backend.speak(clipped).await {
                Ok(status) => tool_text_result(json!({ "ok": true, "status": status }), false),
                Err(e) => tool_text_result(json!({ "ok": false, "error": e }), true),
            }
        }
        "notify" => {
            let message = args
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if message.is_empty() {
                return tool_text_result(json!({ "error": "message is required" }), true);
            }
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Coding Harness")
                .trim()
                .chars()
                .take(80)
                .collect();
            let level = match args.get("level").and_then(|v| v.as_str()).unwrap_or("info") {
                "success" => "success",
                "warning" => "warning",
                "error" => "error",
                _ => "info",
            }
            .to_string();
            let duration_sec = args
                .get("duration_sec")
                .and_then(|v| v.as_u64())
                .unwrap_or(5)
                .clamp(1, 30);
            let harness = args
                .get("harness")
                .and_then(|v| v.as_str())
                .unwrap_or("harness")
                .trim()
                .chars()
                .take(40)
                .collect();
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
                .chars()
                .take(24)
                .collect::<String>();
            let kind = if kind.is_empty() && level == "success" && args.get("done").and_then(|v| v.as_bool()).unwrap_or(false) {
                "done".to_string()
            } else {
                kind
            };
            backend.notify(HarnessNotifyEvent {
                title,
                message: message.chars().take(240).collect(),
                level,
                duration_sec,
                harness,
                kind,
            });
            tool_text_result(json!({ "ok": true }), false)
        }
        "set_status" => {
            let raw_status = args
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("idle")
                .trim()
                .to_ascii_lowercase();
            let status = match raw_status.as_str() {
                "busy" | "working" | "running" => "busy",
                "needs-attention" | "attention" | "waiting" | "error" => "needs-attention",
                _ => "idle",
            }
            .to_string();
            let label = args
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .chars()
                .take(64)
                .collect();
            let harness = args
                .get("harness")
                .and_then(|v| v.as_str())
                .unwrap_or("harness")
                .trim()
                .chars()
                .take(40)
                .collect();
            backend.set_status(HarnessStatusEvent {
                status: status.clone(),
                label,
                harness,
            });
            tool_text_result(json!({ "ok": true, "status": status }), false)
        }
        "request_approval" => {
            let tool = args
                .get("tool")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if tool.is_empty() || summary.is_empty() {
                return tool_text_result(
                    json!({ "error": "tool and summary are required" }),
                    true,
                );
            }
            let details = args
                .get("details")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(1200)
                .collect();
            let harness = args
                .get("harness")
                .and_then(|v| v.as_str())
                .unwrap_or("harness")
                .trim();
            let timeout_sec = args
                .get("timeout_sec")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_APPROVAL_TIMEOUT_SECS)
                .clamp(5, MAX_APPROVAL_TIMEOUT_SECS);
            let outcome = backend
                .request_approval(
                    format!("{}:{}", harness, tool),
                    format!("[{}] {}", harness, summary),
                    details,
                    None,
                    Duration::from_secs(timeout_sec),
                )
                .await;
            tool_text_result(
                json!({
                    "approved": outcome.approved,
                    "timed_out": outcome.timed_out,
                }),
                false,
            )
        }
        _ => tool_text_result(json!({ "error": format!("Unknown tool: {}", name) }), true),
    }
}

pub async fn handle_mcp_jsonrpc(backend: &dyn BridgeBackend, req: Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    // JSON-RPC notifications have no id and expect 202 Accepted with no response body
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id_val = id.unwrap_or(Value::Null);

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "tools": mcp_tool_definitions()
            }
        })),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if name.is_empty() {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "error": { "code": -32602, "message": "Missing tool name" }
                }));
            }
            let result = dispatch_tool(backend, name, &args).await;
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": result
            }))
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": { "code": -32601, "message": format!("Method not found: {}", method) }
        })),
    }
}

async fn handle_harness_event(backend: &dyn BridgeBackend, payload: Value) -> Value {
    let harness = payload
        .get("harness")
        .and_then(|v| v.as_str())
        .unwrap_or("harness")
        .trim()
        .chars()
        .take(40)
        .collect::<String>();
    let event = payload
        .get("event")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let tool = payload
        .get("tool")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .chars()
        .take(64)
        .collect::<String>();
    let summary = payload
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .chars()
        .take(180)
        .collect::<String>();
    let message = payload
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .chars()
        .take(240)
        .collect::<String>();
    let speak = payload
        .get("speak")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    match event.as_str() {
        "session.start" | "session_start" => {
            backend.set_status(HarnessStatusEvent {
                status: "idle".to_string(),
                label: format!("{} connected", harness),
                harness: harness.clone(),
            });
            backend.notify(HarnessNotifyEvent {
                title: harness.clone(),
                message: if message.is_empty() {
                    "Session connected".to_string()
                } else {
                    message.clone()
                },
                level: "info".to_string(),
                duration_sec: 4,
                harness,
                kind: String::new(),
            });
        }
        "tool.start" | "tool_start" | "busy" => {
            let lbl = if !summary.is_empty() {
                summary.clone()
            } else if !tool.is_empty() {
                format!("Running {}", tool)
            } else {
                "Working…".to_string()
            };
            backend.set_status(HarnessStatusEvent {
                status: "busy".to_string(),
                label: lbl.chars().take(64).collect(),
                harness,
            });
        }
        "tool.end" | "tool_end" => {
            let lbl = if !summary.is_empty() {
                summary.clone()
            } else if !tool.is_empty() {
                format!("Finished {}", tool)
            } else {
                "Step done".to_string()
            };
            backend.set_status(HarnessStatusEvent {
                status: "busy".to_string(),
                label: lbl.chars().take(64).collect(),
                harness,
            });
        }
        "idle" | "session.idle" | "agent_settled" => {
            // A settled/idle harness means its task finished: completion notification.
            crate::laser_show::on_completion_global(crate::laser_show::Completion::HarnessDone, "harness-idle");
            backend.set_status(HarnessStatusEvent {
                status: "idle".to_string(),
                label: if summary.is_empty() {
                    "Ready".to_string()
                } else {
                    summary.chars().take(64).collect()
                },
                harness: harness.clone(),
            });
            if !message.is_empty() {
                backend.notify(HarnessNotifyEvent {
                    title: harness.clone(),
                    message: message.clone(),
                    level: "success".to_string(),
                    duration_sec: 5,
                    harness,
                    kind: "done".to_string(),
                });
            }
            if speak && !message.is_empty() {
                let _ = backend.speak(message).await;
            }
        }
        "error" | "session.error" => {
            let msg = if !message.is_empty() {
                message.clone()
            } else if !summary.is_empty() {
                summary.clone()
            } else {
                "Harness reported an error".to_string()
            };
            backend.set_status(HarnessStatusEvent {
                status: "needs-attention".to_string(),
                label: "Error".to_string(),
                harness: harness.clone(),
            });
            backend.notify(HarnessNotifyEvent {
                title: format!("{} error", harness),
                message: msg.clone(),
                level: "error".to_string(),
                duration_sec: 8,
                harness,
                kind: String::new(),
            });
            if speak {
                let _ = backend.speak(msg).await;
            }
        }
        "permission.ask" | "permission_ask" => {
            let wait = payload.get("wait").and_then(|v| v.as_bool()).unwrap_or(false);
            let sum = if !summary.is_empty() {
                summary.clone()
            } else if !tool.is_empty() {
                format!("Allow {}?", tool)
            } else {
                "Permission requested".to_string()
            };
            if wait {
                let timeout_sec = payload
                    .get("timeout_sec")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(DEFAULT_APPROVAL_TIMEOUT_SECS)
                    .clamp(5, MAX_APPROVAL_TIMEOUT_SECS);
                let outcome = backend
                    .request_approval(
                        format!("{}:{}", harness, if tool.is_empty() { "action" } else { &tool }),
                        format!("[{}] {}", harness, sum),
                        message,
                        None,
                        Duration::from_secs(timeout_sec),
                    )
                    .await;
                return json!({
                    "ok": true,
                    "approved": outcome.approved,
                    "timed_out": outcome.timed_out,
                });
            }
            backend.set_status(HarnessStatusEvent {
                status: "needs-attention".to_string(),
                label: "Needs approval".to_string(),
                harness: harness.clone(),
            });
            backend.notify(HarnessNotifyEvent {
                title: format!("{} needs approval", harness),
                message: sum.clone(),
                level: "warning".to_string(),
                duration_sec: 8,
                harness,
                kind: String::new(),
            });
            if speak {
                let _ = backend.speak(sum).await;
            }
        }
        _ => {
            return json!({ "ok": false, "error": format!("Unsupported event: {}", event) });
        }
    }

    json!({ "ok": true })
}

pub fn start_bridge_on_boot(app: AppHandle) {
    let dir = data_dir();
    let cfg = load_config(&dir);
    if !cfg.enabled {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let backend: Arc<dyn BridgeBackend> = Arc::new(TauriBridgeBackend::new(app.clone(), dir));
        let state = app.state::<AppState>();
        if let Err(e) = state.harness_bridge.start_if_enabled(backend).await {
            log_ui_diag(&format!("HARNESS_BRIDGE_BOOT_ERR {}", e));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryStore;
    use crate::privacy;
    use crate::project_memory::ProjectMemoryStore;
    use crate::sessions::SessionStore;
    use std::sync::atomic::AtomicBool;

    struct TestBackend {
        dir: PathBuf,
        memory: MemoryStore,
        projects: ProjectMemoryStore,
        approve_next: AtomicBool,
        statuses: Mutex<Vec<HarnessStatusEvent>>,
        notifications: Mutex<Vec<HarnessNotifyEvent>>,
        spoken: Mutex<Vec<String>>,
    }

    impl TestBackend {
        fn new(dir: PathBuf, approve_next: bool) -> Self {
            let memory = MemoryStore::new(dir.clone());
            let projects = ProjectMemoryStore::new(dir.clone());
            Self {
                dir,
                memory,
                projects,
                approve_next: AtomicBool::new(approve_next),
                statuses: Mutex::new(Vec::new()),
                notifications: Mutex::new(Vec::new()),
                spoken: Mutex::new(Vec::new()),
            }
        }
    }

    impl BridgeBackend for TestBackend {
        fn data_dir(&self) -> PathBuf {
            self.dir.clone()
        }
        fn memory_recall(&self, query: &str, limit: usize) -> Value {
            let entries = self.memory.recall(query, limit);
            json!({ "count": entries.len(), "entries": entries })
        }
        fn memory_remember(&self, category: &str, content: &str) -> Result<Value, String> {
            let entry = self.memory.remember(category, content)?;
            Ok(json!({ "saved": true, "entry": entry }))
        }
        fn project_list(&self) -> Value {
            let items = self.projects.list();
            json!({ "count": items.len(), "projects": items })
        }
        fn project_get(&self, slug_or_query: &str) -> Option<Value> {
            self.projects.get(slug_or_query).map(|p| json!({ "project": p }))
        }
        fn project_save(&self, input: ProjectSaveInput) -> Result<Value, String> {
            let saved = self.projects.save(input)?;
            Ok(json!({ "saved": true, "project": saved }))
        }
        fn session_search(&self, query: &str, limit: usize) -> Value {
            let hits = search_all_history(&self.dir, &self.memory, query, limit);
            json!({ "count": hits.len(), "hits": hits })
        }
        fn speak(&self, text: String) -> BoxFuture<'_, Result<String, String>> {
            self.spoken.lock().unwrap().push(text);
            Box::pin(async { Ok("spoken".to_string()) })
        }
        fn notify(&self, event: HarnessNotifyEvent) {
            self.notifications.lock().unwrap().push(event);
        }
        fn set_status(&self, event: HarnessStatusEvent) {
            self.statuses.lock().unwrap().push(event);
        }
        fn request_approval(
            &self,
            _tool: String,
            _summary: String,
            _details: String,
            _always_rule: Option<(ApprovalRule, String, String)>,
            _timeout: Duration,
        ) -> BoxFuture<'_, ApprovalOutcome> {
            let ok = self.approve_next.load(Ordering::SeqCst);
            Box::pin(async move {
                ApprovalOutcome {
                    approved: ok,
                    timed_out: false,
                    auto_approved: false,
                }
            })
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "barycenter-bridge-{}-{}",
            label,
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[tokio::test]
    async fn disabled_by_default_and_does_not_bind() {
        let dir = temp_dir("disabled");
        let mgr = HarnessBridgeManager::default();
        let backend = Arc::new(TestBackend::new(dir.clone(), true));
        let status = mgr.start_if_enabled(backend).await.unwrap();
        assert!(!status.enabled);
        assert!(!status.running);
        assert_eq!(status.bind_addr, "127.0.0.1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn enforces_bearer_token_and_loopback_host() {
        let dir = temp_dir("auth");
        let mgr = HarnessBridgeManager::default();
        let backend = Arc::new(TestBackend::new(dir.clone(), true));
        let status = mgr.start_with_port(backend, 0).await.unwrap();
        assert!(status.running);
        assert_eq!(status.bind_addr, "127.0.0.1");
        let token = ensure_token(&dir).unwrap();
        let client = reqwest::Client::new();

        // Missing token -> 401
        let r1 = client
            .get(format!("http://127.0.0.1:{}/health", status.port))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), 401);

        // Wrong token -> 401
        let r2 = client
            .get(format!("http://127.0.0.1:{}/health", status.port))
            .header("Authorization", "Bearer wrong-token")
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), 401);

        // Valid token -> 200
        let r3 = client
            .get(format!("http://127.0.0.1:{}/health", status.port))
            .header("Authorization", format!("Bearer {}", token))
            .send()
            .await
            .unwrap();
        assert_eq!(r3.status(), 200);

        // Non-loopback Host header -> 403
        assert!(!is_loopback_host("evil.example.com:17321"));
        assert!(is_loopback_host("127.0.0.1:17321"));
        assert!(is_loopback_host("localhost:17321"));

        mgr.stop(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mcp_initialize_list_and_dispatch_tools() {
        let dir = temp_dir("mcp");
        let mgr = HarnessBridgeManager::default();
        let backend = Arc::new(TestBackend::new(dir.clone(), true));
        let status = mgr.start_with_port(backend.clone(), 0).await.unwrap();
        let token = ensure_token(&dir).unwrap();
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{}/mcp", status.port);

        // initialize
        let init: Value = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], SERVER_NAME);

        // tools/list
        let list: Value = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 10);

        // memory_remember (approved) -> memory_recall
        let _ = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "memory_remember",
                    "arguments": { "category": "workflow", "content": "Prefer cargo clippy with -D warnings" }
                }
            }))
            .send()
            .await
            .unwrap();

        let rec: Value = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "memory_recall",
                    "arguments": { "query": "clippy", "limit": 5 }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let text = rec["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("clippy"));

        // project_save -> project_list -> project_get
        let _ = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "project_save",
                    "arguments": {
                        "title": "Bridge Test Project",
                        "goal": "Verify MCP project memory",
                        "next_step": "Ship adapters"
                    }
                }
            }))
            .send()
            .await
            .unwrap();

        let pget: Value = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "project_get",
                    "arguments": { "slug_or_query": "bridge-test-project" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(pget["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Verify MCP project memory"));

        // set_status, notify, speak, request_approval
        let _ = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "set_status",
                    "arguments": { "status": "busy", "label": "Running tests", "harness": "opencode" }
                }
            }))
            .send()
            .await
            .unwrap();
        let _ = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "notify",
                    "arguments": { "title": "OpenCode", "message": "Build succeeded", "level": "success" }
                }
            }))
            .send()
            .await
            .unwrap();
        let _ = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "speak",
                    "arguments": { "text": "Build finished" }
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(backend.statuses.lock().unwrap().len(), 1);
        assert_eq!(backend.notifications.lock().unwrap().len(), 1);
        assert_eq!(backend.spoken.lock().unwrap().len(), 1);

        mgr.stop(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn write_denied_when_not_approved_and_hidden_chats_excluded() {
        // Shares the process-wide hidden-chat lock state with the privacy/session tests.
        let _g = crate::privacy::TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("privacy");
        // Create a normal session and a hidden session
        let mut sessions = SessionStore::load_or_init(dir.clone());
        sessions
            .append_message("user", "Normal discussion about rust-bridge-public-token")
            .unwrap();
        privacy::set_pin(&dir, "1234").unwrap();
        privacy::unlock(&dir, "1234").unwrap();
        sessions.start_hidden().unwrap();
        sessions
            .append_message("user", "Secret hidden phrase zebra-quantum-9911")
            .unwrap();
        sessions.lock_hidden().unwrap();

        let backend = Arc::new(TestBackend::new(dir.clone(), false));

        // session_search must find normal session, NEVER hidden session
        let normal_res = dispatch_tool(
            backend.as_ref(),
            "session_search",
            &json!({ "query": "rust-bridge-public-token" }),
        )
        .await;
        assert!(normal_res["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("rust-bridge-public-token"));

        let hidden_res = dispatch_tool(
            backend.as_ref(),
            "session_search",
            &json!({ "query": "zebra-quantum-9911" }),
        )
        .await;
        assert!(!hidden_res["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("zebra-quantum-9911"));

        // Write tool denied when approve_next=false and no auto-approve rule
        let denied = dispatch_tool(
            backend.as_ref(),
            "memory_remember",
            &json!({ "content": "Should not be saved" }),
        )
        .await;
        assert_eq!(denied["isError"], true);
        assert!(backend.memory.recall("Should not be saved", 5).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
