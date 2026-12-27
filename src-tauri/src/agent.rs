use crate::coding_tools;
use crate::llm::LlmRouter;
use crate::memory::MemoryStore;
use crate::skills;
use crate::tools;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;
use uuid::Uuid;

pub const MAX_AGENT_STEPS: usize = 6;
const TOOL_OPEN: &str = "<tool_call>";
const TOOL_CLOSE: &str = "</tool_call>";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub name: String,
    #[serde(default)]
    pub args: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentToolStepEvent {
    pub id: String,
    pub tool: String,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentApprovalRequestEvent {
    pub id: String,
    pub tool: String,
    pub summary: String,
    pub details: String,
}

#[derive(Default)]
pub struct ApprovalManager {
    pending: Mutex<HashMap<String, oneshot::Sender<bool>>>,
}

impl ApprovalManager {
    pub fn register(&self, id: String) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        rx
    }

    pub fn resolve(&self, id: &str, approved: bool) -> bool {
        if let Some(tx) = self.pending.lock().unwrap().remove(id) {
            let _ = tx.send(approved);
            return true;
        }
        false
    }

    pub fn remove(&self, id: &str) {
        self.pending.lock().unwrap().remove(id);
    }
}

pub fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "run_shell" | "write_file" | "ha_call_service" | "launch_app" | "open_uri" | "focus_window" | "delete_extension"
    )
}

pub fn tool_system_prompt() -> String {
    let name = crate::identity::current_assistant_name();
    format!(
        r#"You are {name}, the coordinator. You are the only agent that owns the floating desktop pet, Hands-Free voice, and OS desktop controls.
You have native tools you can call when needed. For ordinary conversation that does not require live data, files, memory changes, or actions, answer directly in plain text without any tags.
When you DO need a tool, output ONLY one or more tool calls using this exact format:
<tool_call>{{"name":"tool_name","args":{{...}}}}</tool_call>
Available read-only tools (run automatically):
- web_search: {{"query": "..."}}
- memory_remember: {{"category": "preference|fact|project|system", "content": "..."}}
- memory_recall: {{"query": "..."}}
- memory_forget: {{"query": "id or phrase"}}
- load_skill: {{"name": "skill-name"}}
- read_file: {{"path": "...", "offset": 1, "limit": 120}}
- list_dir: {{"path": "...", "max_depth": 2}}
- search_files: {{"dir": "...", "pattern": "..."}}
- ha_status: {{}}
- ha_list_entities: {{"domain": "light|switch|climate|sensor (optional)", "filter": "optional substring"}}
- fleet_status: {{}}
- list_installed_apps: {{}}
- list_windows: {{}}
- delegate_to_subagent: {{"name": "Research", "task": "..."}}
- create_extension: {{"name": "Disk Check", "slug": "disk-check", "description": "Check free space", "kind": "command", "command": "df -h", "timeout_secs": 15}} (also supports kind "http_local" with "url" or "prompt_template" with "template"; hot-loads immediately)
- list_extensions: {{}}
- toggle_extension: {{"slug": "disk-check", "enabled": true}}
- list_durable_runs: {{}}
- checkpoint_run: {{"run_id": "run_...", "next_step": "...", "context_summary": "...", "status": "waiting"}}
- dismiss_durable_run: {{"run_id": "run_..."}}
Available action tools (pause and ask the user for Approve/Deny confirmation):
- run_shell: {{"command": "...", "cwd": "optional dir"}}
- write_file: {{"path": "...", "content": "..."}}
- ha_call_service: {{"domain": "...", "service": "...", "entity_id": "..."}}
- launch_app: {{"name": "discord|chrome|wow|..."}}
- open_uri: {{"uri": "https://...", "prefer_app": true}}
- focus_window: {{"title": "..."}}
- delete_extension: {{"slug": "disk-check"}}
After tool results arrive, synthesize a concise, helpful final answer without repeating raw JSON."#
    )
}

pub fn parse_tool_calls(text: &str) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(TOOL_OPEN) {
        let after_open = &rest[start + TOOL_OPEN.len()..];
        let Some(end) = after_open.find(TOOL_CLOSE) else {
            break;
        };
        let raw_inner = after_open[..end].trim();
        let cleaned = raw_inner
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim();
        if let Ok(tc) = serde_json::from_str::<ToolCall>(cleaned) {
            if !tc.name.trim().is_empty() {
                calls.push(tc);
            }
        }
        rest = &after_open[end + TOOL_CLOSE.len()..];
    }
    calls
}

