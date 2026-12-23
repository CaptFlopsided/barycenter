use once_cell::sync::Lazy;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

#[cfg_attr(not(windows), allow(dead_code))]
const SAMPLE_RATE: u32 = 16_000;
#[cfg_attr(not(windows), allow(dead_code))]
const CHUNK_SAMPLES: usize = 800; // 50ms at 16kHz
const PRE_BUFFER_CHUNKS: usize = 9; // 450ms pre-speech ring buffer
const SILENCE_END_CHUNKS: usize = 10; // 0.5s snappy post-speech silence
const BARGE_IN_RMS: f32 = 0.08; // natural conversational barge-in threshold
const BARGE_IN_STREAK: usize = 3; // 150ms sustained voice to interrupt
const BARGE_RING_CHUNKS: usize = 7; // 350ms pre-barge ring buffer so first word isn't chopped
const MIN_UTTERANCE_SAMPLES: usize = 4_000; // 0.25s minimum (ignore clicks/pops)
const MAX_UTTERANCE_SAMPLES: usize = 16_000 * 15; // 15s max cap
const CONVERSATION_WINDOW_SECS: u64 = 25;
const POST_SPEECH_COOLDOWN_MS: u64 = 350;

static HF_ENABLED: AtomicBool = AtomicBool::new(true);
static HF_MANUAL_YIELD: AtomicBool = AtomicBool::new(false);
static HF_MIC_RELOAD_GEN: AtomicU64 = AtomicU64::new(0);
static HF_STARTED: AtomicBool = AtomicBool::new(false);
static HF_STATE: Lazy<Mutex<HandsFreeStatus>> = Lazy::new(|| {
    Mutex::new(HandsFreeStatus {
        enabled: true,
        mode: "standby".to_string(),
        label: "Say \"Barycenter\"".to_string(),
        in_conversation: false,
        mic_id: -1,
    })
});
static WAKE_ACK_WAV: Lazy<Mutex<Option<Vec<u8>>>> = Lazy::new(|| Mutex::new(None));

#[derive(Debug, Clone, Serialize)]
pub struct HandsFreeStatus {
    pub enabled: bool,
    pub mode: String, // "standby" | "listening" | "conversation" | "thinking" | "speaking" | "paused"
    pub label: String,
    pub in_conversation: bool,
    pub mic_id: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeParse {
    NotWake,
    WakeOnly,
    WakeCommand(String),
}

static WAKE_WORD: Lazy<Mutex<String>> = Lazy::new(|| Mutex::new("barycenter".to_string()));

pub fn set_wake_word(wake_word: &str) {
    let cleaned = wake_word.trim().to_ascii_lowercase();
    *WAKE_WORD.lock().unwrap_or_else(|e| e.into_inner()) = if cleaned.is_empty() {
        "barycenter".to_string()
    } else {
        cleaned
    };
}

pub fn current_wake_word() -> String {
    WAKE_WORD.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn standby_label() -> String {
    format!("Say \"{}\"", current_wake_word())
}

fn token_matches_wake(word: &str, wake: &str) -> bool {
    if word == wake {
        return true;
    }
    wake == "barycenter" && matches!(word, "barycentre" | "barycenter's" | "barycenters" | "barrycenter")
}

pub fn parse_wake_word(raw: &str) -> WakeParse {
    parse_wake_word_for(raw, &current_wake_word())
}

pub fn parse_wake_word_for(raw: &str, wake_word: &str) -> WakeParse {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return WakeParse::NotWake;
    }
    let lower = trimmed.to_lowercase();
    let cleaned: String = lower
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '\'' || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.is_empty() {
        return WakeParse::NotWake;
    }

    let wake: Vec<String> = wake_word
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let is_prefix = |w: &str| matches!(w, "hey" | "ok" | "okay" | "yo" | "hi" | "hello");

    let mut matched_idx: Option<usize> = None;
    if !wake.is_empty() {
        for i in 0..words.len().min(6) {
            if wake.len() == 1 && token_matches_wake(words[i], &wake[0]) {
                matched_idx = Some(i);
                break;
            }
            if wake.len() > 1 && i + wake.len() <= words.len() && wake.iter().enumerate().all(|(k, token)| words[i + k] == token) {
                matched_idx = Some(i + wake.len() - 1);
                break;
            }
            if i + 1 < words.len() && is_prefix(words[i]) && wake.len() == 1 && token_matches_wake(words[i + 1], &wake[0]) {
                matched_idx = Some(i + 1);
                break;
            }
        }
    }

    let idx = match matched_idx {
        Some(i) => i,
        None => return WakeParse::NotWake,
    };

    // Reconstruct everything after the matched wake token from the original text
    let mut seen = 0usize;
    let mut in_word = false;
    let mut cut_byte = trimmed.len();
    for (byte_idx, ch) in trimmed.char_indices() {
        let is_w = ch.is_ascii_alphanumeric() || ch == '\'';
        if is_w && !in_word {
            in_word = true;
            if seen > idx {
                cut_byte = byte_idx;
                break;
            }
        } else if !is_w && in_word {
            in_word = false;
            seen += 1;
        }
    }

    let rest = trimmed[cut_byte..]
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | ';' | '-'))
        .trim();

    if rest.is_empty() {
        WakeParse::WakeOnly
    } else {
        WakeParse::WakeCommand(rest.to_string())
    }
}

