#[cfg(windows)]
use std::io::Write;
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub fn os_voice_available() -> bool {
    #[cfg(windows)]
    {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        return hidden_command("say").arg("-v").arg("?").status().map(|s| s.success()).unwrap_or(true);
    }
    #[cfg(target_os = "linux")]
    {
        command_exists("spd-say") || command_exists("espeak-ng") || command_exists("espeak")
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn command_exists(name: &str) -> bool {
    hidden_command("sh")
        .args(["-c", &format!("command -v {} >/dev/null 2>&1", name)])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

static OS_VOICE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn speak_os_voice(text: &str) -> Result<(), String> {
    let _guard = OS_VOICE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let clean = text.trim();
    if clean.is_empty() {
        return Err("Nothing to speak".to_string());
    }
    #[cfg(windows)]
    {
        let mut cmd = hidden_command("powershell");
        cmd.args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-Command",
            "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; $s.Speak([Console]::In.ReadToEnd())",
        ])
        .stdin(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("Windows voice unavailable: {}", e))?;
        if let Some(stdin) = child.stdin.as_mut() {
            stdin.write_all(clean.as_bytes()).map_err(|e| e.to_string())?;
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        if status.success() {
            return Ok(());
        }
        return Err("Windows voice playback failed".to_string());
    }
    #[cfg(target_os = "macos")]
    {
        let status = hidden_command("say")
            .arg(clean)
            .status()
            .map_err(|e| format!("macOS say unavailable: {}", e))?;
        if status.success() {
            return Ok(());
        }
        return Err("macOS say failed".to_string());
    }
    #[cfg(target_os = "linux")]
    {
        if command_exists("spd-say") {
            let status = hidden_command("spd-say")
                .args(["--wait", clean])
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                return Ok(());
            }
        }
        for bin in ["espeak-ng", "espeak"] {
            if command_exists(bin) {
                let status = hidden_command(bin)
                    .arg(clean)
                    .status()
                    .map_err(|e| e.to_string())?;
                if status.success() {
                    return Ok(());
                }
            }
        }
        Err("No OS voice engine found. Install speech-dispatcher or espeak-ng, or configure a local TTS URL.".to_string())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err("OS voice fallback is not supported on this platform".to_string())
    }
}

/// Returns WAV bytes when a custom TTS server is configured and succeeds.
/// Returns Ok(None) after speaking through the OS voice fallback.
pub async fn speak_with_fallback(text: &str) -> Result<Option<Vec<u8>>, String> {
    match crate::tools::tts_speak_wav(text).await {
        Ok(wav) => Ok(Some(wav)),
        Err(_) => {
            let spoken = text.to_string();
            tokio::task::spawn_blocking(move || speak_os_voice(&spoken))
                .await
                .map_err(|e| e.to_string())??;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_os_voice_text_is_rejected() {
        assert!(speak_os_voice("   ").is_err());
    }
}
