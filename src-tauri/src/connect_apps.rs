use serde::Serialize;
use std::path::Path;
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
pub struct ConnectApp {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub url: &'static str,
    pub secondary_url: Option<&'static str>,
    pub secondary_label: Option<&'static str>,
    pub badge: &'static str,
    pub is_oauth: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectAppStatus {
    pub id: &'static str,
    pub connected: bool,
    pub status_text: String,
}

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

pub fn open_url_in_browser(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let file: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                5, // SW_SHOW
            )
        };
        if rc > 32 {
            return Ok(());
        }
    }
    open::that(url).map_err(|e| format!("Failed to open browser: {}", e))
}

pub fn list_connect_apps() -> Vec<ConnectApp> {
    vec![
        ConnectApp {
            id: "ollama",
            name: "Ollama",
            category: "Local AI",
            description: "Run models locally with Ollama. Default Barycenter endpoint is http://127.0.0.1:11434/v1.",
            url: "https://ollama.com/",
            secondary_url: Some("https://ollama.com/library"),
            secondary_label: Some("Model Library"),
            badge: "Open Ollama",
            is_oauth: false,
        },
        ConnectApp {
            id: "openai_api",
            name: "OpenAI API",
            category: "Cloud AI",
            description: "Use your own OpenAI API key. Keys stay on this computer and are never sent anywhere except the provider you choose.",
            url: "https://platform.openai.com/api-keys",
            secondary_url: Some("https://platform.openai.com/docs"),
            secondary_label: Some("API Docs"),
            badge: "Open API Keys",
            is_oauth: false,
        },
        ConnectApp {
            id: "home_assistant",
            name: "Home Assistant",
            category: "Smart Home",
            description: "Optional. Add your Home Assistant URL and long-lived token in Settings. Unconfigured setups stay idle.",
            url: "https://www.home-assistant.io/",
            secondary_url: None,
            secondary_label: None,
            badge: "Open Home Assistant",
            is_oauth: false,
        },
        ConnectApp {
            id: "spotify",
            name: "Spotify",
            category: "Media",
            description: "Open Spotify Web Player (playback keys in the top bar control your local Spotify app).",
            url: "https://open.spotify.com/",
            secondary_url: None,
            secondary_label: None,
            badge: "Open Spotify",
            is_oauth: false,
        },
        ConnectApp {
            id: "gmail",
            name: "Gmail",
            category: "Mail & Productivity",
            description: "Open your Gmail inbox directly in your default browser.",
            url: "https://mail.google.com/",
            secondary_url: None,
            secondary_label: None,
            badge: "Open Gmail",
            is_oauth: false,
        },
        ConnectApp {
            id: "google_calendar",
            name: "Google Calendar",
            category: "Mail & Productivity",
            description: "Open Google Calendar directly in your browser to view or schedule events.",
            url: "https://calendar.google.com/",
            secondary_url: None,
            secondary_label: None,
            badge: "Open Calendar",
            is_oauth: false,
        },
        ConnectApp {
            id: "github",
            name: "GitHub",
            category: "Developer",
            description: "Sign in to GitHub or manage personal access tokens for your repositories.",
            url: "https://github.com/login",
            secondary_url: Some("https://github.com/settings/tokens"),
            secondary_label: Some("Access Tokens"),
            badge: "Open GitHub",
            is_oauth: false,
        },
        ConnectApp {
            id: "slack",
            name: "Slack",
            category: "Messaging",
            description: "Open Slack workspace sign-in directly in your browser.",
            url: "https://slack.com/signin",
            secondary_url: None,
            secondary_label: None,
            badge: "Open Slack",
            is_oauth: false,
        },
        ConnectApp {
            id: "discord",
            name: "Discord",
            category: "Messaging",
            description: "Open Discord web/app sign-in directly in your browser.",
            url: "https://discord.com/login",
            secondary_url: None,
            secondary_label: None,
            badge: "Open Discord",
            is_oauth: false,
        },
    ]
}

async fn http_ok(client: &reqwest::Client, url: &str) -> bool {
    match client.get(url).send().await {
        Ok(r) => r.status().is_success(),
        Err(_) => false,
    }
}