pub fn is_end_conversation(raw: &str) -> bool {
    let norm: String = raw
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect();
    let s = norm.split_whitespace().collect::<Vec<_>>().join(" ");
    matches!(
        s.as_str(),
        "stop"
            | "be quiet"
            | "quiet"
            | "cancel"
            | "never mind"
            | "nevermind"
            | "thanks barycenter"
            | "thank you barycenter"
            | "thats all"
            | "that s all"
            | "go to sleep"
            | "sleep"
            | "goodbye barycenter"
            | "bye barycenter"
            | "shut up"
    ) || {
        let wake = current_wake_word();
        s == format!("thanks {}", wake)
            || s == format!("thank you {}", wake)
            || s == format!("goodbye {}", wake)
            || s == format!("bye {}", wake)
    }
}

pub struct AdaptiveVad {
    noise_floor: f32,
    pre_buf: VecDeque<Vec<i16>>,
    in_speech: bool,
    active_samples: Vec<i16>,
    silent_chunks: usize,
    above_streak: usize,
}

impl AdaptiveVad {
    pub fn new() -> Self {
        Self {
            noise_floor: 0.004,
            pre_buf: VecDeque::with_capacity(PRE_BUFFER_CHUNKS + 1),
            in_speech: false,
            active_samples: Vec::new(),
            silent_chunks: 0,
            above_streak: 0,
        }
    }

    pub fn reset(&mut self) {
        self.pre_buf.clear();
        self.in_speech = false;
        self.active_samples.clear();
        self.silent_chunks = 0;
        self.above_streak = 0;
    }

    pub fn is_recording_speech(&self) -> bool {
        self.in_speech
    }

    /// Seed VAD with recent mic chunks captured right as barge-in triggered so the first word isn't cut off.
    pub fn seed_barge_in(&mut self, chunks: &VecDeque<Vec<i16>>) {
        self.pre_buf.clear();
        self.active_samples.clear();
        for c in chunks {
            self.active_samples.extend_from_slice(c);
        }
        self.in_speech = true;
        self.silent_chunks = 0;
        self.above_streak = 0;
    }