pub fn strip_tool_calls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(TOOL_OPEN) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + TOOL_OPEN.len()..];
        if let Some(end) = after_open.find(TOOL_CLOSE) {
            rest = &after_open[end + TOOL_CLOSE.len()..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Filters streaming LLM deltas so normal text streams with zero delay,
/// while <tool_call>...</tool_call> blocks never leak to the chat UI or TTS.
pub struct StreamTagFilter {
    pending: String,
    in_tool: bool,
}

impl StreamTagFilter {
    pub fn new() -> Self {
        Self {
            pending: String::new(),
            in_tool: false,
        }
    }

    pub fn push(&mut self, delta: &str) -> String {
        self.pending.push_str(delta);
        let mut emit = String::new();
        loop {
            if self.in_tool {
                if let Some(idx) = self.pending.find(TOOL_CLOSE) {
                    self.pending.drain(..idx + TOOL_CLOSE.len());
                    self.in_tool = false;
                } else {
                    if self.pending.len() > TOOL_CLOSE.len() {
                        let keep = TOOL_CLOSE.len();
                        let drain_to = self.pending.len() - keep;
                        let safe_idx = self.pending.floor_char_boundary_compat(drain_to);
                        self.pending.drain(..safe_idx);
                    }
                    break;
                }
            } else if let Some(idx) = self.pending.find(TOOL_OPEN) {
                emit.push_str(&self.pending[..idx]);
                self.pending.drain(..idx + TOOL_OPEN.len());
                self.in_tool = true;
            } else if let Some(lt) = self.pending.rfind('<') {
                let tail = &self.pending[lt..];
                if TOOL_OPEN.starts_with(tail) {
                    if lt > 0 {
                        emit.push_str(&self.pending[..lt]);
                        self.pending.drain(..lt);
                    }
                    break;
                } else {
                    emit.push_str(&self.pending);
                    self.pending.clear();
                    break;
                }
            } else {
                emit.push_str(&self.pending);
                self.pending.clear();
                break;
            }
        }
        emit
    }

    pub fn finish(&mut self) -> String {
        if self.in_tool {
            self.pending.clear();
            return String::new();
        }
        std::mem::take(&mut self.pending)
    }
}

trait FloorCharBoundaryCompat {
    fn floor_char_boundary_compat(&self, idx: usize) -> usize;
}

impl FloorCharBoundaryCompat for String {
    fn floor_char_boundary_compat(&self, idx: usize) -> usize {
        let mut i = idx.min(self.len());
        while i > 0 && !self.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

fn summarize_tool_call(tc: &ToolCall) -> (String, String) {
    let args = &tc.args;
    match tc.name.as_str() {
        "web_search" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Web search: {}", q), format!("Query: {}", q))
        }
        "memory_remember" => {
            let c = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Remember: {}", c.chars().take(60).collect::<String>()), c.to_string())
        }
        "memory_recall" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Recall memory: {}", q), format!("Query: {}", q))
        }
        "memory_forget" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Forget memory: {}", q), format!("Target: {}", q))
        }
        "load_skill" => {
            let n = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Load skill: {}", n), format!("Skill: {}", n))
        }
        "read_file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Read file: {}", p), format!("Path: {}", p))
        }
        "list_dir" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            (format!("List dir: {}", p), format!("Path: {}", p))
        }
        "search_files" => {
            let pat = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            let dir = args.get("dir").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Search '{}' in {}", pat, dir), format!("Dir: {}\nPattern: {}", dir, pat))
        }
        "ha_status" => ("Check Home Assistant status".to_string(), "GET /api/".to_string()),
        "ha_list_entities" => {
            let dom = args.get("domain").and_then(|v| v.as_str()).unwrap_or("all");
            (format!("List HA entities ({})", dom), format!("Domain: {}", dom))
        }
        "fleet_status" => ("Probe local services".to_string(), "Probing configured services".to_string()),
        "list_installed_apps" => ("List installed apps".to_string(), "Scanning installed applications".to_string()),
        "list_windows" => ("List open windows".to_string(), "Enumerating visible windows".to_string()),
        "create_extension" => {
            let slug = args.get("slug").and_then(|v| v.as_str()).unwrap_or("extension");
            (format!("Create extension {}", slug), args.to_string())
        }
        "list_extensions" => ("List tool extensions".to_string(), String::new()),
        "toggle_extension" => {
            let slug = args.get("slug").and_then(|v| v.as_str()).unwrap_or("extension");
            (format!("Toggle extension {}", slug), args.to_string())
        }
        "delete_extension" => {
            let slug = args.get("slug").and_then(|v| v.as_str()).unwrap_or("extension");
            (format!("Delete extension {}", slug), args.to_string())
        }
        "list_durable_runs" => ("List durable runs".to_string(), String::new()),
        "checkpoint_run" => ("Checkpoint durable run".to_string(), args.to_string()),
        "dismiss_durable_run" => ("Dismiss durable run".to_string(), args.to_string()),
        n if n.starts_with("ext:") => (format!("Run extension {}", n.trim_start_matches("ext:")), args.to_string()),
        "delegate_to_subagent" => {
            let n = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Delegate to {}", n), format!("Sub-agent: {}", n))
        }
        "launch_app" => {
            let n = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Launch app: {}", n), format!("App: {}", n))
        }
        "open_uri" => {
            let u = args.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Open URI: {}", u), format!("URI: {}", u))
        }
        "focus_window" => {
            let t = args.get("title").and_then(|v| v.as_str()).unwrap_or("");
            (format!("Focus window: {}", t), format!("Title: {}", t))
        }
        "run_shell" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or("(default)");
            (
                format!("Run shell: {}", cmd.chars().take(60).collect::<String>()),
                format!("Command: {}\nWorking dir: {}", cmd, cwd),
            )
        }
        "write_file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            (
                format!("Write file: {}", p),
                format!("Path: {}\nBytes: {}\nPreview:\n{}", p, content.len(), content.chars().take(300).collect::<String>()),
            )
        }
        "ha_call_service" => {
            let d = args.get("domain").and_then(|v| v.as_str()).unwrap_or("");
            let s = args.get("service").and_then(|v| v.as_str()).unwrap_or("");
            let e = args.get("entity_id").and_then(|v| v.as_str()).unwrap_or("");
            (
                format!("Home Assistant: {}.{} -> {}", d, s, e),
                format!("Domain: {}\nService: {}\nEntity: {}", d, s, e),
            )
        }
        other => (format!("Tool: {}", other), args.to_string()),
    }
}