pub fn probe_spotify_status() -> (bool, String) {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("tasklist");
        cmd.args(["/FI", "IMAGENAME eq Spotify.exe", "/NH"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(out) = cmd.output() {
            let txt = String::from_utf8_lossy(&out.stdout);
            if txt.to_ascii_lowercase().contains("spotify.exe") {
                return (true, "Running · Media keys ready".to_string());
            }
        }
        (true, "Media keys ready · App closed".to_string())
    }
    #[cfg(not(windows))]
    {
        (true, "Media keys ready".to_string())
    }
}

static HTTP_PROBE: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(1800))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

pub async fn probe_connect_statuses(
    data_dir: &Path,
    has_openai_key: bool,
) -> Vec<ConnectAppStatus> {
    let llm_cfg = std::fs::read_to_string(data_dir.join("llm_config.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<crate::llm::LlmConfig>(&s).ok())
        .unwrap_or_default();
    let ollama_models = format!("{}/models", llm_cfg.ollama.base_url.trim_end_matches('/'));
    let (ollama_up, ha_status, local_probes) = tokio::join!(
        http_ok(&HTTP_PROBE, &ollama_models),
        crate::tools::ha_check_status(data_dir),
        tokio::task::spawn_blocking(probe_spotify_status),
    );

    let (sp_ok, sp_txt) = local_probes.unwrap_or((true, "Media keys ready".to_string()));
    let shortcut = "Web shortcut · Opens in browser".to_string();
    let ha_configured = crate::integrations::ha_base_url(data_dir).is_some();

    vec![
        ConnectAppStatus {
            id: "ollama",
            connected: ollama_up,
            status_text: if ollama_up {
                format!("Online · {}", llm_cfg.ollama.base_url)
            } else {
                "Not running".to_string()
            },
        },
        ConnectAppStatus {
            id: "openai_api",
            connected: has_openai_key,
            status_text: if has_openai_key {
                "OpenAI API key configured".to_string()
            } else {
                "Not configured".to_string()
            },
        },
        ConnectAppStatus {
            id: "home_assistant",
            connected: ha_configured && ha_status.authenticated,
            status_text: if ha_configured {
                ha_status.status_text
            } else {
                crate::integrations::NOT_CONFIGURED.to_string()
            },
        },
        ConnectAppStatus {
            id: "spotify",
            connected: sp_ok,
            status_text: sp_txt,
        },
        ConnectAppStatus { id: "gmail", connected: true, status_text: shortcut.clone() },
        ConnectAppStatus { id: "google_calendar", connected: true, status_text: shortcut.clone() },
        ConnectAppStatus { id: "github", connected: true, status_text: shortcut.clone() },
        ConnectAppStatus { id: "slack", connected: true, status_text: shortcut.clone() },
        ConnectAppStatus { id: "discord", connected: true, status_text: shortcut },
    ]
}

pub fn resolve_allowed_url(app_id: &str, secondary: bool) -> Result<&'static str, String> {
    let apps = list_connect_apps();
    let app = apps
        .into_iter()
        .find(|a| a.id == app_id)
        .ok_or_else(|| format!("Unknown app id: {}", app_id))?;
    if secondary {
        app.secondary_url
            .ok_or_else(|| format!("No secondary URL for {}", app_id))
    } else {
        Ok(app.url)
    }
}

pub fn open_connect_app(app_id: &str, secondary: bool) -> Result<String, String> {
    if app_id == "home_assistant" && !secondary {
        if let Some(url) = crate::integrations::ha_base_url(&crate::data_dir()) {
            open_url_in_browser(&url)?;
            return Ok(url);
        }
    }
    let url = resolve_allowed_url(app_id, secondary)?;
    open_url_in_browser(url)?;
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_resolves_known_apps() {
        assert_eq!(resolve_allowed_url("gmail", false).unwrap(), "https://mail.google.com/");
        assert_eq!(resolve_allowed_url("github", false).unwrap(), "https://github.com/login");
        assert_eq!(resolve_allowed_url("github", true).unwrap(), "https://github.com/settings/tokens");
        assert_eq!(resolve_allowed_url("discord", false).unwrap(), "https://discord.com/login");
        assert_eq!(resolve_allowed_url("home_assistant", false).unwrap(), "https://www.home-assistant.io/");
        assert_eq!(resolve_allowed_url("ollama", false).unwrap(), "https://ollama.com/");
    }

    #[test]
    fn rejects_unknown_app_ids() {
        assert!(resolve_allowed_url("evil_cmd", false).is_err());
        assert!(resolve_allowed_url("spotify", true).is_err());
    }
}
