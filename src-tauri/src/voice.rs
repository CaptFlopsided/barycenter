use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(not(windows))]
mod host_audio;

const SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;
const MAX_RECORD_SECS: u64 = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicDevice {
    pub id: i32, // -1 = Default Windows Microphone (WAVE_MAPPER)
    pub name: String,
    pub channels: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct MicStatus {
    pub recording: bool,
    pub level: f32,
    pub elapsed_ms: u64,
    pub selected_mic_id: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TranscribeResult {
    pub text: String,
    pub duration_ms: u64,
    pub peak_rms: f32,
    pub engine: String,
    pub stt_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VoiceConfig {
    selected_mic_id: i32,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            selected_mic_id: -1,
        }
    }
}

struct RecordingSession {
    stop_flag: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<i16>>>,
    level_bits: Arc<AtomicU32>,
    peak_bits: Arc<AtomicU32>,
    started_at: Instant,
    worker: Option<std::thread::JoinHandle<Result<(), String>>>,
}

static ACTIVE_REC: Lazy<Mutex<Option<RecordingSession>>> = Lazy::new(|| Mutex::new(None));
#[allow(dead_code)]
static ACTIVE_PLAYBACK_WAV: Lazy<Mutex<Vec<u8>>> = Lazy::new(|| Mutex::new(Vec::new()));
static SELECTED_MIC_ID: Lazy<Mutex<i32>> = Lazy::new(|| Mutex::new(-1));

pub fn load_voice_config(data_dir: &Path) {
    let path = data_dir.join("voice.json");
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(cfg) = serde_json::from_str::<VoiceConfig>(&raw) {
            *SELECTED_MIC_ID.lock().unwrap() = cfg.selected_mic_id;
            return;
        }
    }
    // Smart first-run default: prefer a real XLR/headset mic (e.g. Elgato XLR / Arctis) over muted defaults
    let devs = list_microphones();
    for kw in ["xlr", "arctis", "shure", "yeti", "stream mix"] {
        if let Some(d) = devs.iter().find(|d| d.id >= 0 && d.name.to_lowercase().contains(kw)) {
            *SELECTED_MIC_ID.lock().unwrap() = d.id;
            return;
        }
    }
}

pub fn set_selected_mic(data_dir: &Path, mic_id: i32) -> i32 {
    *SELECTED_MIC_ID.lock().unwrap() = mic_id;
    let _ = std::fs::create_dir_all(data_dir);
    let cfg = VoiceConfig {
        selected_mic_id: mic_id,
    };
    if let Ok(s) = serde_json::to_string_pretty(&cfg) {
        let _ = std::fs::write(data_dir.join("voice.json"), s);
    }
    mic_id
}

pub fn get_selected_mic() -> i32 {
    *SELECTED_MIC_ID.lock().unwrap()
}

pub fn compute_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64 / 32768.0;
            v * v
        })
        .sum();
    ((sum_sq / samples.len() as f64).sqrt() as f32).clamp(0.0, 1.0)
}

pub fn build_wav_16k_mono(samples: &[i16]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let byte_rate = SAMPLE_RATE * (CHANNELS as u32) * (BITS_PER_SAMPLE as u32 / 8);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&CHANNELS.to_le_bytes());
    buf.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    buf
}

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms)]
mod winmm {
    use super::*;
    use std::ffi::c_void;

    pub const WAVE_MAPPER: u32 = 0xFFFF_FFFF;
    pub const WAVE_FORMAT_PCM: u16 = 1;
    pub const WHDR_DONE: u32 = 0x0000_0001;
    #[allow(dead_code)]
    pub const SND_ASYNC: u32 = 0x0001;
    #[allow(dead_code)]
    pub const SND_NODEFAULT: u32 = 0x0002;
    #[allow(dead_code)]
    pub const SND_MEMORY: u32 = 0x0004;

    #[repr(C)]
    pub struct WAVEINCAPSW {
        pub w_mid: u16,
        pub w_pid: u16,
        pub v_driver_version: u32,
        pub sz_pname: [u16; 32],
        pub dw_formats: u32,
        pub w_channels: u16,
        pub w_reserved1: u16,
    }

    #[repr(C)]
    pub struct WAVEFORMATEX {
        pub w_format_tag: u16,
        pub n_channels: u16,
        pub n_samples_per_sec: u32,
        pub n_avg_bytes_per_sec: u32,
        pub n_block_align: u16,
        pub w_bits_per_sample: u16,
        pub cb_size: u16,
    }

    #[repr(C)]
    pub struct WAVEHDR {
        pub lp_data: *mut u8,
        pub dw_buffer_length: u32,
        pub dw_bytes_recorded: u32,
        pub dw_user: usize,
        pub dw_flags: u32,
        pub dw_loops: u32,
        pub lp_next: *mut WAVEHDR,
        pub reserved: usize,
    }

    #[link(name = "winmm")]
    extern "system" {
        pub fn waveInGetNumDevs() -> u32;
        pub fn waveInGetDevCapsW(u_device_id: usize, pwic: *mut WAVEINCAPSW, cbwic: u32) -> u32;
        pub fn waveInOpen(
            phwi: *mut *mut c_void,
            u_device_id: u32,
            pwfx: *const WAVEFORMATEX,
            dw_callback: usize,
            dw_instance: usize,
            fdw_open: u32,
        ) -> u32;
        pub fn waveInPrepareHeader(hwi: *mut c_void, pwh: *mut WAVEHDR, cbwh: u32) -> u32;
        pub fn waveInUnprepareHeader(hwi: *mut c_void, pwh: *mut WAVEHDR, cbwh: u32) -> u32;
        pub fn waveInAddBuffer(hwi: *mut c_void, pwh: *mut WAVEHDR, cbwh: u32) -> u32;
        pub fn waveInStart(hwi: *mut c_void) -> u32;
        pub fn waveInStop(hwi: *mut c_void) -> u32;
        pub fn waveInReset(hwi: *mut c_void) -> u32;
        pub fn waveInClose(hwi: *mut c_void) -> u32;
        #[allow(dead_code)]
        pub fn PlaySoundW(psz_sound: *const u8, hmod: *mut c_void, fdw_sound: u32) -> i32;
    }

    pub fn list_devices() -> Vec<MicDevice> {
        let mut out = vec![MicDevice {
            id: -1,
            name: "Default Windows Microphone".to_string(),
            channels: 1,
        }];
        unsafe {
            let count = waveInGetNumDevs();
            for i in 0..count {
                let mut caps: WAVEINCAPSW = std::mem::zeroed();
                let rc = waveInGetDevCapsW(
                    i as usize,
                    &mut caps,
                    std::mem::size_of::<WAVEINCAPSW>() as u32,
                );
                if rc == 0 {
                    let end = caps.sz_pname.iter().position(|&c| c == 0).unwrap_or(32);
                    let name = String::from_utf16_lossy(&caps.sz_pname[..end]).trim().to_string();
                    out.push(MicDevice {
                        id: i as i32,
                        name: if name.is_empty() { format!("Microphone {}", i) } else { name },
                        channels: caps.w_channels,
                    });
                }
            }
        }
        out
    }

