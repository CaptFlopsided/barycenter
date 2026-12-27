use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Hard storage & runtime caps for hot-loadable tool extensions.
pub const MAX_EXTENSIONS: usize = 64;
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
pub const MAX_SCRIPT_BYTES: usize = 32 * 1024;
pub const DEFAULT_TIMEOUT_SECS: u64 = 15;
pub const MAX_TIMEOUT_SECS: u64 = 60;
pub const MAX_OUTPUT_CHARS: usize = 4_000;

const RESERVED_SLUGS: &[&str] = &[
    "web_search",
    "ha_list_entities",
    "ha_call_service",
    "fleet_status",
    "screen_copilot",
    "media_control",
    "list_dir",
    "read_file",
    "search_files",
    "write_file",
    "patch_file",
    "run_shell",
    "memory_remember",
    "memory_search",
    "skills_list",
    "skills_read",
    "delegate_to_subagent",
    "desktop_screenshot",
    "desktop_click",
    "desktop_type",
    "desktop_hotkey",
    "desktop_open_app",
    "create_extension",
    "list_extensions",
    "toggle_extension",
    "delete_extension",
    "list_durable_runs",
    "checkpoint_run",
    "resume_durable_run",
    "dismiss_durable_run",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    #[default]
    Command,
    HttpLocal,
    PromptTemplate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionAuthor {
    #[default]
    User,
    Barycenter,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionParam {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExtension {
    pub name: String,
    pub slug: String,
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub kind: ExtensionKind,
    #[serde(default)]
    pub parameters: Vec<ExtensionParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_ext: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "now_iso")]
    pub created_at: String,
    #[serde(default)]
    pub author: ExtensionAuthor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveExtensionInput {
    pub name: String,
    pub slug: String,
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub kind: ExtensionKind,
    #[serde(default)]
    pub parameters: Vec<ExtensionParam>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub script_ext: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub author: ExtensionAuthor,
}

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub fn extensions_dir(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join("extensions");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn scripts_dir(data_dir: &Path) -> PathBuf {
    let dir = extensions_dir(data_dir).join("scripts");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Strict slug validation preventing path traversal, reserved name collisions, or weird characters.
pub fn validate_slug(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.len() < 2 || s.len() > 48 {
        return Err("Extension slug must be 2..=48 characters (lowercase letters, digits, _, -).".to_string());
    }
    if s.contains("..") || s.contains('/') || s.contains('\\') {
        return Err("Extension slug cannot contain path separators or '..'.".to_string());
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return Err("Extension slug must start with a lowercase ASCII letter.".to_string());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err("Extension slug may only contain lowercase ASCII letters, digits, '_' or '-'.".to_string());
    }
    if RESERVED_SLUGS.contains(&s) {
        return Err(format!("Extension slug '{}' is reserved for a built-in tool.", s));
    }
    Ok(s.to_string())
}

fn validate_script_ext(raw: &str) -> Result<String, String> {
    let cleaned = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    match cleaned.as_str() {
        "ps1" | "bat" | "cmd" | "py" | "js" | "sh" => Ok(cleaned),
        _ => Err(format!(
            "Unsupported script extension '.{}'. Allowed: ps1, bat, cmd, py, js, sh.",
            cleaned
        )),
    }
}

pub fn is_allowed_local_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    h == "localhost"
        || h == "127.0.0.1"
        || h == "::1"
        || h.starts_with("100.")
        || h.starts_with("192.168.")
        || h.starts_with("10.")
        || h.ends_with(".local")
}

fn manifest_path(data_dir: &Path, slug: &str) -> Result<PathBuf, String> {
    let valid = validate_slug(slug)?;
    Ok(extensions_dir(data_dir).join(format!("{}.json", valid)))
}

fn script_path(data_dir: &Path, slug: &str, ext: &str) -> Result<PathBuf, String> {
    let valid_slug = validate_slug(slug)?;
    let valid_ext = validate_script_ext(ext)?;
    Ok(scripts_dir(data_dir).join(format!("{}.{}", valid_slug, valid_ext)))
}

pub fn list_extensions(data_dir: &Path) -> Vec<ToolExtension> {
    let dir = extensions_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(ext) = serde_json::from_str::<ToolExtension>(&raw) {
                out.push(ext);
            }
        }
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    out
}

pub fn get_extension(data_dir: &Path, slug: &str) -> Result<ToolExtension, String> {
    let path = manifest_path(data_dir, slug)?;
    let raw = std::fs::read_to_string(&path)
        .map_err(|_| format!("Extension '{}' not found.", slug))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid extension manifest: {}", e))
}

pub fn save_extension(data_dir: &Path, input: SaveExtensionInput) -> Result<ToolExtension, String> {
    let slug = validate_slug(&input.slug)?;
    let existing = list_extensions(data_dir);
    let is_update = existing.iter().any(|e| e.slug == slug);
    if !is_update && existing.len() >= MAX_EXTENSIONS {
        return Err(format!(
            "Extension limit reached ({} max). Delete an unused extension first.",
            MAX_EXTENSIONS
        ));
    }

    let name = truncate_chars(input.name.trim(), 80);
    if name.is_empty() {
        return Err("Extension name cannot be empty.".to_string());
    }
    let description = truncate_chars(input.description.trim(), 280);
    if description.is_empty() {
        return Err("Extension description cannot be empty.".to_string());
    }

    match input.kind {
        ExtensionKind::Command => {
            let has_cmd = input.command.as_deref().is_some_and(|c| !c.trim().is_empty());
            let has_script = input.script.as_deref().is_some_and(|s| !s.trim().is_empty());
            if !has_cmd && !has_script {
                return Err("Command extension requires either 'command' or 'script'.".to_string());
            }
        }
        ExtensionKind::HttpLocal => {
            let url = input
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .ok_or_else(|| "http_local extension requires 'url'.".to_string())?;
            if !is_allowed_local_url(url) {
                return Err("http_local extension URL must target localhost, 127.0.0.1, LAN (192.168.*/10.*), or Tailscale (100.*).".to_string());
            }
        }
        ExtensionKind::PromptTemplate => {
            if input
                .template
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                return Err("prompt_template extension requires 'template'.".to_string());
            }
        }
    }

    // Optional companion script saved safely under extensions/scripts/<slug>.<ext>
    let mut saved_script_ext: Option<String> = None;
    if let Some(ref script_body) = input.script {
        if !script_body.trim().is_empty() {
            if script_body.len() > MAX_SCRIPT_BYTES {
                return Err(format!(
                    "Extension script exceeds {} byte cap.",
                    MAX_SCRIPT_BYTES
                ));
            }
            let ext = validate_script_ext(input.script_ext.as_deref().unwrap_or("ps1"))?;
            let sp = script_path(data_dir, &slug, &ext)?;
            std::fs::write(&sp, script_body).map_err(|e| e.to_string())?;
            saved_script_ext = Some(ext);
        }
    }

    let created_at = existing
        .iter()
        .find(|e| e.slug == slug)
        .map(|e| e.created_at.clone())
        .unwrap_or_else(now_iso);

    let ext = ToolExtension {
        name,
        slug: slug.clone(),
        description,
        enabled: input.enabled,
        kind: input.kind,
        parameters: input.parameters.into_iter().take(12).collect(),
        command: input.command.map(|s| truncate_chars(s.trim(), 2000)),
        script: input.script.map(|s| truncate_chars(&s, MAX_SCRIPT_BYTES)),
        script_ext: saved_script_ext.or(input.script_ext),
        url: input.url.map(|s| truncate_chars(s.trim(), 512)),
        method: input.method.map(|m| m.trim().to_ascii_uppercase()),
        template: input.template.map(|s| truncate_chars(&s, 4000)),
        timeout_secs: input.timeout_secs.clamp(1, MAX_TIMEOUT_SECS),
        created_at,
        author: input.author,
    };

    let json = serde_json::to_string_pretty(&ext).map_err(|e| e.to_string())?;
    if json.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "Extension manifest exceeds {} byte cap.",
            MAX_MANIFEST_BYTES
        ));
    }
    let path = manifest_path(data_dir, &slug)?;
    std::fs::write(path, json).map_err(|e| e.to_string())?;
    Ok(ext)
}

