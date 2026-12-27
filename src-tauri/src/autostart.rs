use std::path::{Path, PathBuf};

#[cfg(any(test, target_os = "macos"))]
pub const AUTOSTART_ID: &str = "dev.barycenter.desktop";

#[cfg(any(test, target_os = "macos"))]
pub fn launch_agent_plist(exe: &Path) -> String {
    let exe = xml_escape(&exe.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{id}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#,
        id = AUTOSTART_ID,
        exe = exe
    )
}

#[cfg(any(test, target_os = "linux"))]
pub fn desktop_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Barycenter\nExec={}\nX-GNOME-Autostart-enabled=true\n",
        desktop_exec_escape(&exe.to_string_lossy())
    )
}

#[cfg(any(test, target_os = "macos"))]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(any(test, target_os = "linux"))]
fn desktop_exec_escape(value: &str) -> String {
    if value.contains(' ') {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

#[cfg(any(test, target_os = "macos"))]
pub fn macos_plist_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{}.plist", AUTOSTART_ID))
}

#[cfg(any(test, target_os = "linux"))]
pub fn linux_desktop_path(home: &Path) -> PathBuf {
    home.join(".config")
        .join("autostart")
        .join("barycenter.desktop")
}

fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn home_dir() -> Result<PathBuf, String> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .map_err(|_| "Could not resolve the home directory".to_string())
}

pub fn get_autostart() -> Result<bool, String> {
    #[cfg(windows)]
    {
        windows_get()
    }
    #[cfg(target_os = "macos")]
    {
        Ok(macos_plist_path(&home_dir()?).exists())
    }
    #[cfg(target_os = "linux")]
    {
        Ok(linux_desktop_path(&home_dir()?).exists())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Ok(false)
    }
}

pub fn set_autostart(enabled: bool) -> Result<bool, String> {
    let exe = current_exe()?;
    #[cfg(windows)]
    {
        windows_set(enabled, &exe)?;
        Ok(enabled)
    }
    #[cfg(target_os = "macos")]
    {
        let path = macos_plist_path(&home_dir()?);
        if enabled {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, launch_agent_plist(&exe)).map_err(|e| e.to_string())?;
        } else if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        Ok(enabled)
    }
    #[cfg(target_os = "linux")]
    {
        let path = linux_desktop_path(&home_dir()?);
        if enabled {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, desktop_entry(&exe)).map_err(|e| e.to_string())?;
        } else if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        Ok(enabled)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (enabled, exe);
        Err("Run at Login is not supported on this platform".to_string())
    }
}

#[cfg(windows)]
fn windows_get() -> Result<bool, String> {
    let output = hidden_reg(&["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "Barycenter"])?;
    Ok(output.status.success())
}

#[cfg(windows)]
fn windows_set(enabled: bool, exe: &Path) -> Result<(), String> {
    if enabled {
        let value = format!("\"{}\"", exe.display());
        let output = hidden_reg(&[
            "add",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "Barycenter",
            "/t",
            "REG_SZ",
            "/d",
            &value,
            "/f",
        ])?;
        if !output.status.success() {
            return Err("Could not enable Run at Login".to_string());
        }
    } else {
        let _ = hidden_reg(&[
            "delete",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "Barycenter",
            "/f",
        ])?;
    }
    Ok(())
}

#[cfg(windows)]
fn hidden_reg(args: &[&str]) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("reg")
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_launch_agent_and_desktop_entry_safely() {
        let exe = PathBuf::from("/opt/Barycenter/barycenter");
        let plist = launch_agent_plist(&exe);
        assert!(plist.contains("<string>dev.barycenter.desktop</string>"));
        assert!(plist.contains("<string>/opt/Barycenter/barycenter</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));

        let desktop = desktop_entry(&exe);
        assert!(desktop.contains("Name=Barycenter"));
        assert!(desktop.contains("Exec=/opt/Barycenter/barycenter"));

        let spaced = desktop_entry(Path::new("/opt/Barycenter App/barycenter"));
        assert!(spaced.contains("Exec=\"/opt/Barycenter App/barycenter\""));
    }

    #[test]
    fn autostart_paths_stay_inside_user_config_dirs() {
        let home = PathBuf::from("/home/example");
        let plist = macos_plist_path(&home);
        let desktop = linux_desktop_path(&home);
        assert!(plist.starts_with(&home));
        assert!(desktop.starts_with(&home));
        assert!(plist.ends_with("dev.barycenter.desktop.plist"));
        assert!(desktop.ends_with("barycenter.desktop"));
        assert!(!plist.to_string_lossy().contains(".."));
        assert!(!desktop.to_string_lossy().contains(".."));
    }
}
