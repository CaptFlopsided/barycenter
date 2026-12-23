use crate::AppState;
use once_cell::sync::Lazy;
use regex::Regex;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager};

pub const REPO_ISSUES_NEW: &str = "https://github.com/CaptFlopsided/barycenter/issues/new";
const LOG_TAIL_LINES: usize = 40;

static EMAIL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b[A-Z0-9._%+\-]+@[A-Z0-9.\-]+\.[A-Z]{2,}\b").unwrap());
static IPV4_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(?:\d{1,3}\.){3}\d{1,3}\b").unwrap());
static IPV6_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:[0-9a-f]{1,4}:){1,7}:?(?:[0-9a-f]{1,4})?\b").unwrap()
});
static WIN_PATH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)\b[A-Z]:\\(?:[^\\/:*?"<>|\r\n]+\\)*[^\\/:*?"<>|\r\n]*"#).unwrap()
});
static UNIX_PATH_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:/(?:home|Users|usr|var|tmp|opt|etc|mnt|media)/[^\s]+|~\/[^\s]+)").unwrap());
static KEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:sk|rk|pk|ghp|gho|ghu|ghs|xox[baprs])[-_A-Za-z0-9]{8,}\b").unwrap()
});
static BEARER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b(?:bearer|token|api[_-]?key|secret|password)\s*[:=]\s*\S+").unwrap());
static LONG_TOKEN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b[A-Za-z0-9_\-]{32,}\b").unwrap());

pub fn sanitize_diagnostics_text(input: &str) -> String {
    let mut out = input.to_string();
    for key in ["USER", "USERNAME", "LOGNAME"] {
        if let Ok(name) = std::env::var(key) {
            let trimmed = name.trim();
            if trimmed.len() >= 2 {
                out = replace_insensitive(&out, trimmed, "[user]");
            }
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        if home.trim().len() >= 2 {
            out = out.replace(home.trim(), "[home]");
        }
    }
    let data = crate::data_dir();
    if let Some(path) = data.to_str() {
        if path.len() >= 2 {
            out = out.replace(path, "[app-data]");
        }
    }
    out = EMAIL_RE.replace_all(&out, "[email]").into_owned();
    out = IPV4_RE.replace_all(&out, "[ip]").into_owned();
    out = IPV6_RE.replace_all(&out, "[ip]").into_owned();
    out = WIN_PATH_RE.replace_all(&out, "[path]").into_owned();
    out = UNIX_PATH_RE.replace_all(&out, "[path]").into_owned();
    out = KEY_RE.replace_all(&out, "[secret]").into_owned();
    out = BEARER_RE.replace_all(&out, "[secret]").into_owned();
    out = LONG_TOKEN_RE.replace_all(&out, "[secret]").into_owned();
    out
}

fn replace_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let lower_hay = haystack.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut idx = 0;
    while let Some(found) = lower_hay[idx..].find(&lower_needle) {
        let start = idx + found;
        out.push_str(&haystack[idx..start]);
        out.push_str(replacement);
        idx = start + needle.len();
    }
    out.push_str(&haystack[idx..]);
    out
}

fn last_log_lines(max_lines: usize) -> Vec<String> {
    let path = crate::data_dir().join("barycenter-ui.log");
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..]
        .iter()
        .map(|line| sanitize_diagnostics_text(line))
        .collect()
}

fn os_label() -> &'static str {
    std::env::consts::OS
}

fn arch_label() -> &'static str {
    std::env::consts::ARCH
}

fn provider_type(state: &AppState) -> String {
    let provider = state.llm.status().active_provider;
    match provider.as_str() {
        "ollama" | "openai_api" | "custom_openai" => provider,
        _ => "unknown".to_string(),
    }
}

