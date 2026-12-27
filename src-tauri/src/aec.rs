//! Real-time Acoustic Echo Cancellation (AEC) and Speaker Mode audio guard.
//!
//! Pure-Rust, zero-bloat NLMS adaptive echo canceller with:
//! - Automatic bulk delay estimation (handles ~0..200 ms Windows waveOut -> waveIn latency)
//! - 256-tap (16 ms @ 16 kHz) Normalized LMS adaptive FIR filter
//! - Double-talk detector (freezes filter adaptation during near-end speech)
//! - Gentle residual echo suppression when no near-end speech is present
//! - Bounded playback reference ring buffer timed with real-time WinMM playback
//! - Separate `audio_mode.json` persistence (never touches `config.json` or `voice.json`)

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

pub const AEC_SAMPLE_RATE: u32 = 16_000;
const FILTER_TAPS: usize = 256; // 16 ms adaptive FIR span around estimated bulk delay
const MAX_DELAY_SAMPLES: usize = 3_200; // 200 ms max speaker-to-mic + buffer delay
const DELAY_PRE_MARGIN: usize = 32; // 2 ms lead before peak delay so early reflections are covered
const MAX_REF_HISTORY_SAMPLES: usize = 16_000 * 16; // bounded 16s (~1 MB) max reference queue
const KEEP_PAST_SAMPLES: usize = MAX_DELAY_SAMPLES + FILTER_TAPS + 2_400; // ~370 ms past window

pub const MIN_SPEAKER_COOLDOWN_MS: u64 = 200;
pub const MAX_SPEAKER_COOLDOWN_MS: u64 = 1_500;
pub const DEFAULT_SPEAKER_COOLDOWN_MS: u64 = 550;

fn default_true() -> bool {
    true
}

fn default_speaker_cooldown_ms() -> u64 {
    DEFAULT_SPEAKER_COOLDOWN_MS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioModeSettings {
    #[serde(default = "default_true")]
    pub speaker_mode: bool,
    #[serde(default = "default_true")]
    pub aec_enabled: bool,
    #[serde(default = "default_speaker_cooldown_ms")]
    pub speaker_cooldown_ms: u64,
}

impl Default for AudioModeSettings {
    fn default() -> Self {
        Self {
            speaker_mode: true,
            aec_enabled: true,
            speaker_cooldown_ms: DEFAULT_SPEAKER_COOLDOWN_MS,
        }
    }
}

impl AudioModeSettings {
    pub fn sanitized(mut self) -> Self {
        self.speaker_cooldown_ms = self
            .speaker_cooldown_ms
            .clamp(MIN_SPEAKER_COOLDOWN_MS, MAX_SPEAKER_COOLDOWN_MS);
        self
    }
}

static AUDIO_MODE: Lazy<Mutex<AudioModeSettings>> =
    Lazy::new(|| Mutex::new(AudioModeSettings::default()));
static SPEAKER_MODE: AtomicBool = AtomicBool::new(true);
static AEC_ENABLED: AtomicBool = AtomicBool::new(true);
static SPEAKER_COOLDOWN_MS: AtomicU64 = AtomicU64::new(DEFAULT_SPEAKER_COOLDOWN_MS);

fn apply_audio_mode_globals(s: &AudioModeSettings) {
    SPEAKER_MODE.store(s.speaker_mode, Ordering::SeqCst);
    AEC_ENABLED.store(s.aec_enabled, Ordering::SeqCst);
    SPEAKER_COOLDOWN_MS.store(s.speaker_cooldown_ms, Ordering::SeqCst);
}

pub fn load_audio_mode(data_dir: &Path) -> AudioModeSettings {
    let path = data_dir.join("audio_mode.json");
    let loaded = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<AudioModeSettings>(&s).ok())
        .map(AudioModeSettings::sanitized)
        .unwrap_or_default();
    apply_audio_mode_globals(&loaded);
    *AUDIO_MODE.lock().unwrap() = loaded.clone();
    loaded
}

pub fn get_audio_mode() -> AudioModeSettings {
    AUDIO_MODE.lock().unwrap().clone()
}

pub fn set_audio_mode(
    data_dir: &Path,
    settings: AudioModeSettings,
) -> Result<AudioModeSettings, String> {
    let clean = settings.sanitized();
    apply_audio_mode_globals(&clean);
    *AUDIO_MODE.lock().unwrap() = clean.clone();
    let _ = std::fs::create_dir_all(data_dir);
    let path = data_dir.join("audio_mode.json");
    let json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| e.to_string())?;
    Ok(clean)
}

#[inline]
pub fn is_speaker_mode() -> bool {
    SPEAKER_MODE.load(Ordering::Relaxed)
}