    /// Feed a 50ms chunk of 16kHz mono PCM. Returns Some(utterance_samples) when a complete utterance ends.
    pub fn push_chunk(&mut self, chunk: &[i16]) -> Option<Vec<i16>> {
        let rms = crate::voice::compute_rms(chunk);
        let start_thresh = (self.noise_floor * 3.0).max(0.014);
        let cont_thresh = (self.noise_floor * 2.0).max(0.009);

        if !self.in_speech {
            // Track ambient noise floor slowly during silence
            self.noise_floor = (self.noise_floor * 0.96 + rms * 0.04).clamp(0.002, 0.030);
            if self.pre_buf.len() >= PRE_BUFFER_CHUNKS {
                self.pre_buf.pop_front();
            }
            self.pre_buf.push_back(chunk.to_vec());

            if rms > start_thresh {
                self.above_streak += 1;
            } else {
                self.above_streak = 0;
            }

            if self.above_streak >= 2 || rms > (start_thresh * 1.8).max(0.028) {
                self.in_speech = true;
                self.silent_chunks = 0;
                self.above_streak = 0;
                self.active_samples.clear();
                for prev in self.pre_buf.drain(..) {
                    self.active_samples.extend_from_slice(&prev);
                }
            }
            None
        } else {
            self.active_samples.extend_from_slice(chunk);
            if rms < cont_thresh {
                self.silent_chunks += 1;
            } else {
                self.silent_chunks = 0;
            }

            if self.silent_chunks >= SILENCE_END_CHUNKS || self.active_samples.len() >= MAX_UTTERANCE_SAMPLES {
                let mut utt = Vec::new();
                std::mem::swap(&mut utt, &mut self.active_samples);
                self.in_speech = false;
                self.silent_chunks = 0;
                self.pre_buf.clear();
                if utt.len() >= MIN_UTTERANCE_SAMPLES {
                    return Some(utt);
                }
            }
            None
        }
    }
}

pub fn get_status() -> HandsFreeStatus {
    HF_STATE.lock().unwrap().clone()
}

pub fn set_enabled(app: &AppHandle, enabled: bool) -> HandsFreeStatus {
    HF_ENABLED.store(enabled, Ordering::SeqCst);
    HF_MIC_RELOAD_GEN.fetch_add(1, Ordering::SeqCst);
    let mode = if enabled { "standby" } else { "paused" };
    let standby = standby_label();
    let label = if enabled { standby.as_str() } else { "Paused" };
    emit_state(app, enabled, mode, label, false);
    get_status()
}

pub fn handsfree_capture_active(gen: u64) -> bool {
    HF_ENABLED.load(Ordering::SeqCst)
        && !HF_MANUAL_YIELD.load(Ordering::SeqCst)
        && HF_MIC_RELOAD_GEN.load(Ordering::SeqCst) == gen
}

pub fn set_manual_yield(yielded: bool) {
    HF_MANUAL_YIELD.store(yielded, Ordering::SeqCst);
    HF_MIC_RELOAD_GEN.fetch_add(1, Ordering::SeqCst);
}

pub fn notify_mic_changed() {
    HF_MIC_RELOAD_GEN.fetch_add(1, Ordering::SeqCst);
}

fn emit_state(app: &AppHandle, enabled: bool, mode: &str, label: &str, in_conv: bool) {
    let st = HandsFreeStatus {
        enabled,
        mode: mode.to_string(),
        label: label.to_string(),
        in_conversation: in_conv,
        mic_id: crate::voice::get_selected_mic(),
    };
    *HF_STATE.lock().unwrap() = st.clone();
    let _ = app.emit("handsfree-state", st);
}

pub fn set_speaking_state(app: &AppHandle) {
    emit_state(app, HF_ENABLED.load(Ordering::SeqCst), "speaking", "Speaking...", true);
}

fn log_hf(msg: &str) {
    // Route through the shared capped logger so barycenter-ui.log stays size-bounded
    // and lines from concurrent threads never interleave.
    crate::log_ui_diag(msg);
}

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms)]
mod hf_winmm {
    use super::*;
    use std::ffi::c_void;