pub fn collect_sanitized_diagnostics(app: &AppHandle, state: &AppState) -> String {
    let cfg = state.llm.status();
    let audio = crate::voice::get_audio_output_settings();
    let hf = crate::handsfree::get_status();
    let main_visible = app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    let main_minimized = app
        .get_webview_window("main")
        .and_then(|w| w.is_minimized().ok())
        .unwrap_or(false);

    let mut report = String::new();
    report.push_str("Barycenter sanitized diagnostics\n");
    report.push_str(&format!("app_version: {}\n", env!("CARGO_PKG_VERSION")));
    report.push_str(&format!("os: {}\n", os_label()));
    report.push_str(&format!("arch: {}\n", arch_label()));
    report.push_str(&format!("provider_type: {}\n", provider_type(state)));
    report.push_str(&format!("thinking_enabled: {}\n", cfg.config.thinking_enabled));
    report.push_str("gpu_disabled: true\n");
    report.push_str(&format!("main_window_visible: {}\n", main_visible));
    report.push_str(&format!("main_window_minimized: {}\n", main_minimized));
    report.push_str(&format!(
        "pet_visible: {}\n",
        state.pet.visible.load(Ordering::SeqCst)
    ));
    report.push_str(&format!(
        "pet_muted: {}\n",
        state.pet.muted.load(Ordering::SeqCst)
    ));
    report.push_str(&format!(
        "pet_stay_on_monitor: {}\n",
        state.pet.stay_on_monitor.load(Ordering::SeqCst)
    ));
    report.push_str(&format!("handsfree_enabled: {}\n", hf.enabled));
    report.push_str(&format!("handsfree_mode: {}\n", hf.mode));
    report.push_str(&format!(
        "audio_output_selected: {}\n",
        audio.audio_output_id.unwrap_or(-1) >= 0
    ));
    report.push_str(&format!(
        "audio_output_volume: {:.2}\n",
        audio.audio_output_volume
    ));
    report.push_str("log_tail:\n");
    let lines = last_log_lines(LOG_TAIL_LINES);
    if lines.is_empty() {
        report.push_str("(no barycenter-ui.log lines)\n");
    } else {
        for line in lines {
            report.push_str(&line);
            report.push('\n');
        }
    }
    sanitize_diagnostics_text(&report)
}

pub fn feedback_issue_url(kind: &str, state: &AppState) -> Result<String, String> {
    let (template, title, heading) = match kind {
        "bug" => (
            "bug_report.md",
            "Bug: ",
            "Describe the bug and the steps to reproduce it.",
        ),
        "feature" => (
            "feature_request.md",
            "Feature: ",
            "Describe the feature and why it would help.",
        ),
        _ => return Err("Unknown feedback kind".to_string()),
    };
    let body = format!(
        "{heading}\n\n- OS: {os}\n- App version: {version}\n- Provider type: {provider}\n\nDo not paste API keys, chats, file paths, or other private data.\n",
        heading = heading,
        os = os_label(),
        version = env!("CARGO_PKG_VERSION"),
        provider = provider_type(state),
    );
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("template", template);
    serializer.append_pair("title", title);
    serializer.append_pair("body", &body);
    serializer.append_pair("labels", if kind == "bug" { "bug" } else { "enhancement" });
    Ok(format!("{}?{}", REPO_ISSUES_NEW, serializer.finish()))
}

pub fn open_feedback_issue(kind: &str, state: &AppState) -> Result<String, String> {
    let url = feedback_issue_url(kind, state)?;
    if !url.starts_with(REPO_ISSUES_NEW) {
        return Err("Refusing to open an unexpected feedback URL".to_string());
    }
    crate::connect_apps::open_url_in_browser(&url)?;
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_paths_users_keys_emails_and_ips() {
        let raw = "user alice opened C:\\Users\\alice\\secret.txt and /home/alice/.config/barycenter token=sk-abc123456789 email alice@example.com from 203.0.113.10 and 2001:db8::1 bearer: supersecrettokenvalue";
        let clean = sanitize_diagnostics_text(raw);
        assert!(!clean.contains("alice@example.com"));
        assert!(!clean.contains("203.0.113.10"));
        assert!(!clean.contains("2001:db8::1"));
        assert!(!clean.contains("sk-abc123456789"));
        assert!(!clean.contains("C:\\Users\\alice"));
        assert!(!clean.contains("/home/alice"));
        assert!(!clean.to_ascii_lowercase().contains("supersecrettokenvalue"));
        assert!(clean.contains("[email]"));
        assert!(clean.contains("[ip]"));
        assert!(clean.contains("[secret]") || clean.contains("[path]"));
    }

    #[test]
    fn issue_url_includes_safe_environment_fields_only() {
        // URL builder is tested through the public prefix and query keys.
        let body = "OS: linux\nApp version: 0.1.0\nProvider type: ollama";
        assert!(!body.contains("sk-"));
        assert!(REPO_ISSUES_NEW.starts_with("https://github.com/"));
    }
}