    pub fn record_loop(
        device_id: i32,
        stop_flag: Arc<AtomicBool>,
        samples_out: Arc<Mutex<Vec<i16>>>,
        level_bits: Arc<AtomicU32>,
        peak_bits: Arc<AtomicU32>,
    ) -> Result<(), String> {
        unsafe {
            let dev = if device_id < 0 { WAVE_MAPPER } else { device_id as u32 };
            let fmt = WAVEFORMATEX {
                w_format_tag: WAVE_FORMAT_PCM,
                n_channels: CHANNELS,
                n_samples_per_sec: SAMPLE_RATE,
                n_avg_bytes_per_sec: SAMPLE_RATE * 2,
                n_block_align: 2,
                w_bits_per_sample: BITS_PER_SAMPLE,
                cb_size: 0,
            };
            let mut hwi: *mut c_void = std::ptr::null_mut();
            let rc = waveInOpen(&mut hwi, dev, &fmt, 0, 0, 0);
            if rc != 0 || hwi.is_null() {
                return Err(format!("Could not open microphone (WinMM error {})", rc));
            }

            // 4 rolling 100ms buffers (1600 samples = 3200 bytes each)
            const NUM_BUFS: usize = 4;
            const BUF_BYTES: usize = 3200;
            let mut backing: Vec<Vec<u8>> = (0..NUM_BUFS).map(|_| vec![0u8; BUF_BYTES]).collect();
            let mut headers: Vec<Box<WAVEHDR>> = (0..NUM_BUFS)
                .map(|i| {
                    Box::new(WAVEHDR {
                        lp_data: backing[i].as_mut_ptr(),
                        dw_buffer_length: BUF_BYTES as u32,
                        dw_bytes_recorded: 0,
                        dw_user: i,
                        dw_flags: 0,
                        dw_loops: 0,
                        lp_next: std::ptr::null_mut(),
                        reserved: 0,
                    })
                })
                .collect();

            let hdr_size = std::mem::size_of::<WAVEHDR>() as u32;
            for hdr in headers.iter_mut() {
                let p: *mut WAVEHDR = &mut **hdr;
                waveInPrepareHeader(hwi, p, hdr_size);
                waveInAddBuffer(hwi, p, hdr_size);
            }

            let start_rc = waveInStart(hwi);
            if start_rc != 0 {
                waveInReset(hwi);
                for hdr in headers.iter_mut() {
                    let p: *mut WAVEHDR = &mut **hdr;
                    waveInUnprepareHeader(hwi, p, hdr_size);
                }
                waveInClose(hwi);
                return Err(format!("waveInStart failed ({})", start_rc));
            }

            let started = Instant::now();
            while !stop_flag.load(Ordering::Relaxed)
                && started.elapsed() < Duration::from_secs(MAX_RECORD_SECS)
            {
                let mut got_any = false;
                for hdr in headers.iter_mut() {
                    if (hdr.dw_flags & WHDR_DONE) != 0 {
                        got_any = true;
                        let nbytes = (hdr.dw_bytes_recorded as usize).min(BUF_BYTES);
                        let nsamples = nbytes / 2;
                        if nsamples > 0 {
                            let idx = hdr.dw_user;
                            let mut chunk = Vec::with_capacity(nsamples);
                            for s in 0..nsamples {
                                let lo = backing[idx][s * 2];
                                let hi = backing[idx][s * 2 + 1];
                                chunk.push(i16::from_le_bytes([lo, hi]));
                            }
                            let rms = compute_rms(&chunk);
                            level_bits.store(rms.to_bits(), Ordering::Relaxed);
                            let prev_peak = f32::from_bits(peak_bits.load(Ordering::Relaxed));
                            if rms > prev_peak {
                                peak_bits.store(rms.to_bits(), Ordering::Relaxed);
                            }
                            if let Ok(mut guard) = samples_out.lock() {
                                guard.extend_from_slice(&chunk);
                            }
                        }
                        if !stop_flag.load(Ordering::Relaxed) {
                            hdr.dw_bytes_recorded = 0;
                            hdr.dw_flags &= !WHDR_DONE;
                            let p: *mut WAVEHDR = &mut **hdr;
                            waveInAddBuffer(hwi, p, hdr_size);
                        }
                    }
                }
                if !got_any {
                    std::thread::sleep(Duration::from_millis(12));
                }
            }

            waveInStop(hwi);
            waveInReset(hwi);
            // Drain any remaining recorded bytes before unpreparing
            for hdr in headers.iter_mut() {
                let nbytes = (hdr.dw_bytes_recorded as usize).min(BUF_BYTES);
                if (hdr.dw_flags & WHDR_DONE) != 0 && nbytes >= 2 {
                    let idx = hdr.dw_user;
                    let nsamples = nbytes / 2;
                    if let Ok(mut guard) = samples_out.lock() {
                        for s in 0..nsamples {
                            let lo = backing[idx][s * 2];
                            let hi = backing[idx][s * 2 + 1];
                            guard.push(i16::from_le_bytes([lo, hi]));
                        }
                    }
                }
                let p: *mut WAVEHDR = &mut **hdr;
                waveInUnprepareHeader(hwi, p, hdr_size);
            }
            waveInClose(hwi);
            Ok(())
        }
    }

    #[allow(dead_code)]
    pub fn play_wav_memory(wav_bytes: Vec<u8>) -> Result<(), String> {
        if wav_bytes.len() < 44 {
            return Err("Invalid WAV audio payload".to_string());
        }
        let mut guard = ACTIVE_PLAYBACK_WAV.lock().unwrap();
        unsafe {
            PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
        }
        *guard = wav_bytes;
        let ptr = guard.as_ptr();
        let ok = unsafe { PlaySoundW(ptr, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT) };
        if ok == 0 {
            Err("Windows PlaySoundW failed".to_string())
        } else {
            Ok(())
        }
    }

    #[allow(dead_code)]
    pub fn stop_playback() {
        let _guard = ACTIVE_PLAYBACK_WAV.lock().unwrap();
        unsafe {
            PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
        }
    }
}

pub fn list_microphones() -> Vec<MicDevice> {
    #[cfg(windows)]
    {
        winmm::list_devices()
    }
    #[cfg(not(windows))]
    {
        host_audio::list_inputs()
    }
}

#[cfg(not(windows))]
pub fn capture_handsfree_chunks<F>(device_id: i32, gen: u64, on_chunk: F) -> Result<(), String>
where
    F: FnMut(&[i16]),
{
    host_audio::capture_chunks(device_id, gen, on_chunk)
}

#[allow(dead_code)]
pub fn play_wav_native(wav_bytes: Vec<u8>) -> Result<(), String> {
    #[cfg(windows)]
    {
        play_wav_with_output(wav_bytes, None, None).map(|_| ())
    }
    #[cfg(not(windows))]
    {
        play_wav_with_output(wav_bytes, None, None).map(|_| ())
    }
}

pub fn stop_speaking() {
    crate::aec::on_playback_stopped();
    #[cfg(windows)]
    {
        waveout::stop();
    }
    #[cfg(not(windows))]
    {
        PLAY_GEN.fetch_add(1, Ordering::SeqCst);
        IS_SPEAKING.store(false, Ordering::SeqCst);
        SPEAKING_ENDED_MS.store(epoch_ms(), Ordering::SeqCst);
    }
}

pub fn start_recording() -> Result<MicStatus, String> {
    crate::handsfree::set_manual_yield(true);
    stop_speaking();
    let mut guard = ACTIVE_REC.lock().unwrap();
    if guard.is_some() {
        return Ok(MicStatus {
            recording: true,
            level: 0.0,
            elapsed_ms: 0,
            selected_mic_id: get_selected_mic(),
        });
    }

    let device_id = get_selected_mic();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let samples = Arc::new(Mutex::new(Vec::<i16>::with_capacity(SAMPLE_RATE as usize * 8)));
    let level_bits = Arc::new(AtomicU32::new(0));
    let peak_bits = Arc::new(AtomicU32::new(0));

    #[cfg(windows)]
    let worker = {
        let sf = stop_flag.clone();
        let smp = samples.clone();
        let lvl = level_bits.clone();
        let pk = peak_bits.clone();
        Some(std::thread::spawn(move || {
            winmm::record_loop(device_id, sf, smp, lvl, pk)
        }))
    };
    #[cfg(not(windows))]
    let worker = {
        let sf = stop_flag.clone();
        let smp = samples.clone();
        let lvl = level_bits.clone();
        let pk = peak_bits.clone();
        Some(std::thread::spawn(move || {
            host_audio::record_loop(device_id, sf, smp, lvl, pk)
        }))
    };

    *guard = Some(RecordingSession {
        stop_flag,
        samples,
        level_bits,
        peak_bits,
        started_at: Instant::now(),
        worker,
    });

    Ok(MicStatus {
        recording: true,
        level: 0.0,
        elapsed_ms: 0,
        selected_mic_id: device_id,
    })
}