#[inline]
pub fn is_aec_enabled() -> bool {
    AEC_ENABLED.load(Ordering::Relaxed)
}

#[inline]
pub fn speaker_cooldown_ms() -> u64 {
    SPEAKER_COOLDOWN_MS.load(Ordering::Relaxed)
}

// ---------- Playback Reference Ring Buffer (16 kHz mono f32) ----------

/// Timed far-end playback reference buffer.
///
/// WinMM `waveOutWrite` submits whole sentence buffers ahead of real time.
/// We anchor queued samples to a monotonic playback clock (`stream_origin`)
/// so the mic thread can read the exact slice of far-end audio that was
/// played `0..MAX_DELAY_SAMPLES` ago.
pub struct PlaybackRefBuffer {
    samples: VecDeque<f32>,
    /// Absolute sample index (from `stream_origin`) of `samples[0]`.
    base_index: i64,
    stream_origin: Option<Instant>,
}

impl PlaybackRefBuffer {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(KEEP_PAST_SAMPLES * 2),
            base_index: 0,
            stream_origin: None,
        }
    }

    fn current_play_index(&self, now: Instant) -> i64 {
        match self.stream_origin {
            Some(origin) => {
                let dt = now.saturating_duration_since(origin).as_secs_f64();
                (dt * AEC_SAMPLE_RATE as f64) as i64
            }
            None => 0,
        }
    }

    /// Push newly queued 16 kHz mono `f32` playback samples.
    pub fn push_16k_f32(&mut self, incoming: &[f32], now: Instant) {
        if incoming.is_empty() {
            return;
        }
        let end_idx = self.base_index + self.samples.len() as i64;
        let now_idx = self.current_play_index(now);

        if self.stream_origin.is_none() || end_idx < now_idx {
            // Playback was idle or previous buffer already finished: anchor new stream at `now`.
            // Keep up to KEEP_PAST_SAMPLES of recent history if it's still close in time.
            let gap = now_idx - end_idx;
            if self.stream_origin.is_some() && gap > 0 && gap < KEEP_PAST_SAMPLES as i64 {
                for _ in 0..gap {
                    self.samples.push_back(0.0);
                }
            } else {
                self.samples.clear();
                self.stream_origin = Some(now);
                self.base_index = 0;
            }
        }

        self.samples.extend(incoming.iter().copied());
        self.enforce_bounds(now);
    }

    /// Truncate future unplayed samples when playback is stopped/interrupted,
    /// preserving recent past samples for room reverb tail cancellation.
    pub fn on_stopped(&mut self, now: Instant) {
        if self.stream_origin.is_none() {
            self.samples.clear();
            return;
        }
        let now_idx = self.current_play_index(now);
        let keep_len = (now_idx - self.base_index).max(0) as usize;
        if keep_len < self.samples.len() {
            self.samples.truncate(keep_len);
        }
        self.enforce_bounds(now);
    }

    fn enforce_bounds(&mut self, now: Instant) {
        let now_idx = self.current_play_index(now);
        let min_keep_idx = now_idx - KEEP_PAST_SAMPLES as i64;
        if min_keep_idx > self.base_index {
            let drop_n = ((min_keep_idx - self.base_index) as usize).min(self.samples.len());
            self.samples.drain(..drop_n);
            self.base_index += drop_n as i64;
        }
        if self.samples.len() > MAX_REF_HISTORY_SAMPLES {
            let extra = self.samples.len() - MAX_REF_HISTORY_SAMPLES;
            self.samples.drain(..extra);
            self.base_index += extra as i64;
        }
    }

    /// Copy the far-end reference window covering `[now_idx - window_len .. now_idx]`
    /// into `dst` (zero-padded where no audio was playing).
    /// Returns true if the window contains any non-trivial far-end energy.
    pub fn snapshot_window(&mut self, now: Instant, window_len: usize, dst: &mut Vec<f32>) -> bool {
        dst.clear();
        dst.resize(window_len, 0.0);
        if self.stream_origin.is_none() || self.samples.is_empty() {
            return false;
        }
        let now_idx = self.current_play_index(now);
        let start_idx = now_idx - window_len as i64;
        let end_idx = self.base_index + self.samples.len() as i64;

        let mut energy = 0.0f32;
        if start_idx < end_idx && now_idx > self.base_index {
            let copy_start = start_idx.max(self.base_index);
            let copy_end = now_idx.min(end_idx);
            for abs_i in copy_start..copy_end {
                let src_i = (abs_i - self.base_index) as usize;
                let dst_i = (abs_i - start_idx) as usize;
                if src_i < self.samples.len() && dst_i < dst.len() {
                    let v = self.samples[src_i];
                    dst[dst_i] = v;
                    energy += v * v;
                }
            }
        }
        self.enforce_bounds(now);
        energy > 1e-6
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.samples.len()
    }
}