    const WAVE_MAPPER: u32 = 0xFFFF_FFFF;
    const WAVE_FORMAT_PCM: u16 = 1;
    const WHDR_DONE: u32 = 0x0000_0001;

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
        fn waveInOpen(phwi: *mut *mut c_void, id: u32, fmt: *const WAVEFORMATEX, cb: usize, inst: usize, flags: u32) -> u32;
        fn waveInPrepareHeader(hwi: *mut c_void, hdr: *mut WAVEHDR, cb: u32) -> u32;
        fn waveInUnprepareHeader(hwi: *mut c_void, hdr: *mut WAVEHDR, cb: u32) -> u32;
        fn waveInAddBuffer(hwi: *mut c_void, hdr: *mut WAVEHDR, cb: u32) -> u32;
        fn waveInStart(hwi: *mut c_void) -> u32;
        fn waveInStop(hwi: *mut c_void) -> u32;
        fn waveInReset(hwi: *mut c_void) -> u32;
        fn waveInClose(hwi: *mut c_void) -> u32;
    }

    pub fn run_capture_session<F>(device_id: i32, gen: u64, mut on_chunk: F) -> Result<(), String>
    where
        F: FnMut(&[i16]),
    {
        unsafe {
            let dev = if device_id < 0 { WAVE_MAPPER } else { device_id as u32 };
            let fmt = WAVEFORMATEX {
                w_format_tag: WAVE_FORMAT_PCM,
                n_channels: 1,
                n_samples_per_sec: SAMPLE_RATE,
                n_avg_bytes_per_sec: SAMPLE_RATE * 2,
                n_block_align: 2,
                w_bits_per_sample: 16,
                cb_size: 0,
            };
            let mut hwi: *mut c_void = std::ptr::null_mut();
            let mut rc = waveInOpen(&mut hwi, dev, &fmt, 0, 0, 0);
            if rc != 0 && dev != WAVE_MAPPER {
                rc = waveInOpen(&mut hwi, WAVE_MAPPER, &fmt, 0, 0, 0);
            }
            if rc != 0 || hwi.is_null() {
                return Err(format!("Hands-free waveInOpen error {}", rc));
            }

            const NUM_BUFS: usize = 6;
            const BUF_BYTES: usize = CHUNK_SAMPLES * 2; // 1600 bytes = 50ms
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
            let hsz = std::mem::size_of::<WAVEHDR>() as u32;
            for h in headers.iter_mut() {
                let p: *mut WAVEHDR = &mut **h;
                waveInPrepareHeader(hwi, p, hsz);
                waveInAddBuffer(hwi, p, hsz);
            }
            if waveInStart(hwi) != 0 {
                waveInReset(hwi);
                for h in headers.iter_mut() {
                    waveInUnprepareHeader(hwi, &mut **h, hsz);
                }
                waveInClose(hwi);
                return Err("Hands-free waveInStart failed".to_string());
            }

            let mut chunk = Vec::with_capacity(CHUNK_SAMPLES);
            while HF_ENABLED.load(Ordering::SeqCst)
                && !HF_MANUAL_YIELD.load(Ordering::SeqCst)
                && HF_MIC_RELOAD_GEN.load(Ordering::SeqCst) == gen
            {
                let mut got = false;
                for h in headers.iter_mut() {
                    if (h.dw_flags & WHDR_DONE) != 0 {
                        got = true;
                        let nbytes = (h.dw_bytes_recorded as usize).min(BUF_BYTES);
                        let nsamp = nbytes / 2;
                        if nsamp > 0 {
                            let idx = h.dw_user;
                            chunk.clear();
                            for s in 0..nsamp {
                                chunk.push(i16::from_le_bytes([backing[idx][s * 2], backing[idx][s * 2 + 1]]));
                            }
                            on_chunk(&chunk);
                        }
                        h.dw_bytes_recorded = 0;
                        h.dw_flags &= !WHDR_DONE;
                        let p: *mut WAVEHDR = &mut **h;
                        waveInAddBuffer(hwi, p, hsz);
                    }
                }
                if !got {
                    std::thread::sleep(Duration::from_millis(12));
                }
            }

            waveInStop(hwi);
            waveInReset(hwi);
            for h in headers.iter_mut() {
                waveInUnprepareHeader(hwi, &mut **h, hsz);
            }
            waveInClose(hwi);
            Ok(())
        }
    }
}