pub fn cancel_recording() {
    defer_resume_hf();
    let sess = ACTIVE_REC.lock().unwrap().take();
    if let Some(mut s) = sess {
        s.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = s.worker.take() {
            let _ = h.join();
        }
    }
}

pub fn get_mic_status() -> MicStatus {
    let guard = ACTIVE_REC.lock().unwrap();
    if let Some(s) = guard.as_ref() {
        MicStatus {
            recording: true,
            level: f32::from_bits(s.level_bits.load(Ordering::Relaxed)),
            elapsed_ms: s.started_at.elapsed().as_millis() as u64,
            selected_mic_id: get_selected_mic(),
        }
    } else {
        MicStatus {
            recording: false,
            level: 0.0,
            elapsed_ms: 0,
            selected_mic_id: get_selected_mic(),
        }
    }
}

static WHISPER_CLIENT: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

struct ManualYieldGuard;
impl Drop for ManualYieldGuard {
    fn drop(&mut self) {
        crate::handsfree::set_manual_yield(false);
    }
}

async fn transcribe_configured_stt(wav_bytes: &[u8]) -> Result<String, String> {
    let Some(url) = crate::integrations::stt_url(&crate::data_dir()) else {
        return Err(crate::integrations::NOT_CONFIGURED.to_string());
    };
    let resp = WHISPER_CLIENT
        .post(&url)
        .header("Content-Type", "audio/wav")
        .body(wav_bytes.to_vec())
        .send()
        .await
        .map_err(|e| format!("Speech-to-text unreachable: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("Speech-to-text HTTP {}", resp.status().as_u16()));
    }
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|_| "Invalid speech-to-text JSON".to_string())?;
    Ok(v.get("text")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string())
}

#[cfg(windows)]
fn transcribe_windows_speech_fallback(wav_bytes: &[u8]) -> Result<String, String> {
    let tmp = std::env::temp_dir().join(format!("barycenter_stt_{}.wav", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, wav_bytes).map_err(|e| e.to_string())?;
    let ps = format!(
        "Add-Type -AssemblyName System.Speech; \
         $r = New-Object System.Speech.Recognition.SpeechRecognitionEngine; \
         $r.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar)); \
         $r.SetInputToWaveFile('{}'); \
         $parts = @(); \
         while ($true) {{ $res = $r.Recognize(); if (-not $res) {{ break }}; $parts += $res.Text }}; \
         $r.Dispose(); \
         Write-Output ($parts -join ' ')",
        tmp.to_string_lossy().replace('\'', "''")
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = std::fs::remove_file(&tmp);
    let out = out.map_err(|e| format!("Windows Speech fallback failed: {}", e))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub async fn stop_and_transcribe() -> Result<TranscribeResult, String> {
    let _yield_guard = ManualYieldGuard;
    let sess = ACTIVE_REC
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| "Not currently recording".to_string())?;

    sess.stop_flag.store(true, Ordering::Relaxed);
    let duration_ms = sess.started_at.elapsed().as_millis() as u64;
    let peak_rms = f32::from_bits(sess.peak_bits.load(Ordering::Relaxed));

    if let Some(h) = sess.worker {
        match tokio::task::spawn_blocking(move || h.join()).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => return Err(e),
            Ok(Err(_)) => return Err("Microphone capture thread panicked".to_string()),
            Err(e) => return Err(format!("Failed to join microphone capture thread: {}", e)),
        }
    }

    let samples = sess.samples.lock().unwrap().clone();
    if samples.len() < 2400 {
        return Err("Recording too short — hold/speak for at least a fraction of a second.".to_string());
    }
    let wav = build_wav_16k_mono(&samples);
    let stt_start = Instant::now();
    let stt_configured = crate::integrations::stt_url(&crate::data_dir()).is_some();
    let result = if stt_configured {
        match transcribe_configured_stt(&wav).await {
            Ok(text) => Ok(TranscribeResult {
                text,
                duration_ms,
                peak_rms,
                engine: "Configured local STT".to_string(),
                stt_ms: stt_start.elapsed().as_millis() as u64,
            }),
            Err(stt_err) => {
                #[cfg(windows)]
                {
                    let wav_clone = wav.clone();
                    let fallback = tokio::task::spawn_blocking(move || {
                        transcribe_windows_speech_fallback(&wav_clone)
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                    match fallback {
                        Ok(text) => Ok(TranscribeResult {
                            text,
                            duration_ms,
                            peak_rms,
                            engine: "Windows Speech (offline fallback)".to_string(),
                            stt_ms: stt_start.elapsed().as_millis() as u64,
                        }),
                        Err(fb_err) => Err(format!("{} | {}", stt_err, fb_err)),
                    }
                }
                #[cfg(not(windows))]
                {
                    Err(stt_err)
                }
            }
        }
    } else {
        #[cfg(windows)]
        {
            let wav_clone = wav.clone();
            let fallback = tokio::task::spawn_blocking(move || {
                transcribe_windows_speech_fallback(&wav_clone)
            })
            .await
            .map_err(|e| e.to_string())?;
            match fallback {
                Ok(text) if !text.trim().is_empty() => Ok(TranscribeResult {
                    text,
                    duration_ms,
                    peak_rms,
                    engine: "Windows Speech".to_string(),
                    stt_ms: stt_start.elapsed().as_millis() as u64,
                }),
                Ok(_) => Err("Speech-to-text is not configured. Add a local Whisper URL in Settings.".to_string()),
                Err(_) => Err("Speech-to-text is not configured. Add a local Whisper URL in Settings.".to_string()),
            }
        }
        #[cfg(not(windows))]
        {
            Err("Speech-to-text is not configured. Add a local Whisper URL in Settings.".to_string())
        }
    };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_yield_guard_always_resumes_handsfree() {
        crate::handsfree::set_manual_yield(true);
        {
            let _g = ManualYieldGuard;
        }
        // Dropping ManualYieldGuard clears manual yield without panicking.
        crate::handsfree::set_manual_yield(false);
    }

    #[test]
    fn wav_header_is_valid_16k_mono_pcm() {
        let samples = vec![0i16; 1600];
        let wav = build_wav_16k_mono(&samples);
        assert_eq!(wav.len(), 44 + 3200);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]), 16_000);
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
    }

    #[test]
    fn rms_calculation_bounds() {
        assert_eq!(compute_rms(&[]), 0.0);
        assert_eq!(compute_rms(&[0, 0, 0]), 0.0);
        let loud = compute_rms(&[16384, -16384, 16384, -16384]);
        assert!(loud > 0.45 && loud < 0.55);
    }
}

// ---------- Audio output: device selection + volume (native WinMM waveOut, 0% GPU) ----------