static PLAYBACK_REF: Lazy<Mutex<PlaybackRefBuffer>> =
    Lazy::new(|| Mutex::new(PlaybackRefBuffer::new()));

/// Convert arbitrary PCM (8/16-bit, 1+ channels, any sample rate) to 16 kHz mono `f32`.
pub fn resample_pcm_to_16k_mono_f32(
    pcm: &[u8],
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
) -> Vec<f32> {
    if pcm.is_empty() || sample_rate == 0 || channels == 0 {
        return Vec::new();
    }
    let ch = channels as usize;
    let mono: Vec<f32> = match bits_per_sample {
        16 => {
            let frame_bytes = ch * 2;
            let n_frames = pcm.len() / frame_bytes;
            let mut out = Vec::with_capacity(n_frames);
            let inv = 1.0 / (32768.0 * ch as f32);
            for f in 0..n_frames {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let off = (f * ch + c) * 2;
                    let s = i16::from_le_bytes([pcm[off], pcm[off + 1]]);
                    sum += s as f32;
                }
                out.push(sum * inv);
            }
            out
        }
        8 => {
            let n_frames = pcm.len() / ch;
            let mut out = Vec::with_capacity(n_frames);
            let inv = 1.0 / (128.0 * ch as f32);
            for f in 0..n_frames {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    sum += (pcm[f * ch + c] as f32) - 128.0;
                }
                out.push(sum * inv);
            }
            out
        }
        _ => return Vec::new(),
    };

    if mono.is_empty() {
        return Vec::new();
    }
    if sample_rate == AEC_SAMPLE_RATE {
        return mono;
    }

    let ratio = sample_rate as f64 / AEC_SAMPLE_RATE as f64;
    let out_len = ((mono.len() as f64) / ratio).round().max(1.0) as usize;
    let mut resampled = Vec::with_capacity(out_len);
    let last_idx = mono.len() - 1;
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = (pos.floor() as usize).min(last_idx);
        let next = (idx + 1).min(last_idx);
        let frac = (pos - idx as f64) as f32;
        let val = mono[idx] + (mono[next] - mono[idx]) * frac;
        resampled.push(val);
    }
    resampled
}

/// Tap outbound TTS PCM audio into the global far-end reference buffer.
pub fn push_playback_pcm(pcm: &[u8], sample_rate: u32, channels: u16, bits_per_sample: u16) {
    let mono_16k = resample_pcm_to_16k_mono_f32(pcm, sample_rate, channels, bits_per_sample);
    if !mono_16k.is_empty() {
        PLAYBACK_REF
            .lock()
            .unwrap()
            .push_16k_f32(&mono_16k, Instant::now());
    }
}

/// Called when playback stops or is interrupted.
#[cfg(not(windows))]
pub fn push_playback_f32(samples: &[f32], sample_rate: u32) {
    if samples.is_empty() || sample_rate == 0 {
        return;
    }
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        pcm.extend_from_slice(&v.to_le_bytes());
    }
    push_playback_pcm(&pcm, sample_rate, 1, 16);
}

pub fn on_playback_stopped() {
    PLAYBACK_REF.lock().unwrap().on_stopped(Instant::now());
}

// ---------- NLMS Adaptive Acoustic Echo Canceller ----------

#[derive(Debug, Clone, Copy, Default)]
pub struct AecFrameResult {
    #[allow(dead_code)]
    pub mic_rms: f32,
    pub far_rms: f32,
    pub clean_rms: f32,
    pub echo_rms: f32,
    pub double_talk: bool,
    #[allow(dead_code)]
    pub erle_db: f32,
}

pub struct AecProcessor {
    weights: [f32; FILTER_TAPS],
    /// Estimated bulk delay in samples from far-end to mic.
    delay_samples: usize,
    delay_locked: bool,
    /// Pre-allocated scratch buffers (zero heap allocations per audio frame).
    ref_window: Vec<f32>,
    mic_f32: Vec<f32>,
    out_f32: Vec<f32>,
    /// Smoothed echo-to-far-end gain estimate for double-talk detection.
    echo_path_gain: f32,
    /// Smoothed ERLE tracking.
    avg_erle_ratio: f32,
    /// Consecutive double-talk frames (prevents permanent lock on real path change).
    dt_consecutive_frames: u32,
}

impl Default for AecProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl AecProcessor {
    pub fn new() -> Self {
        let win_len = MAX_DELAY_SAMPLES + FILTER_TAPS + 1_600;
        Self {
            weights: [0.0; FILTER_TAPS],
            delay_samples: 320, // sensible 20 ms initial guess
            delay_locked: false,
            ref_window: Vec::with_capacity(win_len),
            mic_f32: Vec::with_capacity(1_600),
            out_f32: Vec::with_capacity(1_600),
            echo_path_gain: 0.35,
            avg_erle_ratio: 1.0,
            dt_consecutive_frames: 0,
        }
    }