async fn speak_wake_ack(app: &AppHandle) {
    let st = app.state::<crate::AppState>();
    if st.pet.muted.load(Ordering::SeqCst) {
        return;
    }
    let cached = WAKE_ACK_WAV.lock().unwrap().clone();
    let wav = match cached {
        Some(w) => Ok(w),
        None => match crate::os_voice::speak_with_fallback("Yeah?").await {
            Ok(Some(w)) => {
                let mastered = crate::voice::master_tts_wav(&w).map(|(m, _)| m).unwrap_or(w);
                *WAKE_ACK_WAV.lock().unwrap() = Some(mastered.clone());
                Ok(mastered)
            }
            Ok(None) => Err("os-voice".to_string()),
            Err(e) => Err(e),
        },
    };
    if let Ok(w) = wav {
        if crate::voice::play_wav_with_output(w, None, None).is_ok() {
            let start = Instant::now();
            while crate::voice::is_speaking() && start.elapsed() < Duration::from_secs(5) {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
    }
}

pub fn start_handsfree_service(app: AppHandle) {
    if HF_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    let (utt_tx, mut utt_rx) = tokio::sync::mpsc::channel::<Vec<i16>>(4);
    let conv_until: std::sync::Arc<Mutex<Option<Instant>>> = std::sync::Arc::new(Mutex::new(None));
    let busy = std::sync::Arc::new(AtomicBool::new(false));

    // 1. Async processor task: STT -> wake-word / conversation -> LLM -> local TTS waveOut
    let app_proc = app.clone();
    let conv_proc = conv_until.clone();
    let busy_proc = busy.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(samples) = utt_rx.recv().await {
            if !HF_ENABLED.load(Ordering::SeqCst) || HF_MANUAL_YIELD.load(Ordering::SeqCst) {
                continue;
            }
            let in_conv = conv_proc
                .lock()
                .unwrap()
                .map(|until| Instant::now() < until)
                .unwrap_or(false);

            busy_proc.store(true, Ordering::SeqCst);
            let wav = crate::voice::build_wav_16k_mono(&samples);
            let stt_start = Instant::now();
            let text = match crate::voice::transcribe_wav_bytes(&wav).await {
                Ok(t) => t.trim().to_string(),
                Err(_) => String::new(),
            };
            let stt_ms = stt_start.elapsed().as_millis() as u64;

            if text.is_empty() {
                busy_proc.store(false, Ordering::SeqCst);
                if in_conv {
                    emit_state(&app_proc, true, "conversation", "In Conversation", true);
                } else {
                    emit_state(&app_proc, true, "standby", &standby_label(), false);
                }
                continue;
            }

            if is_end_conversation(&text) {
                crate::voice::stop_speaking();
                *conv_proc.lock().unwrap() = None;
                log_hf(&format!("HANDSFREE_END_CONV text={}", text));
                emit_state(&app_proc, true, "standby", &standby_label(), false);
                busy_proc.store(false, Ordering::SeqCst);
                continue;
            }

            let command_opt: Option<String> = if in_conv {
                match parse_wake_word(&text) {
                    WakeParse::WakeOnly => {
                        *conv_proc.lock().unwrap() = Some(Instant::now() + Duration::from_secs(CONVERSATION_WINDOW_SECS));
                        emit_state(&app_proc, true, "conversation", "In Conversation", true);
                        None
                    }
                    WakeParse::WakeCommand(cmd) => Some(cmd),
                    WakeParse::NotWake => Some(text.clone()),
                }
            } else {
                match parse_wake_word(&text) {
                    WakeParse::NotWake => {
                        busy_proc.store(false, Ordering::SeqCst);
                        emit_state(&app_proc, true, "standby", &standby_label(), false);
                        continue;
                    }
                    WakeParse::WakeOnly => {
                        log_hf("HANDSFREE_WAKE_ONLY");
                        emit_state(&app_proc, true, "speaking", "Listening...", true);
                        speak_wake_ack(&app_proc).await;
                        *conv_proc.lock().unwrap() = Some(Instant::now() + Duration::from_secs(CONVERSATION_WINDOW_SECS));
                        emit_state(&app_proc, true, "conversation", "In Conversation", true);
                        busy_proc.store(false, Ordering::SeqCst);
                        continue;
                    }
                    WakeParse::WakeCommand(cmd) => Some(cmd),
                }
            };

            if let Some(prompt) = command_opt {
                log_hf(&format!("HANDSFREE_TURN in_conv={} len={}", in_conv, prompt.len()));
                emit_state(&app_proc, true, "thinking", "Thinking...", true);
                match crate::process_chat_prompt_with_timing(&app_proc, prompt, stt_ms).await {
                    Ok(reply) => {
                        let _ = app_proc.emit("handsfree-message", &reply);
                        *conv_proc.lock().unwrap() = Some(Instant::now() + Duration::from_secs(CONVERSATION_WINDOW_SECS));
                        emit_state(&app_proc, true, "conversation", "In Conversation", true);
                    }
                    Err(e) => {
                        log_hf(&format!("HANDSFREE_CHAT_ERR {}", e));
                        emit_state(&app_proc, true, "standby", &standby_label(), false);
                    }
                }
            }
            busy_proc.store(false, Ordering::SeqCst);
        }
    });

    // 2. Native WinMM background mic capture thread
    let app_cap = app.clone();
    let conv_cap = conv_until;
    let busy_cap = busy;
    std::thread::spawn(move || {
        let mut vad = AdaptiveVad::new();
        let mut last_level_emit = Instant::now();
        let mut barge_streak: usize = 0;
        let mut barge_buf: VecDeque<Vec<i16>> = VecDeque::with_capacity(BARGE_RING_CHUNKS + 1);
        let mut barge_in_capture = false;

        loop {
            if !HF_ENABLED.load(Ordering::SeqCst) || HF_MANUAL_YIELD.load(Ordering::SeqCst) {
                vad.reset();
                std::thread::sleep(Duration::from_millis(80));
                continue;
            }

            let mic_id = crate::voice::get_selected_mic();
            let gen = HF_MIC_RELOAD_GEN.load(Ordering::SeqCst);
            log_hf(&format!("HANDSFREE_STARTED mic={}", mic_id));
            emit_state(&app_cap, true, "standby", &standby_label(), false);

            #[cfg(windows)]
            let res = hf_winmm::run_capture_session(mic_id, gen, |chunk| {
                let rms = crate::voice::compute_rms(chunk);
                if last_level_emit.elapsed() >= Duration::from_millis(90) {
                    last_level_emit = Instant::now();
                    let pet_vis = app_cap.state::<crate::AppState>().pet.visible.load(Ordering::Relaxed);
                    if !pet_vis {
                        let _ = app_cap.emit("handsfree-level", rms);
                    }
                }

                // Echo guard + smooth barge-in with 350ms pre-buffer while Barycenter is speaking
                if crate::voice::is_speaking() {
                    vad.reset();
                    barge_in_capture = false;
                    if barge_buf.len() >= BARGE_RING_CHUNKS {
                        barge_buf.pop_front();
                    }
                    barge_buf.push_back(chunk.to_vec());
                    if rms > BARGE_IN_RMS {
                        barge_streak += 1;
                        if barge_streak >= BARGE_IN_STREAK {
                            crate::CHAT_CANCEL.store(true, Ordering::SeqCst);
                            crate::voice::stop_speaking();
                            vad.seed_barge_in(&barge_buf);
                            barge_buf.clear();
                            barge_streak = 0;
                            barge_in_capture = true;
                            emit_state(&app_cap, true, "listening", "Listening...", true);
                        }
                    } else {
                        barge_streak = 0;
                    }
                    return;
                }
                barge_streak = 0;
                if !barge_buf.is_empty() {
                    barge_buf.clear();
                }

                // Post-speech reverb cooldown & ignore while LLM is busy (bypassed during active barge-in capture)
                if !barge_in_capture
                    && (crate::voice::speaking_ended_ms_ago() < POST_SPEECH_COOLDOWN_MS
                        || busy_cap.load(Ordering::SeqCst))
                {
                    vad.reset();
                    return;
                }

                // Expire active conversation window back to Standby cleanly
                let mut in_conv = false;
                {
                    let mut g = conv_cap.lock().unwrap();
                    if let Some(until) = *g {
                        if Instant::now() < until {
                            in_conv = true;
                        } else {
                            *g = None;
                            emit_state(&app_cap, true, "standby", &standby_label(), false);
                        }
                    }
                }

                let was_speech = vad.is_recording_speech();
                if let Some(utt) = vad.push_chunk(chunk) {
                    barge_in_capture = false;
                    let _ = utt_tx.try_send(utt);
                } else if !vad.is_recording_speech() {
                    barge_in_capture = false;
                } else if !was_speech && vad.is_recording_speech() {
                    emit_state(&app_cap, true, "listening", "Listening...", in_conv);
                }
            });

            #[cfg(not(windows))]
            let res = crate::voice::capture_handsfree_chunks(mic_id, gen, |chunk| {
                let rms = crate::voice::compute_rms(chunk);
                if last_level_emit.elapsed() >= Duration::from_millis(90) {
                    last_level_emit = Instant::now();
                    let pet_vis = app_cap.state::<crate::AppState>().pet.visible.load(Ordering::Relaxed);
                    if !pet_vis {
                        let _ = app_cap.emit("handsfree-level", rms);
                    }
                }

                if crate::voice::is_speaking() {
                    vad.reset();
                    barge_in_capture = false;
                    if barge_buf.len() >= BARGE_RING_CHUNKS {
                        barge_buf.pop_front();
                    }
                    barge_buf.push_back(chunk.to_vec());
                    if rms > BARGE_IN_RMS {
                        barge_streak += 1;
                        if barge_streak >= BARGE_IN_STREAK {
                            crate::CHAT_CANCEL.store(true, Ordering::SeqCst);
                            crate::voice::stop_speaking();
                            vad.seed_barge_in(&barge_buf);
                            barge_buf.clear();
                            barge_streak = 0;
                            barge_in_capture = true;
                            emit_state(&app_cap, true, "listening", "Listening...", true);
                        }
                    } else {
                        barge_streak = 0;
                    }
                    return;
                }
                barge_streak = 0;
                if !barge_buf.is_empty() {
                    barge_buf.clear();
                }

                if !barge_in_capture
                    && (crate::voice::speaking_ended_ms_ago() < POST_SPEECH_COOLDOWN_MS
                        || busy_cap.load(Ordering::SeqCst))
                {
                    vad.reset();
                    return;
                }

                let mut in_conv = false;
                {
                    let mut g = conv_cap.lock().unwrap();
                    if let Some(until) = *g {
                        if Instant::now() < until {
                            in_conv = true;
                        } else {
                            *g = None;
                            emit_state(&app_cap, true, "standby", &standby_label(), false);
                        }
                    }
                }

                let was_speech = vad.is_recording_speech();
                if let Some(utt) = vad.push_chunk(chunk) {
                    barge_in_capture = false;
                    let _ = utt_tx.try_send(utt);
                } else if !vad.is_recording_speech() {
                    barge_in_capture = false;
                } else if !was_speech && vad.is_recording_speech() {
                    emit_state(&app_cap, true, "listening", "Listening...", in_conv);
                }
            });

            if let Err(e) = res {
                log_hf(&format!("HANDSFREE_MIC_ERR {}", e));
                std::thread::sleep(Duration::from_millis(1200));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_word_matches_standard_and_phonetic_variants() {
        assert_eq!(parse_wake_word("Hey Barycenter"), WakeParse::WakeOnly);
        assert_eq!(parse_wake_word("Barycenter."), WakeParse::WakeOnly);
        assert_eq!(parse_wake_word("Okay Barycenter!"), WakeParse::WakeOnly);
        assert_eq!(
            parse_wake_word("Hey Barycenter, what's on my screen?"),
            WakeParse::WakeCommand("what's on my screen?".to_string())
        );
        assert_eq!(
            parse_wake_word("Barrycenter check my service status"),
            WakeParse::WakeCommand("check my service status".to_string())
        );
        assert_eq!(parse_wake_word("Look at the night sky"), WakeParse::NotWake);
        assert_eq!(parse_wake_word("Good morning everyone"), WakeParse::NotWake);
    }

    #[test]
    fn custom_wake_word_matches_without_barycenter() {
        assert_eq!(parse_wake_word_for("Hey Nova", "nova"), WakeParse::WakeOnly);
        assert_eq!(
            parse_wake_word_for("Nova, what's the weather?", "nova"),
            WakeParse::WakeCommand("what's the weather?".to_string())
        );
        assert_eq!(parse_wake_word_for("Hey Barycenter", "nova"), WakeParse::NotWake);
    }

    #[test]
    fn end_conversation_phrases_detected() {
        assert!(is_end_conversation("stop"));
        assert!(is_end_conversation("Thanks, Barycenter!"));
        assert!(is_end_conversation("That's all."));
        assert!(is_end_conversation("Go to sleep"));
        assert!(!is_end_conversation("Stop the build and show me the error"));
    }

    #[test]
    fn adaptive_vad_segments_utterance_with_prebuffer() {
        let mut vad = AdaptiveVad::new();
        let quiet = vec![40i16; CHUNK_SAMPLES];
        let loud = vec![4000i16; CHUNK_SAMPLES];

        for _ in 0..6 {
            assert!(vad.push_chunk(&quiet).is_none());
        }
        for _ in 0..8 {
            assert!(vad.push_chunk(&loud).is_none());
        }
        assert!(vad.is_recording_speech());

        let mut got = None;
        for _ in 0..(SILENCE_END_CHUNKS + 2) {
            if let Some(u) = vad.push_chunk(&quiet) {
                got = Some(u);
                break;
            }
        }
        let utt = got.expect("expected VAD to emit completed utterance");
        assert!(utt.len() >= MIN_UTTERANCE_SAMPLES);
        assert!(!vad.is_recording_speech());
    }

    #[test]
    fn adaptive_vad_barge_in_seed_preserves_initial_words() {
        let mut vad = AdaptiveVad::new();
        let mut ring = VecDeque::new();
        for _ in 0..5 {
            ring.push_back(vec![4500i16; CHUNK_SAMPLES]);
        }
        vad.seed_barge_in(&ring);
        assert!(vad.is_recording_speech());
        let quiet = vec![40i16; CHUNK_SAMPLES];
        let mut got = None;
        for _ in 0..(SILENCE_END_CHUNKS + 2) {
            if let Some(u) = vad.push_chunk(&quiet) {
                got = Some(u);
                break;
            }
        }
        let utt = got.expect("expected barge-in seeded utterance");
        assert!(utt.len() >= 5 * CHUNK_SAMPLES);
    }
}