pub fn toggle_extension(data_dir: &Path, slug: &str, enabled: bool) -> Result<ToolExtension, String> {
    let mut ext = get_extension(data_dir, slug)?;
    ext.enabled = enabled;
    let json = serde_json::to_string_pretty(&ext).map_err(|e| e.to_string())?;
    std::fs::write(manifest_path(data_dir, &ext.slug)?, json).map_err(|e| e.to_string())?;
    Ok(ext)
}

pub fn delete_extension(data_dir: &Path, slug: &str) -> Result<bool, String> {
    let valid = validate_slug(slug)?;
    let path = extensions_dir(data_dir).join(format!("{}.json", valid));
    let existed = path.exists();
    if existed {
        let _ = std::fs::remove_file(&path);
    }
    // Remove any companion script files for this slug
    for ext in ["ps1", "bat", "cmd", "py", "js", "sh"] {
        let sp = scripts_dir(data_dir).join(format!("{}.{}", valid, ext));
        if sp.exists() {
            let _ = std::fs::remove_file(sp);
        }
    }
    Ok(existed)
}

/// Build the dynamic hot-loaded system prompt block for all enabled extensions.
pub fn prompt_block(data_dir: &Path) -> Option<String> {
    let enabled: Vec<ToolExtension> = list_extensions(data_dir)
        .into_iter()
        .filter(|e| e.enabled)
        .collect();
    if enabled.is_empty() {
        return None;
    }
    let mut out = String::from(
        r#"HOT-LOADED TOOL EXTENSIONS (callable via <tool_call>{"name":"ext:<slug>","args":{...}}</tool_call>):"#,
    );
    for ext in enabled {
        let params = if ext.parameters.is_empty() {
            "{}".to_string()
        } else {
            let fields: Vec<String> = ext
                .parameters
                .iter()
                .map(|p| format!("\"{}\": \"{}\"", p.name, p.description))
                .collect();
            format!("{{{}}}", fields.join(", "))
        };
        out.push('\n');
        out.push_str(&format!(
            "- ext:{} ({:?}): {} | args: {}",
            ext.slug, ext.kind, ext.description, params
        ));
    }
    Some(out)
}