    #[cfg(test)]
    pub fn estimated_delay_samples(&self) -> usize {
        self.delay_samples
    }

    /// Process a mic chunk using the global timed playback reference buffer.
    pub fn process_live_chunk(&mut self, mic: &[i16], out: &mut Vec<i16>) -> AecFrameResult {
        let n = mic.len();
        let need_window = n + MAX_DELAY_SAMPLES + FILTER_TAPS;
        let has_far = PLAYBACK_REF
            .lock()
            .unwrap()
            .snapshot_window(Instant::now(), need_window, &mut self.ref_window);

        if !has_far {
            out.clear();
            out.extend_from_slice(mic);
            let rms = rms_i16(mic);
            return AecFrameResult {
                mic_rms: rms,
                far_rms: 0.0,
                clean_rms: rms,
                echo_rms: 0.0,
                double_talk: false,
                erle_db: 0.0,
            };
        }

        // Borrow ref_window via split helper to avoid any allocation/copy
        let ref_slice_len = self.ref_window.len();
        // SAFETY-free: process_with_internal_ref reads self.ref_window[..ref_slice_len]
        self.process_with_internal_ref(mic, ref_slice_len, out)
    }

    /// Deterministic entry point (ideal for unit tests and offline evaluation).
    /// `far_history` must end at the same sample instant as `mic[mic.len() - 1]`,
    /// with length >= `mic.len() + MAX_DELAY_SAMPLES + FILTER_TAPS` (or shorter if delay is smaller).
    #[cfg(test)]
    pub fn process_chunk_with_ref(
        &mut self,
        mic: &[i16],
        far_history: &[f32],
        out: &mut Vec<i16>,
    ) -> AecFrameResult {
        self.ref_window.clear();
        self.ref_window.extend_from_slice(far_history);
        let len = self.ref_window.len();
        self.process_with_internal_ref(mic, len, out)
    }