#[derive(Debug, Clone, Serialize)]
pub struct AudioOutputDevice {
    pub id: i32, // -1 = Default Windows Output (WAVE_MAPPER)
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioOutputSettings {
    #[serde(default)]
    pub audio_output_id: Option<i32>,
    #[serde(default = "default_output_volume")]
    pub audio_output_volume: f32,
}

fn default_output_volume() -> f32 {
    0.85
}

impl Default for AudioOutputSettings {
    fn default() -> Self {
        Self {
            audio_output_id: None,
            audio_output_volume: 0.85,
        }
    }
}

static OUTPUT_ID: Lazy<Mutex<i32>> = Lazy::new(|| Mutex::new(-1));
static OUTPUT_VOLUME_BITS: AtomicU32 = AtomicU32::new(0x3f59_999a); // 0.85f32
static IS_SPEAKING: AtomicBool = AtomicBool::new(false);
static SPEAKING_ENDED_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn is_speaking() -> bool {
    IS_SPEAKING.load(Ordering::SeqCst)
}

pub fn speaking_ended_ms_ago() -> u64 {
    let ended = SPEAKING_ENDED_MS.load(Ordering::SeqCst);
    if ended == 0 {
        return u64::MAX;
    }
    epoch_ms().saturating_sub(ended)
}

pub async fn transcribe_wav_bytes(wav: &[u8]) -> Result<String, String> {
    if crate::integrations::stt_url(&crate::data_dir()).is_some() {
        match transcribe_configured_stt(wav).await {
            Ok(t) => return Ok(t),
            Err(stt_err) => {
                #[cfg(windows)]
                {
                    let wav_clone = wav.to_vec();
                    return tokio::task::spawn_blocking(move || transcribe_windows_speech_fallback(&wav_clone))
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|fb| format!("{} | {}", stt_err, fb));
                }
                #[cfg(not(windows))]
                {
                    return Err(stt_err);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        let wav_clone = wav.to_vec();
        tokio::task::spawn_blocking(move || transcribe_windows_speech_fallback(&wav_clone))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        Err(crate::integrations::NOT_CONFIGURED.to_string())
    }
}
static PLAY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn clamp_volume(v: f32) -> f32 {
    if v.is_nan() {
        0.85
    } else {
        v.clamp(0.0, 1.0)
    }
}

fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.json")
}

fn read_config_root(data_dir: &Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(config_path(data_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub fn load_audio_output_config(data_dir: &Path) {
    let root = read_config_root(data_dir);
    let cfg: AudioOutputSettings = serde_json::from_value(serde_json::Value::Object(root)).unwrap_or_default();
    *OUTPUT_ID.lock().unwrap() = cfg.audio_output_id.unwrap_or(-1);
    OUTPUT_VOLUME_BITS.store(clamp_volume(cfg.audio_output_volume).to_bits(), Ordering::SeqCst);
}

pub fn get_audio_output_settings() -> AudioOutputSettings {
    AudioOutputSettings {
        audio_output_id: Some(*OUTPUT_ID.lock().unwrap()),
        audio_output_volume: f32::from_bits(OUTPUT_VOLUME_BITS.load(Ordering::SeqCst)),
    }
}

pub fn set_audio_output_settings(
    data_dir: &Path,
    output_device_id: Option<i32>,
    volume: Option<f32>,
) -> AudioOutputSettings {
    if let Some(id) = output_device_id {
        *OUTPUT_ID.lock().unwrap() = if id < 0 { -1 } else { id };
    }
    if let Some(v) = volume {
        OUTPUT_VOLUME_BITS.store(clamp_volume(v).to_bits(), Ordering::SeqCst);
    }
    let cur = get_audio_output_settings();
    let _ = std::fs::create_dir_all(data_dir);
    let mut root = read_config_root(data_dir);
    root.insert("audio_output_id".into(), serde_json::json!(cur.audio_output_id));
    root.insert("audio_output_volume".into(), serde_json::json!(cur.audio_output_volume));
    if let Ok(s) = serde_json::to_string_pretty(&serde_json::Value::Object(root)) {
        let _ = std::fs::write(config_path(data_dir), s);
    }
    cur
}

#[derive(Debug, Clone)]
pub struct ParsedWav {
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub data_offset: usize,
    pub data_len: usize,
}

pub fn parse_wav(bytes: &[u8]) -> Result<ParsedWav, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Not a RIFF/WAVE file".to_string());
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    let mut data: Option<(usize, usize)> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            let tag = u16::from_le_bytes([bytes[body], bytes[body + 1]]);
            let ch = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
            let sr = u32::from_le_bytes([bytes[body + 4], bytes[body + 5], bytes[body + 6], bytes[body + 7]]);
            let bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            fmt = Some((tag, ch, sr, bits));
        } else if id == b"data" {
            let avail = bytes.len() - body;
            data = Some((body, size.min(avail)));
            break;
        }
        pos = body + size + (size & 1);
    }
    let (format_tag, channels, sample_rate, bits_per_sample) =
        fmt.ok_or_else(|| "WAV missing fmt chunk".to_string())?;
    let (data_offset, data_len) = data.ok_or_else(|| "WAV missing data chunk".to_string())?;
    Ok(ParsedWav {
        format_tag,
        channels,
        sample_rate,
        bits_per_sample,
        data_offset,
        data_len,
    })
}

pub fn build_wav_pcm16(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let ch = channels.max(1);
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let block_align = ch * 2;
    let byte_rate = sample_rate * block_align as u32;

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&ch.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    buf
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct MasterStats {
    pub before_rms_dbfs: f64,
    pub after_rms_dbfs: f64,
    pub trimmed_lead_ms: u64,
    pub trimmed_tail_ms: u64,
    pub gain_db: f64,
    pub peak_after: f64,
}

fn soft_limit(x: f64) -> f64 {
    const KNEE: f64 = 0.841_395_141_645_195; // -1.5 dBFS
    const CEIL: f64 = 0.985;
    let ax = x.abs();
    if ax <= KNEE {
        x
    } else {
        let range = CEIL - KNEE;
        let excess = (ax - KNEE) / range;
        x.signum() * (KNEE + range * excess.tanh())
    }
}

fn active_speech_rms_f64(samples: &[f64], channels: usize, sample_rate: u32) -> f64 {
    let ch = channels.max(1);
    let total_frames = samples.len() / ch;
    if total_frames == 0 {
        return 0.0;
    }
    let win_frames = ((sample_rate as usize) / 100).max(1); // 10 ms windows
    let gate_sq = 0.005_623_413_251_903_491_f64.powi(2); // -45 dBFS
    let mut active_sum_sq = 0.0f64;
    let mut active_count = 0usize;
    let mut all_sum_sq = 0.0f64;
    let mut all_count = 0usize;

    let mut frame = 0usize;
    while frame < total_frames {
        let end = (frame + win_frames).min(total_frames);
        let slice = &samples[frame * ch..end * ch];
        let mut w_sq = 0.0f64;
        for &v in slice {
            w_sq += v * v;
        }
        all_sum_sq += w_sq;
        all_count += slice.len();
        if !slice.is_empty() && (w_sq / slice.len() as f64) >= gate_sq {
            active_sum_sq += w_sq;
            active_count += slice.len();
        }
        frame = end;
    }
    if active_count > 0 {
        (active_sum_sq / active_count as f64).sqrt()
    } else if all_count > 0 {
        (all_sum_sq / all_count as f64).sqrt()
    } else {
        0.0
    }
}

/// Fast PCM 16-bit WAV post-processor for TTS:
/// 1) Trims leading silence (< -42 dBFS, keeping 10ms fade-in) & trailing silence (keeping 35ms tail + 10ms fade-out)
/// 2) Normalizes active speech RMS to -16.5 dBFS (capped at +16 dB max gain)
/// 3) Applies a smooth tanh soft peak limiter above -1.5 dBFS (zero harsh clipping)
pub fn master_tts_wav(wav: &[u8]) -> Result<(Vec<u8>, MasterStats), String> {
    let info = parse_wav(wav)?;
    if info.format_tag != 1 || info.bits_per_sample != 16 || info.channels == 0 || info.sample_rate == 0 {
        return Ok((wav.to_vec(), MasterStats::default()));
    }
    let pcm = &wav[info.data_offset..info.data_offset + info.data_len];
    let ch = info.channels as usize;
    let sr = info.sample_rate;
    let total_samples = pcm.len() / 2;
    let total_frames = total_samples / ch;
    if total_frames == 0 {
        return Ok((wav.to_vec(), MasterStats::default()));
    }

    let mut samples_f64 = Vec::with_capacity(total_frames * ch);
    for &chunk in pcm[..total_frames * ch * 2].as_chunks::<2>().0 {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]);
        samples_f64.push(s as f64 / 32768.0);
    }

    // 1. Silence trimming in 5 ms windows (-42 dBFS = 0.00794328)
    let win_frames = ((sr as usize) / 200).max(1);
    let silence_thresh_sq = 0.007_943_282_347_242_814_f64.powi(2);
    let mut first_active_frame: Option<usize> = None;
    let mut last_active_frame: usize = 0;

    let mut frame = 0usize;
    while frame < total_frames {
        let end = (frame + win_frames).min(total_frames);
        let slice = &samples_f64[frame * ch..end * ch];
        let mean_sq = if slice.is_empty() {
            0.0
        } else {
            slice.iter().map(|&v| v * v).sum::<f64>() / slice.len() as f64
        };
        if mean_sq >= silence_thresh_sq {
            if first_active_frame.is_none() {
                first_active_frame = Some(frame);
            }
            last_active_frame = end;
        }
        frame = end;
    }

    let (trim_start, trim_end) = match first_active_frame {
        Some(first) => {
            let lead_pad = ((sr as usize) * 10 / 1000).max(1); // 10 ms lead pad
            let tail_pad = ((sr as usize) * 35 / 1000).max(1); // 35 ms natural tail
            let s = first.saturating_sub(lead_pad);
            let e = (last_active_frame + tail_pad).min(total_frames);
            (s, e.max(s))
        }
        None => {
            // Pure silence: keep unchanged
            return Ok((wav.to_vec(), MasterStats::default()));
        }
    };

    let trimmed_lead_ms = (trim_start as u64 * 1000) / sr as u64;
    let trimmed_tail_ms = (total_frames.saturating_sub(trim_end) as u64 * 1000) / sr as u64;
    let mut trimmed = samples_f64[trim_start * ch..trim_end * ch].to_vec();
    let out_frames = trimmed.len() / ch;

    // 2. Active speech RMS normalization to -16.5 dBFS (max +16 dB gain)
    let before_rms = active_speech_rms_f64(&trimmed, ch, sr);
    let before_rms_dbfs = if before_rms > 1e-9 { 20.0 * before_rms.log10() } else { -120.0 };
    const TARGET_RMS: f64 = 0.149_623_565_609_443_34; // 10^(-16.5 / 20)
    const MAX_GAIN: f64 = 6.309_573_444_801_933; // +16 dB
    const MIN_GAIN: f64 = 0.25; // -12 dB
    let gain = if before_rms > 1e-6 {
        (TARGET_RMS / before_rms).clamp(MIN_GAIN, MAX_GAIN)
    } else {
        1.0
    };
    let gain_db = 20.0 * gain.log10();

    // 3. Apply gain + soft peak limiter + 10ms fade-in/out ramps
    let fade_frames = ((sr as usize) * 10 / 1000).min(out_frames / 2);
    let mut peak_after = 0.0f64;
    for f in 0..out_frames {
        let env = if fade_frames > 0 && f < fade_frames {
            f as f64 / fade_frames as f64
        } else if fade_frames > 0 && f >= out_frames - fade_frames {
            (out_frames - 1 - f) as f64 / fade_frames as f64
        } else {
            1.0
        };
        for c in 0..ch {
            let idx = f * ch + c;
            let limited = soft_limit(trimmed[idx] * gain) * env;
            peak_after = peak_after.max(limited.abs());
            trimmed[idx] = limited;
        }
    }

    let after_rms = active_speech_rms_f64(&trimmed, ch, sr);
    let after_rms_dbfs = if after_rms > 1e-9 { 20.0 * after_rms.log10() } else { -120.0 };

    let out_i16: Vec<i16> = trimmed
        .iter()
        .map(|&v| (v * 32767.0).round().clamp(-32768.0, 32767.0) as i16)
        .collect();
    let out_wav = build_wav_pcm16(sr, info.channels, &out_i16);

    Ok((
        out_wav,
        MasterStats {
            before_rms_dbfs,
            after_rms_dbfs,
            trimmed_lead_ms,
            trimmed_tail_ms,
            gain_db,
            peak_after,
        },
    ))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn scale_pcm16(pcm: &mut [u8], volume: f32) {
    let v = clamp_volume(volume);
    for s in pcm.as_chunks_mut::<2>().0 {
        let sample = i16::from_le_bytes([s[0], s[1]]) as f32;
        let scaled = (sample * v).round().clamp(-32768.0, 32767.0) as i16;
        let b = scaled.to_le_bytes();
        s[0] = b[0];
        s[1] = b[1];
    }
}

pub fn make_chime_wav() -> Vec<u8> {
    let sr = 24_000u32;
    let mut samples: Vec<i16> = Vec::new();
    for (freq, secs) in [(440.0f32, 0.32f32), (660.0f32, 0.42f32)] {
        let n = (sr as f32 * secs) as usize;
        for i in 0..n {
            let t = i as f32 / sr as f32;
            let env = ((i as f32 / n as f32) * std::f32::consts::PI).sin().max(0.0);
            samples.push(((t * freq * 2.0 * std::f32::consts::PI).sin() * env * 0.45 * 32767.0) as i16);
        }
    }
    build_wav_pcm16(sr, 1, &samples)
}

pub fn begin_playback_session() -> u64 {
    PLAY_GEN.fetch_add(1, Ordering::SeqCst) + 1
}

pub fn is_playback_session_active(session_gen: u64) -> bool {
    PLAY_GEN.load(Ordering::SeqCst) == session_gen
}

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms)]
mod waveout {
    use super::*;
    use std::collections::VecDeque;
    use std::ffi::c_void;