fn collect_arg_strings(ext: &ToolExtension, args: &serde_json::Value) -> Result<HashMap<String, String>, String> {
    let mut map = HashMap::new();
    if let Some(obj) = args.as_object() {
        for (k, v) in obj {
            let val = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Null => String::new(),
                other => other.to_string(),
            };
            map.insert(k.clone(), val);
        }
    }
    for p in &ext.parameters {
        if !map.contains_key(&p.name) {
            if let Some(ref def) = p.default {
                map.insert(p.name.clone(), def.clone());
            } else if p.required {
                return Err(format!("Missing required parameter '{}' for extension '{}'.", p.name, ext.slug));
            }
        }
    }
    Ok(map)
}

fn render_template(raw: &str, params: &HashMap<String, String>) -> String {
    let mut out = raw.to_string();
    for (k, v) in params {
        out = out.replace(&format!("{{{{{}}}}}", k), v);
    }
    out
}

/// Execute an enabled extension by slug (with or without leading "ext:").
pub async fn execute_extension(
    data_dir: &Path,
    raw_slug: &str,
    args: &serde_json::Value,
) -> Result<String, String> {
    let slug = raw_slug.trim().strip_prefix("ext:").unwrap_or(raw_slug.trim());
    let ext = get_extension(data_dir, slug)?;
    if !ext.enabled {
        return Err(format!("Extension '{}' is disabled.", ext.slug));
    }
    let params = collect_arg_strings(&ext, args)?;
    let timeout = Duration::from_secs(ext.timeout_secs.clamp(1, MAX_TIMEOUT_SECS));

    match ext.kind {
        ExtensionKind::PromptTemplate => {
            let tpl = ext
                .template
                .as_deref()
                .ok_or_else(|| "Extension has no template.".to_string())?;
            Ok(truncate_chars(&render_template(tpl, &params), MAX_OUTPUT_CHARS))
        }
        ExtensionKind::HttpLocal => {
            let raw_url = ext
                .url
                .as_deref()
                .ok_or_else(|| "Extension has no URL.".to_string())?;
            let rendered_url = render_template(raw_url, &params);
            if !is_allowed_local_url(&rendered_url) {
                return Err("Blocked non-local URL in http_local extension.".to_string());
            }
            let client = reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .map_err(|e| e.to_string())?;
            let method = ext.method.as_deref().unwrap_or("GET");
            let req = if method == "POST" {
                client.post(&rendered_url).json(args)
            } else {
                client.get(&rendered_url)
            };
            let resp = req.send().await.map_err(|e| format!("HTTP error: {}", e))?;
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            Ok(truncate_chars(
                &format!("HTTP {}\n{}", status.as_u16(), body),
                MAX_OUTPUT_CHARS,
            ))
        }
        ExtensionKind::Command => {
            let mut cmd = if let Some(ref script_ext) = ext.script_ext {
                let sp = script_path(data_dir, &ext.slug, script_ext)?;
                if !sp.exists() {
                    return Err(format!("Companion script missing for '{}'.", ext.slug));
                }
                match script_ext.as_str() {
                    "ps1" => {
                        let mut c = tokio::process::Command::new("powershell");
                        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                            .arg(&sp);
                        c
                    }
                    "py" => {
                        #[cfg(windows)]
                        let mut c = tokio::process::Command::new("python");
                        #[cfg(not(windows))]
                        let mut c = tokio::process::Command::new("python3");
                        c.arg(&sp);
                        c
                    }
                    "js" => {
                        let mut c = tokio::process::Command::new("node");
                        c.arg(&sp);
                        c
                    }
                    _ => {
                        #[cfg(windows)]
                        let c = {
                            let mut c = tokio::process::Command::new("cmd");
                            c.arg("/C").arg(&sp);
                            c
                        };
                        #[cfg(not(windows))]
                        let c = {
                            let mut c = tokio::process::Command::new("sh");
                            c.arg(&sp);
                            c
                        };
                        c
                    }
                }
            } else {
                let raw_cmd = ext
                    .command
                    .as_deref()
                    .ok_or_else(|| "Extension has no command.".to_string())?;
                let rendered = render_template(raw_cmd, &params);
                #[cfg(windows)]
                {
                    let mut c = tokio::process::Command::new("powershell");
                    c.args(["-NoProfile", "-Command", &rendered]);
                    c
                }
                #[cfg(not(windows))]
                {
                    let mut c = tokio::process::Command::new("sh");
                    c.args(["-c", &rendered]);
                    c
                }
            };

            // Pass parameters safely via BARYCENTER_ARG_* env vars; never inject secrets.json.
            for (k, v) in &params {
                let key_clean: String = k
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect::<String>()
                    .to_ascii_uppercase();
                if !key_clean.is_empty() {
                    cmd.env(format!("BARYCENTER_ARG_{}", key_clean), v);
                }
            }
            cmd.kill_on_drop(true);
            #[cfg(windows)]
            {
                cmd.creation_flags(CREATE_NO_WINDOW);
            }

            let output = tokio::time::timeout(timeout, cmd.output())
                .await
                .map_err(|_| {
                    format!(
                        "Extension '{}' timed out after {}s.",
                        ext.slug,
                        timeout.as_secs()
                    )
                })?
                .map_err(|e| format!("Failed to spawn extension '{}': {}", ext.slug, e))?;

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let combined = if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else if stdout.trim().is_empty() {
                format!("STDERR: {}", stderr.trim())
            } else {
                format!("{}\nSTDERR: {}", stdout.trim(), stderr.trim())
            };
            let exit_code = output.status.code().unwrap_or(-1);
            if output.status.success() {
                Ok(truncate_chars(&combined, MAX_OUTPUT_CHARS))
            } else {
                Err(truncate_chars(
                    &format!("Exit {}: {}", exit_code, combined),
                    MAX_OUTPUT_CHARS,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter_ext_test_{}_{}", tag, Uuid::new_v4().simple()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn slug_validation_rejects_traversal_and_reserved() {
        assert!(validate_slug("disk-check").is_ok());
        assert!(validate_slug("ping_local2").is_ok());
        assert!(validate_slug("../evil").is_err());
        assert!(validate_slug("a/b").is_err());
        assert!(validate_slug("a\\b").is_err());
        assert!(validate_slug("Upper").is_err());
        assert!(validate_slug("9start").is_err());
        assert!(validate_slug("run_shell").is_err());
        assert!(validate_slug("create_extension").is_err());
    }

    #[test]
    fn crud_toggle_and_hot_reload_prompt_block() {
        let dir = temp_dir("crud");
        assert!(prompt_block(&dir).is_none());

        let saved = save_extension(
            &dir,
            SaveExtensionInput {
                name: "Greeting Template".into(),
                slug: "greet-cap".into(),
                description: "Formats a captain greeting".into(),
                enabled: true,
                kind: ExtensionKind::PromptTemplate,
                parameters: vec![ExtensionParam {
                    name: "target".into(),
                    description: "Who to greet".into(),
                    required: true,
                    default: None,
                }],
                command: None,
                script: None,
                script_ext: None,
                url: None,
                method: None,
                template: Some("Ahoy, {{target}}!".into()),
                timeout_secs: 10,
                author: ExtensionAuthor::Barycenter,
            },
        )
        .unwrap();
        assert_eq!(saved.slug, "greet-cap");
        assert!(prompt_block(&dir).unwrap().contains("ext:greet-cap"));

        toggle_extension(&dir, "greet-cap", false).unwrap();
        assert!(prompt_block(&dir).is_none());

        assert!(delete_extension(&dir, "greet-cap").unwrap());
        assert!(list_extensions(&dir).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn executes_prompt_template_command_cap_and_timeout() {
        let dir = temp_dir("exec");

        // 1. PromptTemplate execution
        save_extension(
            &dir,
            SaveExtensionInput {
                name: "Echo Tpl".into(),
                slug: "echo-tpl".into(),
                description: "Test template".into(),
                enabled: true,
                kind: ExtensionKind::PromptTemplate,
                parameters: vec![],
                command: None,
                script: None,
                script_ext: None,
                url: None,
                method: None,
                template: Some("Value={{x}}".into()),
                timeout_secs: 5,
                author: ExtensionAuthor::User,
            },
        )
        .unwrap();
        let out = execute_extension(&dir, "ext:echo-tpl", &serde_json::json!({"x": "42"}))
            .await
            .unwrap();
        assert_eq!(out, "Value=42");

        // 2. Command execution with output cap
        save_extension(
            &dir,
            SaveExtensionInput {
                name: "Big Out".into(),
                slug: "big-out".into(),
                description: "Prints >4000 chars".into(),
                enabled: true,
                kind: ExtensionKind::Command,
                parameters: vec![],
                #[cfg(windows)]
                command: Some("'A' * 6000".into()),
                #[cfg(not(windows))]
                command: Some("printf 'A%.0s' $(seq 1 6000)".into()),
                script: None,
                script_ext: None,
                url: None,
                method: None,
                template: None,
                timeout_secs: 10,
                author: ExtensionAuthor::User,
            },
        )
        .unwrap();
        let big = execute_extension(&dir, "big-out", &serde_json::json!({}))
            .await
            .unwrap();
        assert!(big.chars().count() <= MAX_OUTPUT_CHARS);
        assert!(big.starts_with("AAAA"));

        // 3. Command timeout enforcement
        save_extension(
            &dir,
            SaveExtensionInput {
                name: "Slow Cmd".into(),
                slug: "slow-cmd".into(),
                description: "Sleeps past timeout".into(),
                enabled: true,
                kind: ExtensionKind::Command,
                parameters: vec![],
                #[cfg(windows)]
                command: Some("Start-Sleep -Seconds 5".into()),
                #[cfg(not(windows))]
                command: Some("sleep 5".into()),
                script: None,
                script_ext: None,
                url: None,
                method: None,
                template: None,
                timeout_secs: 1,
                author: ExtensionAuthor::User,
            },
        )
        .unwrap();
        let err = execute_extension(&dir, "slow-cmd", &serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(err.contains("timed out"), "unexpected error: {}", err);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
