use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_LISTED_APPS: usize = 200;
const ALLOWED_SCHEMES: &[&str] = &[
    "https",
    "http",
    "discord",
    "steam",
    "battlenet",
    "spotify",
    "ms-settings",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    pub launch_target: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: String,
    pub title: String,
}

pub fn alias_target(query: &str) -> Option<&'static str> {
    match normalize_key(query).as_str() {
        "wow" | "warcraft" | "worldofwarcraft" => Some("World of Warcraft"),
        "discord" => Some("Discord"),
        "chrome" | "googlechrome" => Some("Google Chrome"),
        "spotify" => Some("Spotify"),
        "vscode" | "code" | "visualstudiocode" => Some("Visual Studio Code"),
        "firefox" => Some("Firefox"),
        "steam" => Some("Steam"),
        "slack" => Some("Slack"),
        "notion" => Some("Notion"),
        "obs" | "obsstudio" => Some("OBS Studio"),
        _ => None,
    }
}

fn normalize_key(text: &str) -> String {
    text.to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

pub fn uri_scheme(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    let idx = trimmed.find(':')?;
    let scheme = &trimmed[..idx];
    if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '.' || c == '-') {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

pub fn is_allowed_uri(uri: &str) -> bool {
    match uri_scheme(uri) {
        Some(scheme) => ALLOWED_SCHEMES.iter().any(|allowed| *allowed == scheme),
        None => false,
    }
}

pub fn rewrite_discord_uri(uri: &str, prefer_app: bool) -> String {
    let trimmed = uri.trim();
    if !prefer_app {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    for prefix in [
        "https://discord.com/channels/",
        "https://www.discord.com/channels/",
        "http://discord.com/channels/",
        "https://discordapp.com/channels/",
    ] {
        if lower.starts_with(prefix) {
            let rest = &trimmed[prefix.len()..];
            return format!("discord://-/channels/{}", rest);
        }
    }
    trimmed.to_string()
}

pub fn prepare_open_uri(uri: &str, prefer_app: bool) -> Result<String, String> {
    let rewritten = rewrite_discord_uri(uri, prefer_app);
    if !is_allowed_uri(&rewritten) {
        return Err("URI scheme is not allowed".to_string());
    }
    if rewritten.chars().any(|c| c.is_control()) {
        return Err("URI contains invalid characters".to_string());
    }
    Ok(rewritten)
}

fn push_app(apps: &mut Vec<InstalledApp>, name: String, launch_target: String) {
    if apps.len() >= MAX_LISTED_APPS {
        return;
    }
    let key = normalize_key(&name);
    if key.is_empty() {
        return;
    }
    if apps.iter().any(|a| normalize_key(&a.name) == key) {
        return;
    }
    apps.push(InstalledApp {
        id: key,
        name,
        launch_target,
    });
}

#[cfg(any(windows, target_os = "macos"))]
fn collect_named_files(dir: &Path, ext: &str, apps: &mut Vec<InstalledApp>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_named_files(&path, ext, apps);
            continue;
        }
        let Some(file_ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !file_ext.eq_ignore_ascii_case(ext) {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if stem.is_empty() {
            continue;
        }
        push_app(apps, stem, path.to_string_lossy().to_string());
    }
}

#[cfg(target_os = "linux")]
fn parse_desktop_name(raw: &str) -> Option<String> {
    let mut in_desktop_entry = false;
    let mut hidden = false;
    let mut name = None;
    for line in raw.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_desktop_entry = line.eq_ignore_ascii_case("[Desktop Entry]");
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some(v) = line.strip_prefix("NoDisplay=") {
            if v.eq_ignore_ascii_case("true") {
                hidden = true;
            }
        }
        if name.is_none() {
            if let Some(v) = line.strip_prefix("Name=") {
                name = Some(v.trim().to_string());
            }
        }
    }
    if hidden {
        None
    } else {
        name.filter(|n| !n.is_empty())
    }
}

#[cfg(target_os = "linux")]
fn collect_desktop_files(dir: &Path, apps: &mut Vec<InstalledApp>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(name) = parse_desktop_name(&raw) {
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&name)
                .to_string();
            push_app(apps, name, id);
        }
    }
}