    const WAVE_MAPPER: u32 = 0xFFFF_FFFF;
    const WHDR_DONE: u32 = 0x0000_0001;

    #[repr(C)]
    struct WAVEOUTCAPSW {
        w_mid: u16,
        w_pid: u16,
        v_driver_version: u32,
        sz_pname: [u16; 32],
        dw_formats: u32,
        w_channels: u16,
        w_reserved1: u16,
        dw_support: u32,
    }

    #[repr(C)]
    struct WAVEFORMATEX {
        w_format_tag: u16,
        n_channels: u16,
        n_samples_per_sec: u32,
        n_avg_bytes_per_sec: u32,
        n_block_align: u16,
        w_bits_per_sample: u16,
        cb_size: u16,
    }

    #[repr(C)]
    struct WAVEHDR {
        lp_data: *mut u8,
        dw_buffer_length: u32,
        dw_bytes_recorded: u32,
        dw_user: usize,
        dw_flags: u32,
        dw_loops: u32,
        lp_next: *mut WAVEHDR,
        reserved: usize,
    }

    #[link(name = "winmm")]
    extern "system" {
        fn waveOutGetNumDevs() -> u32;
        fn waveOutGetDevCapsW(id: usize, caps: *mut WAVEOUTCAPSW, cb: u32) -> u32;
        fn waveOutOpen(
            phwo: *mut *mut c_void,
            device_id: u32,
            pwfx: *const WAVEFORMATEX,
            callback: usize,
            instance: usize,
            flags: u32,
        ) -> u32;
        fn waveOutPrepareHeader(hwo: *mut c_void, pwh: *mut WAVEHDR, cb: u32) -> u32;
        fn waveOutUnprepareHeader(hwo: *mut c_void, pwh: *mut WAVEHDR, cb: u32) -> u32;
        fn waveOutWrite(hwo: *mut c_void, pwh: *mut WAVEHDR, cb: u32) -> u32;
        fn waveOutReset(hwo: *mut c_void) -> u32;
        fn waveOutClose(hwo: *mut c_void) -> u32;
    }