fn cap_output(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text
    } else {
        let mut s: String = text.chars().take(max_chars).collect();
        s.push_str("\n...[truncated]");
        s
    }
}

async fn execute_tool_inner(
    tc: &ToolCall,
    memory: &MemoryStore,
    data_dir: &Path,
    llm: Option<&LlmRouter>,
    allow_desktop: bool,
    allow_delegate: bool,
) -> Result<String, String> {
    let args = &tc.args;
    match tc.name.as_str() {
        "web_search" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'query'".to_string())?;
            let items = tools::web_search_ddg(q).await?;
            if items.is_empty() {
                return Ok("No search results found.".to_string());
            }
            let lines = items
                .iter()
                .take(5)
                .map(|it| format!("- {} ({}): {}", it.title, it.url, it.snippet))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(cap_output(lines, 3200))
        }
        "memory_remember" => {
            let cat = args.get("category").and_then(|v| v.as_str()).unwrap_or("fact");
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'content'".to_string())?;
            let entry = memory.remember(cat, content)?;
            Ok(format!("Saved memory [{}] (id: {}): {}", entry.category, entry.id, entry.content))
        }
        "memory_recall" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let hits = memory.recall(q, 8);
            if hits.is_empty() {
                return Ok("No matching memories found.".to_string());
            }
            let lines = hits
                .iter()
                .map(|m| format!("- [{}] (id: {}) {}", m.category, m.id, m.content))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(cap_output(lines, 2400))
        }
        "memory_forget" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'query'".to_string())?;
            let n = memory.forget(q)?;
            Ok(format!("Removed {} memory entry(ies).", n))
        }
        "load_skill" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'name'".to_string())?;
            let skill = skills::get_skill(data_dir, name)?;
            Ok(cap_output(
                format!("Skill: {}\nDescription: {}\n\n{}", skill.name, skill.description, skill.body),
                3500,
            ))
        }
        "read_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'path'".to_string())?
                .to_string();
            let offset = args.get("offset").and_then(|v| v.as_u64()).map(|n| n as usize);
            let limit = args.get("limit").and_then(|v| v.as_u64()).map(|n| (n as usize).min(200));
            let res = tokio::task::spawn_blocking(move || coding_tools::code_read_file(&path, offset, limit))
                .await
                .map_err(|e| e.to_string())??;
            Ok(cap_output(
                format!(
                    "File: {} (lines {}-{} of {})\n{}",
                    res.path,
                    res.start_line,
                    res.end_line,
                    res.total_lines,
                    res.content
                ),
                3800,
            ))
        }
        "list_dir" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'path'".to_string())?
                .to_string();
            let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).map(|n| (n as usize).min(3));
            let items = tokio::task::spawn_blocking(move || coding_tools::code_list_dir(&path, max_depth))
                .await
                .map_err(|e| e.to_string())??;
            let lines = items
                .iter()
                .take(80)
                .map(|i| format!("{}{}", i.path, if i.is_dir { "/" } else { "" }))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(cap_output(lines, 3200))
        }
        "search_files" => {
            let dir = args
                .get("dir")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'dir'".to_string())?
                .to_string();
            let pattern = args
                .get("pattern")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'pattern'".to_string())?
                .to_string();
            let hits = tokio::task::spawn_blocking(move || coding_tools::code_search(&dir, &pattern, Some(30)))
                .await
                .map_err(|e| e.to_string())??;
            if hits.is_empty() {
                return Ok("No matches found.".to_string());
            }
            let lines = hits
                .iter()
                .map(|h| format!("{}:{}: {}", h.file, h.line, h.text))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(cap_output(lines, 3400))
        }
        "ha_status" => {
            let st = tools::ha_check_status(data_dir).await;
            Ok(format!("Home Assistant reachable={} authenticated={} status={} detail={}", st.reachable, st.authenticated, st.status_code, st.status_text))
        }
        "ha_list_entities" => {
            let domain = args.get("domain").and_then(|v| v.as_str());
            let filter = args.get("filter").and_then(|v| v.as_str()).map(|s| s.to_lowercase());
            let entities = tools::ha_list_entities(data_dir, domain).await?;
            let lines = entities
                .into_iter()
                .filter(|e| {
                    if let Some(ref f) = filter {
                        e.entity_id.to_lowercase().contains(f) || e.friendly_name.to_lowercase().contains(f)
                    } else {
                        true
                    }
                })
                .take(40)
                .map(|e| format!("- {} ({}): {}", e.entity_id, e.friendly_name, e.state))
                .collect::<Vec<_>>()
                .join("\n");
            if lines.is_empty() {
                Ok("No matching Home Assistant entities found.".to_string())
            } else {
                Ok(cap_output(lines, 3200))
            }
        }
        "list_installed_apps" => {
            let apps = crate::desktop_control::list_installed_apps();
            if apps.is_empty() {
                return Ok("No installed apps were discovered.".to_string());
            }
            let lines = apps
                .iter()
                .take(80)
                .map(|a| format!("- {}", a.name))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(cap_output(lines, 2400))
        }
        "list_windows" => {
            let windows = crate::desktop_control::list_windows()?;
            if windows.is_empty() {
                return Ok("No visible windows found.".to_string());
            }
            let lines = windows
                .iter()
                .take(40)
                .map(|w| format!("- {} ({})", w.title, w.id))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(cap_output(lines, 2400))
        }
        "launch_app" => {
            if !allow_desktop {
                return Err("Desktop control is not enabled for this agent".to_string());
            }
            let name = args.get("name").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'name'".to_string())?;
            crate::desktop_control::launch_app(name)
        }
        "open_uri" => {
            if !allow_desktop {
                return Err("Desktop control is not enabled for this agent".to_string());
            }
            let uri = args.get("uri").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'uri'".to_string())?;
            let prefer_app = args.get("prefer_app").and_then(|v| v.as_bool()).unwrap_or(true);
            crate::desktop_control::open_uri(uri, prefer_app)
        }
        "focus_window" => {
            if !allow_desktop {
                return Err("Desktop control is not enabled for this agent".to_string());
            }
            let title = args.get("title").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'title'".to_string())?;
            crate::desktop_control::focus_window(title)
        }
        "delegate_to_subagent" => {
            if !allow_delegate {
                return Err("Only the coordinator can delegate to a sub-agent".to_string());
            }
            let llm = llm.ok_or_else(|| "No model router available for delegation".to_string())?;
            let name = args.get("name").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'name'".to_string())?;
            let task = args.get("task").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'task'".to_string())?;
            Box::pin(run_subagent_task(llm, data_dir, name, task)).await
        }
        "fleet_status" => {
            let nodes = tools::probe_fleet(data_dir.to_path_buf()).await;
            let lines = nodes
                .iter()
                .map(|n| format!(
                    "- {} ({}): {} {}",
                    n.name,
                    n.host,
                    if !n.configured { "NOT CONFIGURED" } else if n.online { "ONLINE" } else { "OFFLINE" },
                    n.detail
                ))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(cap_output(lines, 2400))
        }
        "run_shell" => {
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'command'".to_string())?
                .to_string();
            let cwd = args.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
            let out = tokio::task::spawn_blocking(move || {
                coding_tools::code_run_command(&command, cwd.as_deref(), Some(30))
            })
            .await
            .map_err(|e| e.to_string())??;
            Ok(cap_output(
                format!(
                    "exit_code={:?} timed_out={}\nstdout:\n{}\nstderr:\n{}",
                    out.exit_code, out.timed_out, out.stdout, out.stderr
                ),
                3600,
            ))
        }
        "write_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'path'".to_string())?
                .to_string();
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'content'".to_string())?
                .to_string();
            let bytes = tokio::task::spawn_blocking(move || coding_tools::code_write_file(&path, &content))
                .await
                .map_err(|e| e.to_string())??;
            Ok(format!("Wrote {} bytes cleanly.", bytes))
        }
        "ha_call_service" => {
            let domain = args
                .get("domain")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'domain'".to_string())?;
            let service = args
                .get("service")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'service'".to_string())?;
            let entity_id = args
                .get("entity_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'entity_id'".to_string())?;
            tools::ha_call_service(data_dir, domain, service, entity_id).await
        }
        "create_extension" => {
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let slug = args.get("slug").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let description = args.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let kind = match args.get("kind").and_then(|v| v.as_str()).unwrap_or("command") {
                "http_local" => crate::extensions::ExtensionKind::HttpLocal,
                "prompt_template" => crate::extensions::ExtensionKind::PromptTemplate,
                _ => crate::extensions::ExtensionKind::Command,
            };
            let parameters: Vec<crate::extensions::ExtensionParam> = args
                .get("parameters")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let input = crate::extensions::SaveExtensionInput {
                name,
                slug,
                description,
                enabled: args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true),
                kind,
                parameters,
                command: args.get("command").and_then(|v| v.as_str()).map(|s| s.to_string()),
                script: args.get("script").or_else(|| args.get("script_body")).and_then(|v| v.as_str()).map(|s| s.to_string()),
                script_ext: args.get("script_ext").and_then(|v| v.as_str()).map(|s| s.to_string()),
                url: args.get("url").and_then(|v| v.as_str()).map(|s| s.to_string()),
                method: args.get("method").and_then(|v| v.as_str()).map(|s| s.to_string()),
                template: args.get("template").and_then(|v| v.as_str()).map(|s| s.to_string()),
                timeout_secs: args.get("timeout_secs").and_then(|v| v.as_u64()).unwrap_or(crate::extensions::DEFAULT_TIMEOUT_SECS),
                author: crate::extensions::ExtensionAuthor::Barycenter,
            };
            let saved = crate::extensions::save_extension(data_dir, input)?;
            Ok(format!("Hot-loaded extension '{}' (ext:{}). Ready to call immediately.", saved.name, saved.slug))
        }
        "list_extensions" => {
            let exts = crate::extensions::list_extensions(data_dir);
            if exts.is_empty() {
                Ok("No tool extensions installed yet.".to_string())
            } else {
                let lines = exts
                    .iter()
                    .map(|e| format!("- ext:{} [{}] ({:?}): {}", e.slug, if e.enabled { "enabled" } else { "disabled" }, e.kind, e.description))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(cap_output(lines, 3200))
            }
        }
        "toggle_extension" => {
            let slug = args.get("slug").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'slug'".to_string())?;
            let enabled = args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let ext = crate::extensions::toggle_extension(data_dir, slug, enabled)?;
            Ok(format!("Extension '{}' is now {}.", ext.slug, if ext.enabled { "enabled" } else { "disabled" }))
        }
        "delete_extension" => {
            let slug = args.get("slug").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'slug'".to_string())?;
            let removed = crate::extensions::delete_extension(data_dir, slug)?;
            if removed {
                Ok(format!("Deleted extension '{}'.", slug))
            } else {
                Ok(format!("Extension '{}' did not exist.", slug))
            }
        }
        "list_durable_runs" => {
            let runs = crate::durable_runs::list_runs(data_dir);
            if runs.is_empty() {
                Ok("No durable runs recorded.".to_string())
            } else {
                let lines = runs
                    .iter()
                    .take(15)
                    .map(|r| format!("- {} [{:?}] ({} steps): {}", r.run_id, r.status, r.steps.len(), r.goal))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(cap_output(lines, 3200))
            }
        }
        "checkpoint_run" => {
            let run_id = args.get("run_id").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'run_id'".to_string())?;
            let status = match args.get("status").and_then(|v| v.as_str()).unwrap_or("waiting") {
                "running" => crate::durable_runs::RunStatus::Running,
                "completed" => crate::durable_runs::RunStatus::Completed,
                "failed" => crate::durable_runs::RunStatus::Failed,
                "interrupted" => crate::durable_runs::RunStatus::Interrupted,
                _ => crate::durable_runs::RunStatus::Waiting,
            };
            let next_step = args.get("next_step").and_then(|v| v.as_str()).map(|s| s.to_string());
            let note = args.get("context_summary").and_then(|v| v.as_str()).map(|s| s.to_string());
            let r = crate::durable_runs::update_status(data_dir, run_id, status, next_step, note)?;
            Ok(format!("Checkpointed {} as {:?}.", r.run_id, r.status))
        }
        "dismiss_durable_run" => {
            let run_id = args.get("run_id").and_then(|v| v.as_str()).ok_or_else(|| "Missing 'run_id'".to_string())?;
            let r = crate::durable_runs::dismiss_run(data_dir, run_id)?;
            Ok(format!("Dismissed durable run {}.", r.run_id))
        }
        other => {
            let slug = other.strip_prefix("ext:").unwrap_or(other);
            if crate::extensions::get_extension(data_dir, slug).is_ok() {
                crate::extensions::execute_extension(data_dir, other, args).await
            } else {
                Err(format!("Unknown tool: {}", other))
            }
        }
    }
}