pub fn list_installed_apps() -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            collect_named_files(
                &PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs"),
                "lnk",
                &mut apps,
            );
        }
        if let Ok(program_data) = std::env::var("PROGRAMDATA") {
            collect_named_files(
                &PathBuf::from(program_data).join("Microsoft\\Windows\\Start Menu\\Programs"),
                "lnk",
                &mut apps,
            );
        }
        for root in ["C:\\Program Files", "C:\\Program Files (x86)"] {
            collect_named_files(Path::new(root), "exe", &mut apps);
        }
    }
    #[cfg(target_os = "macos")]
    {
        collect_named_files(Path::new("/Applications"), "app", &mut apps);
        if let Ok(home) = std::env::var("HOME") {
            collect_named_files(&PathBuf::from(home).join("Applications"), "app", &mut apps);
        }
    }
    #[cfg(target_os = "linux")]
    {
        collect_desktop_files(Path::new("/usr/share/applications"), &mut apps);
        if let Ok(home) = std::env::var("HOME") {
            collect_desktop_files(&PathBuf::from(home).join(".local/share/applications"), &mut apps);
        }
    }
    apps.sort_by_key(|a| a.name.to_ascii_lowercase());
    apps
}

pub fn find_installed_app(query: &str) -> Result<InstalledApp, String> {
    let apps = list_installed_apps();
    find_app_in(&apps, query).ok_or_else(|| format!("No installed app matched '{}'", query.trim()))
}

pub fn find_app_in(apps: &[InstalledApp], query: &str) -> Option<InstalledApp> {
    let raw = query.trim();
    if raw.is_empty() {
        return None;
    }
    let alias = alias_target(raw).unwrap_or(raw);
    let needle = normalize_key(alias);
    if needle.is_empty() {
        return None;
    }
    if let Some(exact) = apps.iter().find(|a| normalize_key(&a.name) == needle || a.id == needle) {
        return Some(exact.clone());
    }
    apps.iter()
        .filter(|a| {
            let key = normalize_key(&a.name);
            key.contains(&needle) || needle.contains(&key)
        })
        .min_by_key(|a| normalize_key(&a.name).len())
        .cloned()
}

fn spawn_detached(program: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch {}: {}", program, e))
}

#[cfg(windows)]
fn shell_open(target: &str) -> Result<(), String> {
    crate::connect_apps::open_url_in_browser(target)
}

pub fn launch_app(query: &str) -> Result<String, String> {
    let app = find_installed_app(query)?;
    #[cfg(windows)]
    {
        shell_open(&app.launch_target)?;
    }
    #[cfg(target_os = "macos")]
    {
        spawn_detached("open", &["-a", &app.name])?;
    }
    #[cfg(target_os = "linux")]
    {
        if spawn_detached("gtk-launch", &[&app.launch_target]).is_err() {
            let desktop = format!("/usr/share/applications/{}.desktop", app.launch_target);
            let local = std::env::var("HOME")
                .ok()
                .map(|h| format!("{}/.local/share/applications/{}.desktop", h, app.launch_target));
            if Path::new(&desktop).exists() {
                spawn_detached("xdg-open", &[&desktop])?;
            } else if let Some(path) = local.filter(|p| Path::new(p).exists()) {
                spawn_detached("xdg-open", &[&path])?;
            } else {
                return Err(format!("Could not launch {}", app.name));
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        return Err("App launch is not supported on this platform".to_string());
    }
    Ok(format!("Launched {}", app.name))
}

pub fn open_uri(uri: &str, prefer_app: bool) -> Result<String, String> {
    let prepared = prepare_open_uri(uri, prefer_app)?;
    crate::connect_apps::open_url_in_browser(&prepared)?;
    Ok(format!("Opened {}", prepared))
}

pub fn list_windows() -> Result<Vec<WindowInfo>, String> {
    #[cfg(windows)]
    {
        return win_list_windows();
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("osascript")
            .args([
                "-e",
                "tell application \"System Events\" to get name of every window of (every process whose visible is true)",
            ])
            .output()
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let windows = text
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .enumerate()
            .map(|(i, title)| WindowInfo {
                id: i.to_string(),
                title,
            })
            .collect();
        Ok(windows)
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("wmctrl").args(["-l"]).output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let windows = text
                    .lines()
                    .filter_map(|line| {
                        let mut parts = line.split_whitespace();
                        let id = parts.next()?.to_string();
                        let _desktop = parts.next()?;
                        let _host = parts.next()?;
                        let title = parts.collect::<Vec<_>>().join(" ");
                        if title.is_empty() {
                            None
                        } else {
                            Some(WindowInfo { id, title })
                        }
                    })
                    .collect();
                return Ok(windows);
            }
        }
        let out = Command::new("xdotool")
            .args(["search", "--onlyvisible", "--name", "."])
            .output()
            .map_err(|e| format!("wmctrl/xdotool unavailable: {}", e))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut windows = Vec::new();
        for id in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let title_out = Command::new("xdotool").args(["getwindowname", id]).output();
            let title = title_out
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            if !title.is_empty() {
                windows.push(WindowInfo {
                    id: id.to_string(),
                    title,
                });
            }
        }
        Ok(windows)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err("Window listing is not supported on this platform".to_string())
    }
}