    pub fn list_outputs() -> Vec<AudioOutputDevice> {
        let mut out = vec![AudioOutputDevice {
            id: -1,
            name: "Default Windows Output".to_string(),
        }];
        unsafe {
            let n = waveOutGetNumDevs();
            for i in 0..n {
                let mut caps: WAVEOUTCAPSW = std::mem::zeroed();
                if waveOutGetDevCapsW(i as usize, &mut caps, std::mem::size_of::<WAVEOUTCAPSW>() as u32) == 0 {
                    let end = caps.sz_pname.iter().position(|&c| c == 0).unwrap_or(32);
                    let name = String::from_utf16_lossy(&caps.sz_pname[..end]).trim().to_string();
                    out.push(AudioOutputDevice {
                        id: i as i32,
                        name: if name.is_empty() { format!("Output {}", i) } else { name },
                    });
                }
            }
        }
        out
    }

    struct InFlightBuf {
        _pcm: Vec<u8>,
        hdr: Box<WAVEHDR>,
    }

    unsafe fn open_device(
        requested: u32,
        info: &ParsedWav,
    ) -> Result<(*mut c_void, i32), String> {
        let block_align = (info.channels * info.bits_per_sample / 8).max(1);
        let fmt = WAVEFORMATEX {
            w_format_tag: info.format_tag,
            n_channels: info.channels,
            n_samples_per_sec: info.sample_rate,
            n_avg_bytes_per_sec: info.sample_rate * block_align as u32,
            n_block_align: block_align,
            w_bits_per_sample: info.bits_per_sample,
            cb_size: 0,
        };
        let mut hwo: *mut c_void = std::ptr::null_mut();
        let mut opened = requested;
        let mut rc = waveOutOpen(&mut hwo, requested, &fmt, 0, 0, 0);
        if rc != 0 && requested != WAVE_MAPPER {
            opened = WAVE_MAPPER;
            rc = waveOutOpen(&mut hwo, WAVE_MAPPER, &fmt, 0, 0, 0);
        }
        if rc != 0 || hwo.is_null() {
            return Err(format!("Could not open audio output (WinMM error {})", rc));
        }
        Ok((hwo, if opened == WAVE_MAPPER { -1 } else { opened as i32 }))
    }

    unsafe fn cleanup_handle(hwo: *mut c_void, in_flight: &mut VecDeque<InFlightBuf>) {
        let hsz = std::mem::size_of::<WAVEHDR>() as u32;
        waveOutReset(hwo);
        while let Some(mut item) = in_flight.pop_front() {
            let ph: *mut WAVEHDR = &mut *item.hdr;
            waveOutUnprepareHeader(hwo, ph, hsz);
        }
        waveOutClose(hwo);
    }