    fn process_with_internal_ref(
        &mut self,
        mic: &[i16],
        ref_len: usize,
        out: &mut Vec<i16>,
    ) -> AecFrameResult {
        let n = mic.len();
        out.clear();
        if n == 0 {
            return AecFrameResult::default();
        }

        self.mic_f32.clear();
        self.out_f32.clear();
        let mut mic_sq = 0.0f32;
        for &s in mic {
            let v = s as f32 / 32768.0;
            self.mic_f32.push(v);
            mic_sq += v * v;
        }
        let mic_rms = (mic_sq / n as f32).sqrt();

        if ref_len < n + FILTER_TAPS {
            out.extend_from_slice(mic);
            return AecFrameResult {
                mic_rms,
                far_rms: 0.0,
                clean_rms: mic_rms,
                echo_rms: 0.0,
                double_talk: false,
                erle_db: 0.0,
            };
        }

        // Check far-end activity across the searchable delay range
        let far_active_start = ref_len.saturating_sub(n + MAX_DELAY_SAMPLES);
        let mut far_sq_all = 0.0f32;
        let far_span = ref_len - far_active_start;
        for &x in &self.ref_window[far_active_start..ref_len] {
            far_sq_all += x * x;
        }
        let far_rms_all = (far_sq_all / far_span.max(1) as f32).sqrt();
        if !far_rms_all.is_finite() || far_rms_all < 0.002 {
            out.extend_from_slice(mic);
            return AecFrameResult {
                mic_rms,
                far_rms: far_rms_all,
                clean_rms: mic_rms,
                echo_rms: 0.0,
                double_talk: false,
                erle_db: 0.0,
            };
        }

        // 1. Coarse bulk delay estimation via decimated normalized cross-correlation
        //    Only update when far-end & mic are both active and correlation is strong.
        let max_searchable_delay = (ref_len - n - FILTER_TAPS).min(MAX_DELAY_SAMPLES);
        if mic_rms > 0.004 && max_searchable_delay > 0 {
            if let Some((best_d, corr)) =
                estimate_delay(&self.mic_f32, &self.ref_window[..ref_len], max_searchable_delay)
            {
                let threshold = if self.delay_locked { 0.35 } else { 0.22 };
                if corr > threshold {
                    let target = best_d.saturating_sub(DELAY_PRE_MARGIN);
                    let diff = target.abs_diff(self.delay_samples);
                    if !self.delay_locked || diff > 24 {
                        // Significant delay shift: reset weights so filter reconverges cleanly
                        if diff > 48 {
                            self.weights.fill(0.0);
                        }
                        self.delay_samples = target;
                        self.delay_locked = true;
                    }
                }
            }
        }

        let d = self.delay_samples.min(max_searchable_delay);
        // Align: for mic sample `i` (0..n), corresponding far-end sample at lag `k` (0..FILTER_TAPS)
        // is at index `base_i - k` where `base_i = (ref_len - n) + i - d`.
        let base_start = (ref_len - n).saturating_sub(d);

        // Compute aligned far-end RMS for double-talk detection
        let mut far_aligned_sq = 0.0f32;
        for i in 0..n {
            let x = self.ref_window[base_start + i];
            far_aligned_sq += x * x;
        }
        let far_rms = (far_aligned_sq / n as f32).sqrt();

        // Pre-adaptation residual probe using frozen weights (detects near-end speech BEFORE NLMS can adapt to it)
        let w_norm_sq: f32 = self.weights.iter().map(|w| w * w).sum();
        let w_norm = w_norm_sq.sqrt();
        let mut pred_echo_sq = 0.0f32;
        let mut pred_err_sq = 0.0f32;
        if self.delay_locked && w_norm > 0.05 && base_start >= FILTER_TAPS {
            for i in 0..n {
                let idx = base_start + i;
                let mut y_hat = 0.0f32;
                for k in 0..FILTER_TAPS {
                    y_hat += self.weights[k] * self.ref_window[idx - k];
                }
                let e = self.mic_f32[i] - y_hat;
                pred_echo_sq += y_hat * y_hat;
                pred_err_sq += e * e;
            }
        }
        let pred_echo_rms = (pred_echo_sq / n as f32).sqrt();
        let pred_err_rms = (pred_err_sq / n as f32).sqrt();

        // Double-talk detector: combines Geigel energy ratio + pre-adaptation residual jump
        let expected_echo_rms = far_rms * self.echo_path_gain.max(w_norm).max(0.15);
        let converged = self.delay_locked && w_norm > 0.05 && self.avg_erle_ratio > 2.2;
        let geigel_dt = converged
            && far_rms > 0.004
            && mic_rms > expected_echo_rms * 1.45 + 0.012;
        let residual_dt = converged
            && far_rms > 0.004
            && pred_err_rms > (pred_echo_rms * 0.40).max(0.014);
        let mut double_talk = geigel_dt || residual_dt;
        if double_talk {
            self.dt_consecutive_frames = self.dt_consecutive_frames.saturating_add(1);
        } else {
            self.dt_consecutive_frames = 0;
        }

        // 2. Sample-by-sample Normalized LMS adaptive filter
        // Freeze adaptation during double-talk (slow fallback after 2.5s continuous DT in case room path shifted)
        let mu = if double_talk {
            if self.dt_consecutive_frames > 50 { 0.04f32 } else { 0.0f32 }
        } else {
            0.45f32
        };
        let eps = 1e-3f32;

        let mut echo_sq = 0.0f32;
        let mut err_sq = 0.0f32;

        // Maintain sliding energy of the FILTER_TAPS reference vector for O(1) normalization
        let mut x_energy = 0.0f32;
        if base_start >= FILTER_TAPS {
            for k in 0..FILTER_TAPS {
                let x = self.ref_window[base_start - k];
                x_energy += x * x;
            }
        }

        for i in 0..n {
            let idx = base_start + i;
            if idx < FILTER_TAPS {
                let e = self.mic_f32[i];
                self.out_f32.push(e);
                err_sq += e * e;
                continue;
            }

            if i > 0 {
                let x_new = self.ref_window[idx];
                let x_old = self.ref_window[idx - FILTER_TAPS];
                x_energy = (x_energy + x_new * x_new - x_old * x_old).max(0.0);
            } else if base_start < FILTER_TAPS {
                x_energy = 0.0;
                for k in 0..FILTER_TAPS {
                    let x = self.ref_window[idx - k];
                    x_energy += x * x;
                }
            }

            // Echo estimate y_hat = w^T x
            let mut y_hat = 0.0f32;
            for k in 0..FILTER_TAPS {
                y_hat += self.weights[k] * self.ref_window[idx - k];
            }
            if !y_hat.is_finite() {
                y_hat = 0.0;
            }

            let e = self.mic_f32[i] - y_hat;
            echo_sq += y_hat * y_hat;
            err_sq += e * e;
            self.out_f32.push(e);

            // NLMS weight update (frozen during double-talk)
            if mu > 0.0 && x_energy > 1e-5 {
                let step = (mu * e) / (x_energy + eps);
                if step.is_finite() {
                    for k in 0..FILTER_TAPS {
                        let w = (self.weights[k] + step * self.ref_window[idx - k]).clamp(-4.0, 4.0);
                        self.weights[k] = if w.is_finite() { w } else { 0.0 };
                    }
                }
            }
        }

        let echo_rms = (echo_sq / n as f32).sqrt();
        let raw_err_rms = (err_sq / n as f32).sqrt();

        // Secondary double-talk check using post-filter residual:
        // if residual is still large compared to estimated echo AND far-end is steady, near-end is speaking.
        if !double_talk && w_norm > 0.08 && far_rms > 0.005 && raw_err_rms > echo_rms * 1.15 + 0.02 {
            double_talk = true;
        }

        // Update smoothed echo path gain only during clean single-talk (far-end only)
        if !double_talk && far_rms > 0.005 && mic_rms > 0.002 {
            let inst_gain = (mic_rms / far_rms).clamp(0.05, 2.5);
            self.echo_path_gain = self.echo_path_gain * 0.92 + inst_gain * 0.08;
        }

        // 3. Gentle Residual Echo Suppressor (only when no double-talk is detected)
        let res_gain = if !double_talk && far_rms > 0.004 && echo_rms > 0.002 {
            let err_p = raw_err_rms * raw_err_rms;
            let echo_p = echo_rms * echo_rms;
            // Wiener-style soft suppression of leftover late room reverb
            (err_p / (err_p + 1.2 * echo_p + 1e-8)).clamp(0.18, 1.0)
        } else {
            1.0
        };

        let mut clean_sq = 0.0f32;
        for &e in &self.out_f32 {
            let c = (e * res_gain).clamp(-1.0, 1.0);
            let c = if c.is_finite() { c } else { 0.0 };
            clean_sq += c * c;
            out.push((c * 32767.0).round() as i16);
        }
        let clean_rms = (clean_sq / n as f32).sqrt();

        let linear_erle_ratio = if raw_err_rms > 1e-6 {
            mic_rms / raw_err_rms
        } else if mic_rms > 1e-6 {
            100.0
        } else {
            1.0
        };
        if !double_talk {
            self.avg_erle_ratio = self.avg_erle_ratio * 0.75 + linear_erle_ratio.clamp(0.5, 100.0) * 0.25;
        }
        let erle_ratio = if clean_rms > 1e-6 {
            mic_rms / clean_rms
        } else if mic_rms > 1e-6 {
            100.0
        } else {
            1.0
        };
        let erle_db = 20.0 * erle_ratio.clamp(0.1, 1000.0).log10();

        AecFrameResult {
            mic_rms,
            far_rms,
            clean_rms,
            echo_rms,
            double_talk,
            erle_db,
        }
    }
}

