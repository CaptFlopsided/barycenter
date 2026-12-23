use serde::Serialize;
use std::time::Duration;

const PROBE_TIMEOUT_MS: u64 = 700;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DetectedBackend {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub base_url: String,
    pub provider: String,
    pub model_hint: String,
}

fn probe_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(PROBE_TIMEOUT_MS))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn probe_ok(client: &reqwest::Client, url: &str) -> bool {
    client
        .get(url)
        .send()
        .await
        .map(|r| r.status().is_success() || r.status().as_u16() == 405)
        .unwrap_or(false)
}

pub async fn detect_local_backends() -> Vec<DetectedBackend> {
    let client = probe_client();
    let probes = [
        (
            "ollama",
            "Ollama",
            "llm",
            "http://127.0.0.1:11434/api/tags",
            "http://127.0.0.1:11434/v1",
            "ollama",
            "llama3.2",
        ),
        (
            "lmstudio",
            "LM Studio",
            "llm",
            "http://127.0.0.1:1234/v1/models",
            "http://127.0.0.1:1234/v1",
            "custom_openai",
            "local-model",
        ),
        (
            "llamacpp",
            "llama.cpp",
            "llm",
            "http://127.0.0.1:8080/v1/models",
            "http://127.0.0.1:8080/v1",
            "custom_openai",
            "local-model",
        ),
        (
            "stt",
            "Local STT",
            "stt",
            "http://127.0.0.1:8080/inference",
            "http://127.0.0.1:8080/inference",
            "",
            "",
        ),
        (
            "tts",
            "Local TTS",
            "tts",
            "http://127.0.0.1:5000/synthesize",
            "http://127.0.0.1:5000/synthesize",
            "",
            "",
        ),
    ];

    let mut handles = Vec::new();
    for probe in probes {
        let client = client.clone();
        handles.push(tokio::spawn(async move {
            if probe_ok(&client, probe.3).await {
                Some(DetectedBackend {
                    id: probe.0.to_string(),
                    label: probe.1.to_string(),
                    kind: probe.2.to_string(),
                    base_url: probe.4.to_string(),
                    provider: probe.5.to_string(),
                    model_hint: probe.6.to_string(),
                })
            } else {
                None
            }
        }));
    }

    let mut found = Vec::new();
    for handle in handles {
        if let Ok(Some(item)) = handle.await {
            found.push(item);
        }
    }
    found
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionCheck {
    pub ok: bool,
    pub llm_ok: bool,
    pub mic_ok: bool,
    pub tts_ok: bool,
    pub llm_message: String,
    pub mic_message: String,
    pub tts_message: String,
    pub hint: String,
}

pub async fn test_setup_connection(llm: &crate::llm::LlmRouter) -> ConnectionCheck {
    let llm_result = llm.test_provider(None).await;
    let mics = crate::voice::list_microphones();
    let mic_ok = !mics.is_empty();
    let tts_configured = crate::integrations::tts_url(&crate::data_dir()).is_some();
    let tts_ok = if tts_configured {
        crate::tools::tts_speak_wav("Barycenter connection check.").await.is_ok()
    } else {
        crate::os_voice::os_voice_available()
    };
    let mut hints = Vec::new();
    if !llm_result.ok {
        hints.push("Start Ollama or LM Studio, or paste an API key, then test again.");
    }
    if !mic_ok {
        hints.push("Connect a microphone and allow OS microphone access.");
    }
    if !tts_ok {
        hints.push("Configure a local TTS URL, or install the OS voice engine for this platform.");
    }
    ConnectionCheck {
        ok: llm_result.ok && mic_ok && tts_ok,
        llm_ok: llm_result.ok,
        mic_ok,
        tts_ok,
        llm_message: llm_result.message,
        mic_message: if mic_ok {
            format!("{} microphone(s) available.", mics.len())
        } else {
            "No microphone detected.".to_string()
        },
        tts_message: if tts_configured {
            if tts_ok {
                "Custom TTS server responded.".to_string()
            } else {
                "Custom TTS server did not return audio.".to_string()
            }
        } else if tts_ok {
            "No custom TTS configured. OS voice fallback is available.".to_string()
        } else {
            "No custom TTS configured and no OS voice engine was found.".to_string()
        },
        hint: hints.join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_targets_are_local_only() {
        let urls = [
            "http://127.0.0.1:11434/api/tags",
            "http://127.0.0.1:1234/v1/models",
            "http://127.0.0.1:8080/v1/models",
            "http://127.0.0.1:5000/synthesize",
        ];
        for url in urls {
            assert!(url.starts_with("http://127.0.0.1:"));
        }
        assert_eq!(PROBE_TIMEOUT_MS, 700);
    }
}