async fn await_approval(
    approvals: &ApprovalManager,
    id: &str,
    rx: oneshot::Receiver<bool>,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    tokio::pin!(rx);
    loop {
        if cancel.load(Ordering::SeqCst) {
            approvals.remove(id);
            return Err("Cancelled by user".to_string());
        }
        if tokio::time::Instant::now() >= deadline {
            approvals.remove(id);
            return Ok(false);
        }
        tokio::select! {
            res = &mut rx => {
                return Ok(res.unwrap_or(false));
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(40)) => {}
        }
    }
}

pub struct AgentTurnOutcome {
    pub text: String,
    pub cancelled: bool,
    pub used_search: bool,
    pub steps: usize,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_agent_stream<F>(
    app: &AppHandle,
    llm: &LlmRouter,
    memory: &MemoryStore,
    approvals: &ApprovalManager,
    data_dir: &Path,
    mut messages: Vec<serde_json::Value>,
    cancel: &AtomicBool,
    mut on_visible_delta: F,
) -> Result<AgentTurnOutcome, String>
where
    F: FnMut(&str),
{
    let mut used_search = false;
    let mut steps = 0usize;
    let mut active_run_id: Option<String> = None;
    let run_goal: String = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        .and_then(|m| m.get("content").and_then(|c| c.as_str()))
        .unwrap_or("Multi-step agent run")
        .to_string();
    let base_system_prompt = messages.first().and_then(|m| {
        if m.get("role").and_then(|r| r.as_str()) == Some("system") {
            m.get("content").and_then(|c| c.as_str()).map(|s| s.to_string())
        } else {
            None
        }
    });

    for step in 0..=MAX_AGENT_STEPS {
        if let Some(ref base_sys) = base_system_prompt {
            let refreshed = if let Some(ext_block) = crate::extensions::prompt_block(data_dir) {
                format!("{}\n\n{}", base_sys, ext_block)
            } else {
                base_sys.clone()
            };
            if let Some(first) = messages.first_mut() {
                first["content"] = serde_json::Value::String(refreshed);
            }
        }
        if cancel.load(Ordering::SeqCst) {
            return Ok(AgentTurnOutcome {
                text: String::new(),
                cancelled: true,
                used_search,
                steps,
            });
        }

        let mut filter = StreamTagFilter::new();
        let outcome = llm
            .chat_stream(messages.clone(), cancel, |delta| {
                let vis = filter.push(delta);
                if !vis.is_empty() {
                    on_visible_delta(&vis);
                }
            })
            .await?;
        let tail = filter.finish();
        if !tail.is_empty() {
            on_visible_delta(&tail);
        }

        if outcome.cancelled {
            if let Some(ref rid) = active_run_id {
                let _ = crate::durable_runs::update_status(
                    data_dir,
                    rid,
                    crate::durable_runs::RunStatus::Interrupted,
                    Some("Resume interrupted turn".to_string()),
                    None,
                );
            }
            return Ok(AgentTurnOutcome {
                text: strip_tool_calls(&outcome.text),
                cancelled: true,
                used_search,
                steps,
            });
        }

        let calls = parse_tool_calls(&outcome.text);
        if calls.is_empty() || step == MAX_AGENT_STEPS {
            if let Some(ref rid) = active_run_id {
                let _ = crate::durable_runs::update_status(
                    data_dir,
                    rid,
                    crate::durable_runs::RunStatus::Completed,
                    None,
                    Some(cap_output(strip_tool_calls(&outcome.text), 600)),
                );
            }
            return Ok(AgentTurnOutcome {
                text: strip_tool_calls(&outcome.text),
                cancelled: false,
                used_search,
                steps,
            });
        }

        messages.push(serde_json::json!({
            "role": "assistant",
            "content": outcome.text
        }));

        let mut tool_results = Vec::new();
        for tc in calls {
            if cancel.load(Ordering::SeqCst) {
                return Ok(AgentTurnOutcome {
                    text: String::new(),
                    cancelled: true,
                    used_search,
                    steps,
                });
            }
            steps += 1;
            if active_run_id.is_none() {
                let prov = Some(llm.load_config().active_provider);
                if let Ok(run) = crate::durable_runs::start_run(data_dir, &run_goal, prov) {
                    active_run_id = Some(run.run_id);
                }
            }
            if tc.name == "web_search" {
                used_search = true;
            }
            let step_id = Uuid::new_v4().to_string();
            let (summary, details) = summarize_tool_call(&tc);

            if is_mutating_tool(&tc.name) {
                let _ = app.emit(
                    "agent-tool-step",
                    AgentToolStepEvent {
                        id: step_id.clone(),
                        tool: tc.name.clone(),
                        status: "awaiting_approval".to_string(),
                        summary: summary.clone(),
                    },
                );
                let rx = approvals.register(step_id.clone());
                let _ = app.emit(
                    "agent-approval-request",
                    AgentApprovalRequestEvent {
                        id: step_id.clone(),
                        tool: tc.name.clone(),
                        summary: summary.clone(),
                        details,
                    },
                );
                let approved = match await_approval(approvals, &step_id, rx, cancel).await {
                    Ok(v) => v,
                    Err(_) => {
                        return Ok(AgentTurnOutcome {
                            text: String::new(),
                            cancelled: true,
                            used_search,
                            steps,
                        });
                    }
                };
                if !approved {
                    let _ = app.emit(
                        "agent-tool-step",
                        AgentToolStepEvent {
                            id: step_id.clone(),
                            tool: tc.name.clone(),
                            status: "denied".to_string(),
                            summary: summary.clone(),
                        },
                    );
                    tool_results.push(format!(
                        "[Tool result: {}]\nUser denied permission to run this action.",
                        tc.name
                    ));
                    continue;
                }
            }

            let _ = app.emit(
                "agent-tool-step",
                AgentToolStepEvent {
                    id: step_id.clone(),
                    tool: tc.name.clone(),
                    status: "running".to_string(),
                    summary: summary.clone(),
                },
            );

            match execute_tool_inner(&tc, memory, data_dir, Some(llm), true, true).await {
                Ok(out) => {
                    let _ = app.emit(
                        "agent-tool-step",
                        AgentToolStepEvent {
                            id: step_id.clone(),
                            tool: tc.name.clone(),
                            status: "done".to_string(),
                            summary: summary.clone(),
                        },
                    );
                    if let Some(ref rid) = active_run_id {
                        let _ = crate::durable_runs::record_step(data_dir, rid, &tc.name, &summary, "done", None);
                    }
                    tool_results.push(format!("[Tool result: {}]\n{}", tc.name, out));
                }
                Err(err) => {
                    let _ = app.emit(
                        "agent-tool-step",
                        AgentToolStepEvent {
                            id: step_id.clone(),
                            tool: tc.name.clone(),
                            status: "error".to_string(),
                            summary: format!("{} — {}", summary, err),
                        },
                    );
                    if let Some(ref rid) = active_run_id {
                        let _ = crate::durable_runs::record_step(data_dir, rid, &tc.name, &format!("{} — {}", summary, err), "error", None);
                    }
                    tool_results.push(format!("[Tool error: {}]\n{}", tc.name, err));
                }
            }
        }

        messages.push(serde_json::json!({
            "role": "user",
            "content": tool_results.join("\n\n")
        }));
    }

    Ok(AgentTurnOutcome {
        text: "Reached maximum tool steps.".to_string(),
        cancelled: false,
        used_search,
        steps,
    })
}

pub async fn run_subagent_task(
    llm: &LlmRouter,
    data_dir: &Path,
    name: &str,
    task: &str,
) -> Result<String, String> {
    let mut profile = crate::subagents::find_subagent_by_name(data_dir, name)?;
    let coordinator = crate::identity::current_assistant_name();
    let mut sys = crate::subagents::subagent_system_prompt(&profile, &coordinator);
    sys.push_str("\n\nAvailable tools: web_search, memory_recall, memory_remember, load_skill, read_file, list_dir, search_files, ha_status, ha_list_entities, fleet_status");
    if profile.allow_desktop_control {
        sys.push_str(", list_installed_apps, list_windows, launch_app, open_uri, focus_window");
    }
    sys.push_str(".\nUse <tool_call>{\"name\":\"tool_name\",\"args\":{...}}</tool_call> only when needed.");
    if !profile.model_override.trim().is_empty() {
        sys.push_str("\nPreferred model override: ");
        sys.push_str(profile.model_override.trim());
    }

    let mut messages = vec![
        serde_json::json!({ "role": "system", "content": sys }),
        serde_json::json!({ "role": "user", "content": task }),
    ];
    for msg in profile.messages.iter().rev().take(8).collect::<Vec<_>>().into_iter().rev() {
        messages.insert(1, serde_json::json!({ "role": msg.role, "content": msg.content }));
    }

    let dummy_memory = MemoryStore::new(data_dir.join("subagents").join(format!("{}-scratch", profile.id)));
    let mut final_text = String::new();
    for step in 0..=4 {
        let reply = llm.chat(messages.clone()).await?;
        let calls = parse_tool_calls(&reply);
        if calls.is_empty() || step == 4 {
            final_text = strip_tool_calls(&reply);
            break;
        }
        messages.push(serde_json::json!({ "role": "assistant", "content": reply }));
        let mut results = Vec::new();
        for tc in calls {
            if !crate::subagents::subagent_tool_allowed(&tc.name, profile.allow_desktop_control) {
                results.push(format!("[Tool error: {}]\nThis tool is not available to the sub-agent.", tc.name));
                continue;
            }
            if is_mutating_tool(&tc.name) {
                results.push(format!(
                    "[Tool result: {}]\nSkipped: mutating desktop actions from a delegated sub-agent require the coordinator.",
                    tc.name
                ));
                continue;
            }
            match execute_tool_inner(&tc, &dummy_memory, data_dir, Some(llm), profile.allow_desktop_control, false).await {
                Ok(out) => {
                    if tc.name == "memory_remember" {
                        let content = tc.args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                        let _ = crate::subagents::remember_subagent(data_dir, &profile.id, content);
                    }
                    results.push(format!("[Tool result: {}]\n{}", tc.name, out));
                }
                Err(err) => results.push(format!("[Tool error: {}]\n{}", tc.name, err)),
            }
        }
        messages.push(serde_json::json!({ "role": "user", "content": results.join("\n\n") }));
    }

    let _ = crate::subagents::append_subagent_message(data_dir, &profile.id, "user", task);
    profile = crate::subagents::append_subagent_message(data_dir, &profile.id, "assistant", &final_text)?;
    let _ = profile;
    Ok(final_text)
}

/// Quiet, read-only background agent loop used by the native Tokio scheduler.
pub async fn run_background_agent(
    llm: &LlmRouter,
    memory: &MemoryStore,
    data_dir: &Path,
    prompt: &str,
) -> Result<String, String> {
    let mut sys = format!(
        "You are {} running a scheduled background job for the user. Be concise and factual. Only read-only tools are allowed in background mode.\n\n",
        crate::identity::current_assistant_name()
    );
    if let Some(mem) = memory.prompt_block(prompt, 6) {
        sys.push_str(&mem);
        sys.push_str("

");
    }
    if let Some(cat) = skills::catalog_prompt_block(data_dir) {
        sys.push_str(&cat);
        sys.push_str("

");
    }
    sys.push_str(&tool_system_prompt());

    let mut messages = vec![
        serde_json::json!({ "role": "system", "content": sys }),
        serde_json::json!({ "role": "user", "content": prompt }),
    ];

    for step in 0..=4 {
        let reply = llm.chat(messages.clone()).await?;
        let calls = parse_tool_calls(&reply);
        if calls.is_empty() || step == 4 {
            return Ok(strip_tool_calls(&reply));
        }
        messages.push(serde_json::json!({ "role": "assistant", "content": reply }));
        let mut results = Vec::new();
        for tc in calls {
            if is_mutating_tool(&tc.name) {
                results.push(format!(
                    "[Tool result: {}]\nSkipped: mutating tool is not permitted in background scheduled jobs.",
                    tc.name
                ));
                continue;
            }
            match execute_tool_inner(&tc, memory, data_dir, Some(llm), false, false).await {
                Ok(out) => results.push(format!("[Tool result: {}]\n{}", tc.name, out)),
                Err(err) => results.push(format!("[Tool error: {}]\n{}", tc.name, err)),
            }
        }
        messages.push(serde_json::json!({ "role": "user", "content": results.join("\n\n") }));
    }

    Ok("Background job reached step limit.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_strips_tool_calls() {
        let raw = r#"Checking now. <tool_call>{"name":"fleet_status","args":{}}</tool_call> <tool_call>{"name":"web_search","args":{"query":"Rust Tauri"}}</tool_call>"#;
        let calls = parse_tool_calls(raw);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "fleet_status");
        assert_eq!(calls[1].name, "web_search");
        assert_eq!(calls[1].args["query"], "Rust Tauri");
        assert_eq!(strip_tool_calls(raw), "Checking now.");
    }

    #[test]
    fn classifies_read_only_vs_mutating_tools() {
        assert!(!is_mutating_tool("web_search"));
        assert!(!is_mutating_tool("memory_remember"));
        assert!(!is_mutating_tool("read_file"));
        assert!(!is_mutating_tool("fleet_status"));
        assert!(!is_mutating_tool("list_installed_apps"));
        assert!(is_mutating_tool("launch_app"));
        assert!(is_mutating_tool("open_uri"));
        assert!(tool_system_prompt().contains("delegate_to_subagent"));
        assert!(is_mutating_tool("run_shell"));
        assert!(is_mutating_tool("write_file"));
        assert!(is_mutating_tool("ha_call_service"));
    }

    #[test]
    fn stream_tag_filter_streams_normal_text_and_hides_tool_calls() {
        let mut f = StreamTagFilter::new();
        assert_eq!(f.push("Hello "), "Hello ");
        assert_eq!(f.push("Barycenter! "), "Barycenter! ");
        assert_eq!(f.push("<tool_"), "");
        assert_eq!(f.push(r#"call>{"name":"fleet_status","args":{}}</tool_call>"#), "");
        assert_eq!(f.push("Done."), "Done.");
        assert_eq!(f.finish(), "");
    }

    #[tokio::test]
    async fn approval_manager_approve_deny_and_cancel() {
        let mgr = ApprovalManager::default();
        let cancel = AtomicBool::new(false);

        // Approve flow
        let rx1 = mgr.register("req-1".into());
        assert!(mgr.resolve("req-1", true));
        assert!(await_approval(&mgr, "req-1", rx1, &cancel).await.unwrap());

        // Deny flow
        let rx2 = mgr.register("req-2".into());
        assert!(mgr.resolve("req-2", false));
        assert!(!await_approval(&mgr, "req-2", rx2, &cancel).await.unwrap());

        // Cancel abort flow
        let rx3 = mgr.register("req-3".into());
        cancel.store(true, Ordering::SeqCst);
        assert!(await_approval(&mgr, "req-3", rx3, &cancel).await.is_err());
    }
}