    /// Persistent ordered gapless playback worker: opens waveOut once per format and queues
    /// incoming WAV buffers back-to-back onto the same handle for 0ms handoff between chunks.
    pub fn spawn_queue_player(
        session_gen: u64,
        device_id: i32,
        volume: f32,
        rx: std::sync::mpsc::Receiver<Vec<u8>>,
        done_tx: tokio::sync::oneshot::Sender<()>,
        on_done: Option<Box<dyn FnOnce() + Send>>,
    ) {
        let requested = if device_id < 0 { WAVE_MAPPER } else { device_id as u32 };
        std::thread::spawn(move || {
            let mut hwo: *mut c_void = std::ptr::null_mut();
            let mut cur_fmt: Option<(u16, u16, u32, u16)> = None;
            let mut in_flight: VecDeque<InFlightBuf> = VecDeque::new();
            let mut rx_closed = false;
            let mut ever_played = false;
            let hsz = std::mem::size_of::<WAVEHDR>() as u32;

            unsafe {
                loop {
                    if PLAY_GEN.load(Ordering::SeqCst) != session_gen {
                        break;
                    }

                    // Drain all queued WAVs immediately into WinMM's multi-buffer queue
                    while !rx_closed {
                        match rx.try_recv() {
                            Ok(wav) => {
                                if PLAY_GEN.load(Ordering::SeqCst) != session_gen {
                                    break;
                                }
                                let Ok(info) = parse_wav(&wav) else {
                                    continue;
                                };
                                if info.format_tag != 1 || info.data_len == 0 {
                                    continue;
                                }
                                let want_fmt = (info.format_tag, info.channels, info.sample_rate, info.bits_per_sample);
                                if cur_fmt != Some(want_fmt) {
                                    // Wait for previous format's buffers to drain before reopening
                                    if !hwo.is_null() {
                                        while !in_flight.is_empty() && PLAY_GEN.load(Ordering::SeqCst) == session_gen {
                                            if let Some(mut item) = in_flight.pop_front_if(|front| (front.hdr.dw_flags & WHDR_DONE) != 0) {
                                                waveOutUnprepareHeader(hwo, &mut *item.hdr, hsz);
                                                continue;
                                            }
                                            std::thread::sleep(Duration::from_millis(10));
                                        }
                                        cleanup_handle(hwo, &mut in_flight);
                                        hwo = std::ptr::null_mut();
                                        cur_fmt = None;
                                    }
                                    if PLAY_GEN.load(Ordering::SeqCst) != session_gen {
                                        break;
                                    }
                                    match open_device(requested, &info) {
                                        Ok((handle, _opened)) => {
                                            hwo = handle;
                                            cur_fmt = Some(want_fmt);
                                        }
                                        Err(_) => continue,
                                    }
                                }

                                let mut pcm = wav[info.data_offset..info.data_offset + info.data_len].to_vec();
                                if info.bits_per_sample == 16 {
                                    scale_pcm16(&mut pcm, volume);
                                }
                                let mut hdr = Box::new(WAVEHDR {
                                    lp_data: pcm.as_mut_ptr(),
                                    dw_buffer_length: pcm.len() as u32,
                                    dw_bytes_recorded: 0,
                                    dw_user: 0,
                                    dw_flags: 0,
                                    dw_loops: 0,
                                    lp_next: std::ptr::null_mut(),
                                    reserved: 0,
                                });
                                let ph: *mut WAVEHDR = &mut *hdr;
                                if waveOutPrepareHeader(hwo, ph, hsz) == 0 && waveOutWrite(hwo, ph, hsz) == 0 {
                                    crate::aec::push_playback_pcm(&pcm, info.sample_rate, info.channels, info.bits_per_sample);
                                    IS_SPEAKING.store(true, Ordering::SeqCst);
                                    ever_played = true;
                                    in_flight.push_back(InFlightBuf { _pcm: pcm, hdr });
                                } else {
                                    waveOutUnprepareHeader(hwo, ph, hsz);
                                }
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                rx_closed = true;
                                break;
                            }
                        }
                    }

                    // Reap completed buffers
                    while let Some(mut item) = in_flight.pop_front_if(|front| (front.hdr.dw_flags & WHDR_DONE) != 0) {
                        if !hwo.is_null() {
                            waveOutUnprepareHeader(hwo, &mut *item.hdr, hsz);
                        }
                    }

                    if PLAY_GEN.load(Ordering::SeqCst) != session_gen {
                        break;
                    }
                    if rx_closed && in_flight.is_empty() {
                        break;
                    }

                    if in_flight.is_empty() && !rx_closed {
                        // Wait briefly for next synthesized chunk while staying responsive to stop_speaking()
                        match rx.recv_timeout(Duration::from_millis(15)) {
                            Ok(wav) => {
                                if PLAY_GEN.load(Ordering::SeqCst) != session_gen {
                                    break;
                                }
                                let Ok(info) = parse_wav(&wav) else {
                                    continue;
                                };
                                if info.format_tag != 1 || info.data_len == 0 {
                                    continue;
                                }
                                let want_fmt = (info.format_tag, info.channels, info.sample_rate, info.bits_per_sample);
                                if cur_fmt != Some(want_fmt) {
                                    if !hwo.is_null() {
                                        cleanup_handle(hwo, &mut in_flight);
                                        hwo = std::ptr::null_mut();
                                        cur_fmt = None;
                                    }
                                    match open_device(requested, &info) {
                                        Ok((handle, _opened)) => {
                                            hwo = handle;
                                            cur_fmt = Some(want_fmt);
                                        }
                                        Err(_) => continue,
                                    }
                                }
                                let mut pcm = wav[info.data_offset..info.data_offset + info.data_len].to_vec();
                                if info.bits_per_sample == 16 {
                                    scale_pcm16(&mut pcm, volume);
                                }
                                let mut hdr = Box::new(WAVEHDR {
                                    lp_data: pcm.as_mut_ptr(),
                                    dw_buffer_length: pcm.len() as u32,
                                    dw_bytes_recorded: 0,
                                    dw_user: 0,
                                    dw_flags: 0,
                                    dw_loops: 0,
                                    lp_next: std::ptr::null_mut(),
                                    reserved: 0,
                                });
                                let ph: *mut WAVEHDR = &mut *hdr;
                                if waveOutPrepareHeader(hwo, ph, hsz) == 0 && waveOutWrite(hwo, ph, hsz) == 0 {
                                    crate::aec::push_playback_pcm(&pcm, info.sample_rate, info.channels, info.bits_per_sample);
                                    IS_SPEAKING.store(true, Ordering::SeqCst);
                                    ever_played = true;
                                    in_flight.push_back(InFlightBuf { _pcm: pcm, hdr });
                                } else {
                                    waveOutUnprepareHeader(hwo, ph, hsz);
                                }
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                rx_closed = true;
                            }
                        }
                    } else {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }

                if !hwo.is_null() {
                    cleanup_handle(hwo, &mut in_flight);
                }
            }

            if PLAY_GEN.load(Ordering::SeqCst) == session_gen {
                IS_SPEAKING.store(false, Ordering::SeqCst);
                if ever_played {
                    SPEAKING_ENDED_MS.store(epoch_ms(), Ordering::SeqCst);
                }
            }
            if let Some(cb) = on_done {
                cb();
            }
            let _ = done_tx.send(());
        });
    }

    /// Starts single-WAV playback on a dedicated thread and returns the device actually opened.
    pub fn play(wav: Vec<u8>, device_id: i32, volume: f32) -> Result<i32, String> {
        let info = parse_wav(&wav)?;
        if info.format_tag != 1 {
            return Err(format!("Unsupported WAV format tag {}", info.format_tag));
        }
        let gen = begin_playback_session();
        let mut pcm = wav[info.data_offset..info.data_offset + info.data_len].to_vec();
        if info.bits_per_sample == 16 {
            scale_pcm16(&mut pcm, volume);
        }
        let requested = if device_id < 0 { WAVE_MAPPER } else { device_id as u32 };

        let (tx, rx) = std::sync::mpsc::channel::<Result<i32, String>>();
        std::thread::spawn(move || {
            unsafe {
                let (hwo, opened_id) = match open_device(requested, &info) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let mut pcm = pcm;
                let mut hdr = Box::new(WAVEHDR {
                    lp_data: pcm.as_mut_ptr(),
                    dw_buffer_length: pcm.len() as u32,
                    dw_bytes_recorded: 0,
                    dw_user: 0,
                    dw_flags: 0,
                    dw_loops: 0,
                    lp_next: std::ptr::null_mut(),
                    reserved: 0,
                });
                let hsz = std::mem::size_of::<WAVEHDR>() as u32;
                let ph: *mut WAVEHDR = &mut *hdr;
                if waveOutPrepareHeader(hwo, ph, hsz) != 0 || waveOutWrite(hwo, ph, hsz) != 0 {
                    waveOutReset(hwo);
                    waveOutUnprepareHeader(hwo, ph, hsz);
                    waveOutClose(hwo);
                    let _ = tx.send(Err("Audio output write failed".to_string()));
                    return;
                }
                crate::aec::push_playback_pcm(&pcm, info.sample_rate, info.channels, info.bits_per_sample);
                IS_SPEAKING.store(true, Ordering::SeqCst);
                let _ = tx.send(Ok(opened_id));
                loop {
                    if PLAY_GEN.load(Ordering::SeqCst) != gen {
                        waveOutReset(hwo);
                        break;
                    }
                    if ((*ph).dw_flags & WHDR_DONE) != 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(12));
                }
                waveOutReset(hwo);
                waveOutUnprepareHeader(hwo, ph, hsz);
                waveOutClose(hwo);
                if PLAY_GEN.load(Ordering::SeqCst) == gen {
                    IS_SPEAKING.store(false, Ordering::SeqCst);
                    SPEAKING_ENDED_MS.store(epoch_ms(), Ordering::SeqCst);
                }
                drop(pcm);
            }
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "Audio output did not start".to_string())?
    }

    pub fn stop() {
        PLAY_GEN.fetch_add(1, Ordering::SeqCst);
        IS_SPEAKING.store(false, Ordering::SeqCst);
        SPEAKING_ENDED_MS.store(epoch_ms(), Ordering::SeqCst);
        crate::aec::on_playback_stopped();
    }
}

pub fn list_audio_outputs() -> Vec<AudioOutputDevice> {
    #[cfg(windows)]
    {
        waveout::list_outputs()
    }
    #[cfg(not(windows))]
    {
        host_audio::list_outputs()
    }
}

/// Plays WAV using the given device/volume, or the persisted settings when None.
pub fn play_wav_with_output(wav: Vec<u8>, device_id: Option<i32>, volume: Option<f32>) -> Result<i32, String> {
    let cur = get_audio_output_settings();
    let dev = device_id.or(cur.audio_output_id).unwrap_or(-1);
    let vol = volume.map(clamp_volume).unwrap_or(cur.audio_output_volume);
    #[cfg(windows)]
    {
        waveout::play(wav, dev, vol)
    }
    #[cfg(not(windows))]
    {
        host_audio::play_wav(wav, dev, vol)
    }
}

// ---------- Streaming Clause-Pipelined TTS Session (Parallel Synth + Ordered Gapless Queue) ----------

#[derive(Debug, Clone, Default)]
pub struct StreamingTtsMetrics {
    pub first_chunk_tts_ms: Option<u64>,
    pub first_audio_ms: Option<u64>,
    pub total_chunks: usize,
}

pub struct StreamingTtsSession {
    session_gen: u64,
    chunk_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    feeder_handle: tokio::task::JoinHandle<StreamingTtsMetrics>,
    playback_done_rx: tokio::sync::oneshot::Receiver<()>,
}

impl StreamingTtsSession {
    pub fn start(
        turn_start: Instant,
        on_first_audio: Option<Box<dyn FnOnce() + Send>>,
        on_done: Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        let session_gen = begin_playback_session();
        let cur = get_audio_output_settings();
        let dev = cur.audio_output_id.unwrap_or(-1);
        let vol = cur.audio_output_volume;

        let (wav_tx, wav_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        #[cfg(windows)]
        waveout::spawn_queue_player(session_gen, dev, vol, wav_rx, done_tx, on_done);

        #[cfg(not(windows))]
        host_audio::spawn_queue_player(session_gen, dev, vol, wav_rx, done_tx, on_done);

        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (ordered_tx, mut ordered_rx) =
            tokio::sync::mpsc::channel::<tokio::task::JoinHandle<Option<(Vec<u8>, u64)>>>(4);

        // Task A: bounded parallel synthesizer (up to 2 chunks synthesizing ahead)
        let sem = Arc::new(tokio::sync::Semaphore::new(2));
        tokio::spawn(async move {
            while let Some(text) = chunk_rx.recv().await {
                if !is_playback_session_active(session_gen) {
                    break;
                }
                let Ok(permit) = sem.clone().acquire_owned().await else {
                    break;
                };
                if !is_playback_session_active(session_gen) {
                    drop(permit);
                    break;
                }
                let handle = tokio::spawn(async move {
                    let _permit = permit;
                    if !is_playback_session_active(session_gen) {
                        return None;
                    }
                    let t0 = Instant::now();
                    let raw_wav = match crate::os_voice::speak_with_fallback(&text).await {
                        Ok(Some(w)) => w,
                        Ok(None) => return None,
                        Err(_) => return None,
                    };
                    if !is_playback_session_active(session_gen) {
                        return None;
                    }
                    let mastered = match master_tts_wav(&raw_wav) {
                        Ok((w, _stats)) => w,
                        Err(_) => raw_wav,
                    };
                    let synth_ms = t0.elapsed().as_millis() as u64;
                    Some((mastered, synth_ms))
                });
                if ordered_tx.send(handle).await.is_err() {
                    break;
                }
            }
        });

        // Task B: strict FIFO ordered delivery into gapless waveOut queue
        let feeder_handle = tokio::spawn(async move {
            let mut metrics = StreamingTtsMetrics::default();
            let mut first_cb = on_first_audio;
            while let Some(handle) = ordered_rx.recv().await {
                if !is_playback_session_active(session_gen) {
                    handle.abort();
                    break;
                }
                if let Ok(Some((wav, synth_ms))) = handle.await {
                    if !is_playback_session_active(session_gen) {
                        break;
                    }
                    metrics.total_chunks += 1;
                    if metrics.first_chunk_tts_ms.is_none() {
                        metrics.first_chunk_tts_ms = Some(synth_ms);
                        metrics.first_audio_ms = Some(turn_start.elapsed().as_millis() as u64);
                        if let Some(cb) = first_cb.take() {
                            cb();
                        }
                    }
                    if wav_tx.send(wav).is_err() {
                        break;
                    }
                }
            }
            drop(wav_tx);
            metrics
        });

        Self {
            session_gen,
            chunk_tx: Some(chunk_tx),
            feeder_handle,
            playback_done_rx: done_rx,
        }
    }

    pub fn push_chunk(&self, text: String) {
        if text.trim().is_empty() || !is_playback_session_active(self.session_gen) {
            return;
        }
        if let Some(tx) = &self.chunk_tx {
            let _ = tx.send(text);
        }
    }

    pub fn finish_input(&mut self) {
        self.chunk_tx.take();
    }

    pub async fn wait_done(mut self) -> StreamingTtsMetrics {
        self.chunk_tx.take();
        let metrics = self.feeder_handle.await.unwrap_or_default();
        let _ = self.playback_done_rx.await;
        metrics
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;

    #[test]
    fn parse_wav_reads_fmt_and_data_chunks() {
        let wav = build_wav_16k_mono(&[100, -200, 3000, -4000]);
        let p = parse_wav(&wav).unwrap();
        assert_eq!(p.format_tag, 1);
        assert_eq!(p.channels, 1);
        assert_eq!(p.sample_rate, 16_000);
        assert_eq!(p.bits_per_sample, 16);
        assert_eq!(p.data_offset, 44);
        assert_eq!(p.data_len, 8);
        assert!(parse_wav(b"not a wav at all").is_err());
    }

    #[test]
    fn volume_scaling_is_linear_and_clamped() {
        let mut pcm = Vec::new();
        for s in [10000i16, -10000, 32767, -32768] {
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        scale_pcm16(&mut pcm, 0.5);
        let got: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect();
        assert_eq!(got, vec![5000, -5000, 16384, -16384]);
        scale_pcm16(&mut pcm, 0.0);
        assert!(pcm.iter().all(|&b| b == 0));
        assert_eq!(clamp_volume(1.7), 1.0);
        assert_eq!(clamp_volume(-0.3), 0.0);
        let mut full = Vec::new();
        full.extend_from_slice(&12345i16.to_le_bytes());
        scale_pcm16(&mut full, 3.0);
        assert_eq!(i16::from_le_bytes([full[0], full[1]]), 12345);
    }

    #[test]
    fn chime_fallback_is_24k_mono_pcm() {
        let wav = make_chime_wav();
        let p = parse_wav(&wav).unwrap();
        assert_eq!(p.sample_rate, 24_000);
        assert_eq!(p.channels, 1);
        assert!(p.data_len > 24_000);
    }

    static PLAYBACK_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn stop_speaking_clears_speaking_flag_and_records_cooldown() {
        let _guard = PLAYBACK_TEST_LOCK.blocking_lock();
        IS_SPEAKING.store(true, Ordering::SeqCst);
        assert!(is_speaking());
        stop_speaking();
        assert!(!is_speaking());
        assert!(speaking_ended_ms_ago() < 5_000);
    }

    #[test]
    fn master_tts_wav_trims_silence_normalizes_rms_and_soft_limits_peaks() {
        let sr = 24_000u32;
        let lead_silence = vec![0i16; (sr as usize) * 140 / 1000]; // 140 ms leading silence
        let tail_silence = vec![0i16; (sr as usize) * 260 / 1000]; // 260 ms trailing silence
        // Synthetic quiet speech (~ -29 dBFS RMS: sine amplitude ~0.05 => RMS ~0.0354 = -29.0 dBFS)
        let speech_len = (sr as usize) * 400 / 1000;
        let mut speech = Vec::with_capacity(speech_len);
        for i in 0..speech_len {
            let t = i as f64 / sr as f64;
            let s = (2.0 * std::f64::consts::PI * 220.0 * t).sin() * 0.05 * 32767.0;
            speech.push(s as i16);
        }
        // Inject a sharp transient spike to verify soft limiter prevents harsh clipping
        speech[speech_len / 2] = 10_000;

        let mut all = Vec::new();
        all.extend_from_slice(&lead_silence);
        all.extend_from_slice(&speech);
        all.extend_from_slice(&tail_silence);
        let raw_wav = build_wav_pcm16(sr, 1, &all);

        let (mastered, stats) = master_tts_wav(&raw_wav).unwrap();
        assert!(stats.before_rms_dbfs < -26.0 && stats.before_rms_dbfs > -32.0, "before={}", stats.before_rms_dbfs);
        assert!(
            (stats.after_rms_dbfs - (-16.5)).abs() < 1.2,
            "expected after_rms_dbfs near -16.5, got {}",
            stats.after_rms_dbfs
        );
        assert!(stats.trimmed_lead_ms >= 100, "trimmed_lead_ms={}", stats.trimmed_lead_ms);
        assert!(stats.trimmed_tail_ms >= 180, "trimmed_tail_ms={}", stats.trimmed_tail_ms);
        assert!(stats.peak_after < 0.99, "soft limiter should keep peak < 0.99, got {}", stats.peak_after);

        let parsed = parse_wav(&mastered).unwrap();
        assert_eq!(parsed.sample_rate, sr);
        assert_eq!(parsed.channels, 1);
        assert!(parsed.data_len < raw_wav.len() - 44);
    }

    #[tokio::test]
    async fn ordered_parallel_pipeline_preserves_fifo_order_and_cancels_cleanly() {
        let _guard = PLAYBACK_TEST_LOCK.lock().await;
        let session_gen = begin_playback_session();
        let (ordered_tx, mut ordered_rx) = tokio::sync::mpsc::channel::<tokio::task::JoinHandle<usize>>(4);
        // Spawn tasks that finish out-of-order (chunk 0 slower than chunk 1 and 2)
        for (idx, delay_ms) in [(0usize, 35u64), (1, 5), (2, 15)] {
            let h = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                idx
            });
            ordered_tx.send(h).await.unwrap();
        }
        drop(ordered_tx);

        let mut played_order = Vec::new();
        while let Some(h) = ordered_rx.recv().await {
            assert!(is_playback_session_active(session_gen));
            played_order.push(h.await.unwrap());
        }
        assert_eq!(played_order, vec![0, 1, 2]);

        // Cancellation immediately invalidates session and clears IS_SPEAKING
        IS_SPEAKING.store(true, Ordering::SeqCst);
        stop_speaking();
        assert!(!is_playback_session_active(session_gen));
        assert!(!is_speaking());
    }
}

fn defer_resume_hf() { crate::handsfree::set_manual_yield(false); }