pub fn focus_window(query: &str) -> Result<String, String> {
    let needle = query.trim();
    if needle.is_empty() {
        return Err("Missing window title".to_string());
    }
    let windows = list_windows()?;
    let matched = windows
        .iter()
        .find(|w| w.title.eq_ignore_ascii_case(needle) || w.id == needle)
        .or_else(|| {
            windows
                .iter()
                .find(|w| w.title.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()))
        })
        .ok_or_else(|| format!("No window matched '{}'", needle))?;

    #[cfg(windows)]
    {
        win_focus_window(&matched.id)?;
    }
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "tell application \"System Events\" to set frontmost of (first process whose name of windows contains \"{}\") to true",
            matched.title.replace('"', "")
        );
        let status = Command::new("osascript")
            .args(["-e", &script])
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("Could not focus the matching macOS window".to_string());
        }
    }
    #[cfg(target_os = "linux")]
    {
        if Command::new("wmctrl").args(["-ia", &matched.id]).status().map(|s| s.success()).unwrap_or(false) {
            // focused
        } else {
            let status = Command::new("xdotool")
                .args(["windowactivate", &matched.id])
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("Could not focus the matching Linux window".to_string());
            }
        }
    }
    Ok(format!("Focused {}", matched.title))
}

#[cfg(windows)]
fn win_list_windows() -> Result<Vec<WindowInfo>, String> {
    use std::sync::Mutex;
    static COLLECTED: Mutex<Vec<WindowInfo>> = Mutex::new(Vec::new());
    COLLECTED.lock().unwrap().clear();

    unsafe extern "system" fn enum_proc(hwnd: isize, _lparam: isize) -> i32 {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title.trim().is_empty() {
            return 1;
        }
        COLLECTED.lock().unwrap().push(WindowInfo {
            id: hwnd.to_string(),
            title,
        });
        1
    }

    unsafe {
        EnumWindows(enum_proc, 0);
    }
    Ok(COLLECTED.lock().unwrap().clone())
}

#[cfg(windows)]
fn win_focus_window(id: &str) -> Result<(), String> {
    let hwnd: isize = id.parse().map_err(|_| "Invalid window id".to_string())?;
    unsafe {
        ShowWindow(hwnd, 9);
        if SetForegroundWindow(hwnd) == 0 {
            return Err("Could not focus the matching window".to_string());
        }
    }
    Ok(())
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn EnumWindows(cb: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
    fn GetWindowTextW(hwnd: isize, lp: *mut u16, max: i32) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_fuzzy_match_known_apps() {
        assert_eq!(alias_target("wow"), Some("World of Warcraft"));
        assert_eq!(alias_target("vscode"), Some("Visual Studio Code"));
        let apps = vec![
            InstalledApp {
                id: "discord".into(),
                name: "Discord".into(),
                launch_target: "discord".into(),
            },
            InstalledApp {
                id: "worldofwarcraft".into(),
                name: "World of Warcraft".into(),
                launch_target: "wow".into(),
            },
        ];
        assert_eq!(find_app_in(&apps, "wow").unwrap().name, "World of Warcraft");
        assert_eq!(find_app_in(&apps, "disc").unwrap().name, "Discord");
        assert!(find_app_in(&apps, "not-installed-app").is_none());
    }

    #[test]
    fn uri_allowlist_and_discord_rewrite() {
        assert!(is_allowed_uri("https://example.com"));
        assert!(is_allowed_uri("discord://-/channels/1/2"));
        assert!(is_allowed_uri("steam://run/123"));
        assert!(is_allowed_uri("ms-settings:display"));
        assert!(!is_allowed_uri("file:///etc/passwd"));
        assert!(!is_allowed_uri("javascript:alert(1)"));
        assert!(!is_allowed_uri("data:text/html,hi"));

        let rewritten = prepare_open_uri("https://discord.com/channels/11/22", true).unwrap();
        assert_eq!(rewritten, "discord://-/channels/11/22");
        let kept = prepare_open_uri("https://discord.com/channels/11/22", false).unwrap();
        assert_eq!(kept, "https://discord.com/channels/11/22");
        assert!(prepare_open_uri("shell:AppsFolder", true).is_err());
    }
}