/// Decimated normalized cross-correlation delay estimator (step = 4 samples = 0.25 ms).
fn estimate_delay(
    mic: &[f32],
    far_window: &[f32],
    max_delay: usize,
) -> Option<(usize, f32)> {
    let n = mic.len();
    let ref_len = far_window.len();
    if n < 64 || ref_len < n + max_delay {
        return None;
    }

    // Decimate by 4 for fast search (~200 samples per 50 ms chunk)
    const DECIM: usize = 4;
    let mut mic_e = 0.0f32;
    let mut i = 0;
    while i < n {
        let m = mic[i];
        mic_e += m * m;
        i += DECIM;
    }
    if mic_e < 1e-6 {
        return None;
    }

    let mut best_delay = 0usize;
    let mut best_corr = 0.0f32;

    // Coarse search every 8 samples (0.5 ms)
    let mut d = 0usize;
    while d <= max_delay {
        let base = ref_len - n - d;
        let mut dot = 0.0f32;
        let mut far_e = 0.0f32;
        let mut j = 0;
        while j < n {
            let m = mic[j];
            let f = far_window[base + j];
            dot += m * f;
            far_e += f * f;
            j += DECIM;
        }
        if far_e > 1e-6 {
            let corr = dot.abs() / (mic_e * far_e).sqrt();
            if corr > best_corr {
                best_corr = corr;
                best_delay = d;
            }
        }
        d += 8;
    }

    if best_corr > 0.0 {
        Some((best_delay, best_corr))
    } else {
        None
    }
}

fn rms_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64 / 32768.0;
            v * v
        })
        .sum();
    (sum / samples.len() as f64).sqrt() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random speech-like broadband signal (colored noise + harmonics)
    fn synth_speech_like(len: usize, seed: u64) -> Vec<f32> {
        let mut state = seed;
        let mut prev = 0.0f32;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            // xorshift64
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let white = ((state as f32 / u64::MAX as f32) * 2.0 - 1.0) * 0.35;
            // Simple low-pass + speech formant modulation
            let lp = prev * 0.72 + white * 0.28;
            prev = lp;
            let t = i as f32 / AEC_SAMPLE_RATE as f32;
            let env = 0.55 + 0.45 * (2.0 * std::f32::consts::PI * 3.5 * t).sin().abs();
            let formant = 0.18 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                + 0.10 * (2.0 * std::f32::consts::PI * 660.0 * t).sin();
            out.push(((lp + formant) * env).clamp(-0.9, 0.9));
        }
        out
    }

    #[test]
    fn aec_attenuates_delayed_speaker_echo_significantly() {
        let total = AEC_SAMPLE_RATE as usize * 2; // 2 seconds
        let chunk_len = 800; // 50 ms
        let true_delay = 960; // 60 ms speaker-to-mic latency
        let far = synth_speech_like(total + MAX_DELAY_SAMPLES + FILTER_TAPS, 0xA11CE5EED);

        // Synthetic room impulse response: main direct path + 2 early reflections
        let mut mic_all = vec![0i16; total];
        for (i, slot) in mic_all.iter_mut().enumerate() {
            let ref_idx = MAX_DELAY_SAMPLES + FILTER_TAPS + i;
            let echo = 0.62 * far[ref_idx - true_delay]
                + 0.18 * far[ref_idx - true_delay - 24]
                - 0.09 * far[ref_idx - true_delay - 61];
            *slot = (echo.clamp(-1.0, 1.0) * 32767.0) as i16;
        }

        let mut aec = AecProcessor::new();
        let mut out = Vec::with_capacity(chunk_len);
        let mut mic_sq_second_half = 0.0f64;
        let mut clean_sq_second_half = 0.0f64;
        let mut count_second_half = 0usize;

        for chunk_idx in 0..(total / chunk_len) {
            let start = chunk_idx * chunk_len;
            let end = start + chunk_len;
            let ref_end = MAX_DELAY_SAMPLES + FILTER_TAPS + end;
            let ref_start = ref_end - (chunk_len + MAX_DELAY_SAMPLES + FILTER_TAPS);

            let res = aec.process_chunk_with_ref(&mic_all[start..end], &far[ref_start..ref_end], &mut out);
            assert!(res.clean_rms.is_finite());
            assert!(res.erle_db.is_finite());
            assert_eq!(out.len(), chunk_len);

            // Measure converged performance over the second half (1.0s..2.0s)
            if start >= total / 2 {
                for (&m, &c) in mic_all[start..end].iter().zip(out.iter()) {
                    let mf = m as f64 / 32768.0;
                    let cf = c as f64 / 32768.0;
                    mic_sq_second_half += mf * mf;
                    clean_sq_second_half += cf * cf;
                    count_second_half += 1;
                }
            }
        }

        let mic_rms = (mic_sq_second_half / count_second_half as f64).sqrt();
        let clean_rms = (clean_sq_second_half / count_second_half as f64).sqrt();
        let attenuation_db = 20.0 * (mic_rms / clean_rms.max(1e-9)).log10();
        println!(
            "AEC_TEST_ECHO_ATTENUATION_DB={:.2} (mic_rms={:.4}, clean_rms={:.4}, est_delay={})",
            attenuation_db,
            mic_rms,
            clean_rms,
            aec.estimated_delay_samples()
        );
        assert!(
            attenuation_db >= 14.0,
            "expected >= 14 dB echo attenuation, got {:.2} dB",
            attenuation_db
        );
    }

    #[test]
    fn aec_preserves_near_end_speech_during_double_talk() {
        let total = AEC_SAMPLE_RATE as usize * 2;
        let chunk_len = 800;
        let true_delay = 640; // 40 ms
        let far = synth_speech_like(total + MAX_DELAY_SAMPLES + FILTER_TAPS, 0xBEEF1234);
        // Independent near-end voice with distinct pitch/envelope
        let mut near = Vec::with_capacity(total);
        let mut st = 0xCAFE_5678_9ABC_DEF0u64;
        let mut lp = 0.0f32;
        for i in 0..total {
            st ^= st << 13;
            st ^= st >> 7;
            st ^= st << 17;
            let w = ((st as f32 / u64::MAX as f32) * 2.0 - 1.0) * 0.40;
            lp = lp * 0.65 + w * 0.35;
            let t = i as f32 / AEC_SAMPLE_RATE as f32;
            let env = 0.60 + 0.40 * (2.0 * std::f32::consts::PI * 2.3 * t + 1.1).sin().abs();
            let v = (lp + 0.22 * (2.0 * std::f32::consts::PI * 145.0 * t).sin()
                + 0.14 * (2.0 * std::f32::consts::PI * 435.0 * t).sin()) * env;
            near.push(v.clamp(-0.9, 0.9));
        }

        let mut aec = AecProcessor::new();
        let mut out = Vec::with_capacity(chunk_len);
        let mut dt_hits = 0usize;
        let mut near_energy_sum = 0.0f64;
        let mut clean_energy_sum = 0.0f64;

        for chunk_idx in 0..(total / chunk_len) {
            let start = chunk_idx * chunk_len;
            let end = start + chunk_len;
            let ref_end = MAX_DELAY_SAMPLES + FILTER_TAPS + end;
            let ref_start = ref_end - (chunk_len + MAX_DELAY_SAMPLES + FILTER_TAPS);

            // First 1.0s: echo only so filter converges. Second 1.0s: near-end talks over echo.
            let near_active = start >= total / 2;
            let mut mic_chunk = Vec::with_capacity(chunk_len);
            for i in 0..chunk_len {
                let sample_i = start + i;
                let r_i = MAX_DELAY_SAMPLES + FILTER_TAPS + sample_i;
                let echo = 0.45 * far[r_i - true_delay];
                let voice = if near_active { 0.55 * near[sample_i] } else { 0.0 };
                let mix = (echo + voice).clamp(-1.0, 1.0);
                mic_chunk.push((mix * 32767.0) as i16);
                if near_active {
                    near_energy_sum += (voice as f64) * (voice as f64);
                }
            }

            let res = aec.process_chunk_with_ref(&mic_chunk, &far[ref_start..ref_end], &mut out);
            if near_active {
                if res.double_talk {
                    dt_hits += 1;
                }
                for &c in &out {
                    let cf = c as f64 / 32768.0;
                    clean_energy_sum += cf * cf;
                }
            }
        }

        let preservation_ratio = (clean_energy_sum / near_energy_sum.max(1e-9)).sqrt();
        println!(
            "AEC_TEST_DOUBLE_TALK dt_hits={} preservation_ratio={:.3}",
            dt_hits, preservation_ratio
        );
        assert!(dt_hits >= 5, "expected double-talk detector to trigger, got {} hits", dt_hits);
        assert!(
            (0.65..=1.60).contains(&preservation_ratio),
            "expected near-end speech preserved (ratio 0.65..1.60), got {:.3}",
            preservation_ratio
        );
    }

    #[test]
    fn aec_is_nan_safe_on_extreme_and_zero_inputs() {
        let mut aec = AecProcessor::new();
        let mut out = Vec::new();
        let zero_mic = vec![0i16; 800];
        let max_mic = vec![i16::MAX; 800];
        let weird_ref = vec![f32::NAN; 5000];
        let r1 = aec.process_chunk_with_ref(&zero_mic, &weird_ref, &mut out);
        assert!(r1.clean_rms.is_finite());
        let r2 = aec.process_chunk_with_ref(&max_mic, &vec![1.0f32; 5000], &mut out);
        assert!(r2.clean_rms.is_finite());
        assert_eq!(out.len(), 800);
    }

    #[test]
    fn playback_ref_buffer_stays_strictly_bounded() {
        let mut buf = PlaybackRefBuffer::new();
        let now = Instant::now();
        let huge = vec![0.25f32; AEC_SAMPLE_RATE as usize * 30]; // 30s > 16s cap
        buf.push_16k_f32(&huge, now);
        assert!(
            buf.len() <= MAX_REF_HISTORY_SAMPLES,
            "buffer exceeded cap: {} > {}",
            buf.len(),
            MAX_REF_HISTORY_SAMPLES
        );
    }

    #[test]
    fn audio_mode_persistence_and_clamping() {
        let tmp = std::env::temp_dir().join(format!("barycenter_audio_mode_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        // Missing file -> defaults
        let def = load_audio_mode(&tmp);
        assert_eq!(def, AudioModeSettings::default());
        assert!(def.speaker_mode);
        assert!(def.aec_enabled);
        assert_eq!(def.speaker_cooldown_ms, DEFAULT_SPEAKER_COOLDOWN_MS);

        // Save with out-of-range cooldown -> clamped to MAX
        let saved = set_audio_mode(
            &tmp,
            AudioModeSettings {
                speaker_mode: false,
                aec_enabled: true,
                speaker_cooldown_ms: 9999,
            },
        )
        .unwrap();
        assert_eq!(saved.speaker_cooldown_ms, MAX_SPEAKER_COOLDOWN_MS);
        assert!(!saved.speaker_mode);

        // Reload and verify
        let reloaded = load_audio_mode(&tmp);
        assert_eq!(reloaded, saved);

        // Clamp low bound
        let saved_low = set_audio_mode(
            &tmp,
            AudioModeSettings {
                speaker_mode: true,
                aec_enabled: false,
                speaker_cooldown_ms: 10,
            },
        )
        .unwrap();
        assert_eq!(saved_low.speaker_cooldown_ms, MIN_SPEAKER_COOLDOWN_MS);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
