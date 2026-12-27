use super::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::collections::VecDeque;
use std::sync::mpsc::Receiver;

fn host() -> cpal::Host {
    cpal::default_host()
}

fn device_name(device: &cpal::Device, fallback: &str) -> String {
    device.name().unwrap_or_else(|_| fallback.to_string())
}

pub fn list_inputs() -> Vec<MicDevice> {
    let mut out = vec![MicDevice {
        id: -1,
        name: "Default Microphone".to_string(),
        channels: 1,
    }];
    if let Ok(devices) = host().input_devices() {
        for (idx, device) in devices.enumerate() {
            let channels = device
                .default_input_config()
                .map(|c| c.channels())
                .unwrap_or(1);
            out.push(MicDevice {
                id: idx as i32,
                name: device_name(&device, &format!("Microphone {}", idx)),
                channels,
            });
        }
    }
    out
}

pub fn list_outputs() -> Vec<AudioOutputDevice> {
    let mut out = vec![AudioOutputDevice {
        id: -1,
        name: "Default Output".to_string(),
    }];
    if let Ok(devices) = host().output_devices() {
        for (idx, device) in devices.enumerate() {
            out.push(AudioOutputDevice {
                id: idx as i32,
                name: device_name(&device, &format!("Output {}", idx)),
            });
        }
    }
    out
}

fn input_device(device_id: i32) -> Result<cpal::Device, String> {
    let host = host();
    if device_id < 0 {
        return host
            .default_input_device()
            .ok_or_else(|| "No default microphone is available.".to_string());
    }
    host.input_devices()
        .map_err(|e| e.to_string())?
        .nth(device_id as usize)
        .or_else(|| host.default_input_device())
        .ok_or_else(|| format!("Microphone {} is not available.", device_id))
}

fn output_device(device_id: i32) -> Result<cpal::Device, String> {
    let host = host();
    if device_id < 0 {
        return host
            .default_output_device()
            .ok_or_else(|| "No default audio output is available.".to_string());
    }
    host.output_devices()
        .map_err(|e| e.to_string())?
        .nth(device_id as usize)
        .or_else(|| host.default_output_device())
        .ok_or_else(|| format!("Audio output {} is not available.", device_id))
}

fn sample_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0) as i16
}

fn push_mono_i16(dst: &mut Vec<i16>, frame: &[f32]) {
    if frame.is_empty() {
        return;
    }
    let avg = frame.iter().copied().sum::<f32>() / frame.len() as f32;
    dst.push(sample_to_i16(avg));
}

fn resample_to_16k(input: &[i16], src_rate: u32) -> Vec<i16> {
    if input.is_empty() || src_rate == 0 || src_rate == SAMPLE_RATE {
        return input.to_vec();
    }
    let out_len = ((input.len() as u64) * (SAMPLE_RATE as u64) / (src_rate as u64)).max(1) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = (i as f64) * (src_rate as f64) / (SAMPLE_RATE as f64);
        let i0 = src.floor() as usize;
        let i1 = (i0 + 1).min(input.len() - 1);
        let frac = (src - i0 as f64) as f32;
        let s = input[i0] as f32 * (1.0 - frac) + input[i1] as f32 * frac;
        out.push(s.round() as i16);
    }
    out
}

fn decode_wav_mono_f32(wav: &[u8]) -> Result<(Vec<f32>, u32), String> {
    let info = parse_wav(wav)?;
    if info.format_tag != 1 || info.bits_per_sample != 16 {
        return Err("Only 16-bit PCM WAV playback is supported.".to_string());
    }
    let bytes = &wav[info.data_offset..info.data_offset + info.data_len];
    let ch = info.channels.max(1) as usize;
    let mut mono = Vec::with_capacity(bytes.len() / 2 / ch);
    for frame in bytes.chunks_exact(ch * 2) {
        let mut acc = 0.0f32;
        for c in 0..ch {
            let s = i16::from_le_bytes([frame[c * 2], frame[c * 2 + 1]]);
            acc += s as f32 / 32768.0;
        }
        mono.push(acc / ch as f32);
    }
    Ok((mono, info.sample_rate.max(1)))
}

fn resample_f32(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if input.is_empty() || src_rate == 0 || dst_rate == 0 || src_rate == dst_rate {
        return input.to_vec();
    }
    let out_len = ((input.len() as u64) * (dst_rate as u64) / (src_rate as u64)).max(1) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = (i as f64) * (src_rate as f64) / (dst_rate as f64);
        let i0 = src.floor() as usize;
        let i1 = (i0 + 1).min(input.len() - 1);
        let frac = (src - i0 as f64) as f32;
        out.push(input[i0] * (1.0 - frac) + input[i1] * frac);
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
    let device = input_device(device_id)?;
    let supported = device
        .default_input_config()
        .map_err(|e| format!("Could not read microphone format: {}", e))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.clone().into();
    let src_rate = config.sample_rate.0;
    let channels = config.channels as usize;
    let started = Instant::now();
    let pending = Arc::new(Mutex::new(Vec::<i16>::new()));

    let err_fn = |err| {
        eprintln!("microphone stream error: {}", err);
    };

    let pending_cb = pending.clone();
    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            &config,
            move |data: &[f32], _| ingest_f32(data, channels, &pending_cb),
            err_fn,
            None,
        ),
        SampleFormat::I16 => device.build_input_stream(
            &config,
            move |data: &[i16], _| ingest_i16(data, channels, &pending_cb),
            err_fn,
            None,
        ),
        SampleFormat::U16 => device.build_input_stream(
            &config,
            move |data: &[u16], _| ingest_u16(data, channels, &pending_cb),
            err_fn,
            None,
        ),
        other => return Err(format!("Unsupported microphone sample format: {:?}", other)),
    }
    .map_err(|e| format!("Could not open microphone: {}", e))?;

    stream.play().map_err(|e| format!("Could not start microphone: {}", e))?;

    while !stop_flag.load(Ordering::Relaxed) && started.elapsed() < Duration::from_secs(MAX_RECORD_SECS) {
        let mut chunk = {
            let mut guard = pending.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        if !chunk.is_empty() {
            chunk = resample_to_16k(&chunk, src_rate);
            let rms = compute_rms(&chunk);
            level_bits.store(rms.to_bits(), Ordering::Relaxed);
            let peak = f32::from_bits(peak_bits.load(Ordering::Relaxed));
            if rms > peak {
                peak_bits.store(rms.to_bits(), Ordering::Relaxed);
            }
            samples_out.lock().unwrap().extend_from_slice(&chunk);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
    Ok(())
}

fn ingest_f32(data: &[f32], channels: usize, pending: &Mutex<Vec<i16>>) {
    let mut mono = Vec::with_capacity(data.len() / channels.max(1));
    for frame in data.chunks(channels.max(1)) {
        push_mono_i16(&mut mono, frame);
    }
    pending.lock().unwrap().extend_from_slice(&mono);
}

fn ingest_i16(data: &[i16], channels: usize, pending: &Mutex<Vec<i16>>) {
    let mut mono = Vec::with_capacity(data.len() / channels.max(1));
    for frame in data.chunks(channels.max(1)) {
        let avg = frame.iter().map(|&s| s as i32).sum::<i32>() / frame.len().max(1) as i32;
        mono.push(avg as i16);
    }
    pending.lock().unwrap().extend_from_slice(&mono);
}

fn ingest_u16(data: &[u16], channels: usize, pending: &Mutex<Vec<i16>>) {
    let mut mono = Vec::with_capacity(data.len() / channels.max(1));
    for frame in data.chunks(channels.max(1)) {
        let avg = frame
            .iter()
            .map(|&s| s as i32 - 32768)
            .sum::<i32>()
            / frame.len().max(1) as i32;
        mono.push(avg as i16);
    }
    pending.lock().unwrap().extend_from_slice(&mono);
}

pub fn capture_chunks<F>(device_id: i32, gen: u64, mut on_chunk: F) -> Result<(), String>
where
    F: FnMut(&[i16]),
{
    let device = input_device(device_id)?;
    let supported = device
        .default_input_config()
        .map_err(|e| format!("Could not read microphone format: {}", e))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.clone().into();
    let src_rate = config.sample_rate.0;
    let channels = config.channels as usize;
    let pending = Arc::new(Mutex::new(Vec::<i16>::new()));
    let err_fn = |err| {
        eprintln!("hands-free microphone stream error: {}", err);
    };
    let pending_cb = pending.clone();
    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            &config,
            move |data: &[f32], _| ingest_f32(data, channels, &pending_cb),
            err_fn,
            None,
        ),
        SampleFormat::I16 => device.build_input_stream(
            &config,
            move |data: &[i16], _| ingest_i16(data, channels, &pending_cb),
            err_fn,
            None,
        ),
        SampleFormat::U16 => device.build_input_stream(
            &config,
            move |data: &[u16], _| ingest_u16(data, channels, &pending_cb),
            err_fn,
            None,
        ),
        other => return Err(format!("Unsupported microphone sample format: {:?}", other)),
    }
    .map_err(|e| format!("Could not open hands-free microphone: {}", e))?;
    stream.play().map_err(|e| format!("Could not start hands-free microphone: {}", e))?;

    let mut carry = Vec::<i16>::new();
    while crate::handsfree::handsfree_capture_active(gen) {
        let mut chunk = {
            let mut guard = pending.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        if !chunk.is_empty() {
            chunk = resample_to_16k(&chunk, src_rate);
            carry.extend_from_slice(&chunk);
            while carry.len() >= 800 {
                let frame: Vec<i16> = carry.drain(..800).collect();
                on_chunk(&frame);
            }
        } else {
            std::thread::sleep(Duration::from_millis(12));
        }
    }
    drop(stream);
    Ok(())
}

fn play_samples_blocking(
    device_id: i32,
    samples: Vec<f32>,
    src_rate: u32,
    volume: f32,
    session_gen: Option<u64>,
) -> Result<i32, String> {
    let device = output_device(device_id)?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("Could not read output format: {}", e))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.clone().into();
    let dst_rate = config.sample_rate.0;
    let channels = config.channels as usize;
    let mut pcm = resample_f32(&samples, src_rate, dst_rate);
    let vol = clamp_volume(volume);
    for s in &mut pcm {
        *s *= vol;
    }
    let queue = Arc::new(Mutex::new(VecDeque::from(pcm)));
    let finished = Arc::new(AtomicBool::new(false));
    let err_fn = |err| {
        eprintln!("audio output stream error: {}", err);
    };

    let queue_cb = queue.clone();
    let finished_cb = finished.clone();
    let stream = match sample_format {
        SampleFormat::F32 => device.build_output_stream(
            &config,
            move |data: &mut [f32], _| fill_f32(data, channels, &queue_cb, &finished_cb),
            err_fn,
            None,
        ),
        SampleFormat::I16 => device.build_output_stream(
            &config,
            move |data: &mut [i16], _| fill_i16(data, channels, &queue_cb, &finished_cb),
            err_fn,
            None,
        ),
        SampleFormat::U16 => device.build_output_stream(
            &config,
            move |data: &mut [u16], _| fill_u16(data, channels, &queue_cb, &finished_cb),
            err_fn,
            None,
        ),
        other => return Err(format!("Unsupported output sample format: {:?}", other)),
    }
    .map_err(|e| format!("Could not open audio output: {}", e))?;

    IS_SPEAKING.store(true, Ordering::SeqCst);
    stream.play().map_err(|e| format!("Could not start audio output: {}", e))?;
    while !finished.load(Ordering::SeqCst) {
        if let Some(gen) = session_gen {
            if !is_playback_session_active(gen) {
                break;
            }
        } else if PLAY_GEN.load(Ordering::SeqCst) != 0 && !IS_SPEAKING.load(Ordering::SeqCst) {
            break;
        }
        if !IS_SPEAKING.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    drop(stream);
    IS_SPEAKING.store(false, Ordering::SeqCst);
    SPEAKING_ENDED_MS.store(epoch_ms(), Ordering::SeqCst);
    Ok(device_id)
}

fn fill_f32(data: &mut [f32], channels: usize, queue: &Mutex<VecDeque<f32>>, finished: &AtomicBool) {
    let ch = channels.max(1);
    for frame in data.chunks_mut(ch) {
        let sample = queue.lock().unwrap().pop_front().unwrap_or(0.0);
        for out in frame.iter_mut() {
            *out = sample;
        }
    }
    if queue.lock().unwrap().is_empty() {
        finished.store(true, Ordering::SeqCst);
    }
}

fn fill_i16(data: &mut [i16], channels: usize, queue: &Mutex<VecDeque<f32>>, finished: &AtomicBool) {
    let ch = channels.max(1);
    for frame in data.chunks_mut(ch) {
        let sample = queue.lock().unwrap().pop_front().unwrap_or(0.0);
        let v = sample_to_i16(sample);
        for out in frame.iter_mut() {
            *out = v;
        }
    }
    if queue.lock().unwrap().is_empty() {
        finished.store(true, Ordering::SeqCst);
    }
}

fn fill_u16(data: &mut [u16], channels: usize, queue: &Mutex<VecDeque<f32>>, finished: &AtomicBool) {
    let ch = channels.max(1);
    for frame in data.chunks_mut(ch) {
        let sample = queue.lock().unwrap().pop_front().unwrap_or(0.0);
        let v = (sample_to_i16(sample) as i32 + 32768) as u16;
        for out in frame.iter_mut() {
            *out = v;
        }
    }
    if queue.lock().unwrap().is_empty() {
        finished.store(true, Ordering::SeqCst);
    }
}

pub fn play_wav(wav: Vec<u8>, device_id: i32, volume: f32) -> Result<i32, String> {
    let gen = PLAY_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let (samples, rate) = decode_wav_mono_f32(&wav)?;
    let vol = clamp_volume(volume);
    let scaled: Vec<f32> = samples.iter().map(|s| *s * vol).collect();
    crate::aec::push_playback_f32(&scaled, rate);
    play_samples_blocking(device_id, samples, rate, volume, Some(gen))
}

pub fn spawn_queue_player(
    session_gen: u64,
    device_id: i32,
    volume: f32,
    wav_rx: Receiver<Vec<u8>>,
    done_tx: tokio::sync::oneshot::Sender<()>,
    on_done: Option<Box<dyn FnOnce() + Send>>,
) {
    std::thread::spawn(move || {
        let device = match output_device(device_id) {
            Ok(d) => d,
            Err(_) => {
                if let Some(cb) = on_done {
                    cb();
                }
                let _ = done_tx.send(());
                return;
            }
        };
        let supported = match device.default_output_config() {
            Ok(c) => c,
            Err(_) => {
                if let Some(cb) = on_done {
                    cb();
                }
                let _ = done_tx.send(());
                return;
            }
        };
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.clone().into();
        let dst_rate = config.sample_rate.0;
        let channels = config.channels as usize;
        let queue = Arc::new(Mutex::new(VecDeque::<f32>::new()));
        let input_done = Arc::new(AtomicBool::new(false));
        let err_fn = |err| {
            eprintln!("streaming audio output error: {}", err);
        };
        let queue_cb = queue.clone();
        let done_cb = input_done.clone();
        let stream = match sample_format {
            SampleFormat::F32 => device.build_output_stream(
                &config,
                move |data: &mut [f32], _| fill_stream_f32(data, channels, &queue_cb, &done_cb),
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                &config,
                move |data: &mut [i16], _| fill_stream_i16(data, channels, &queue_cb, &done_cb),
                err_fn,
                None,
            ),
            SampleFormat::U16 => device.build_output_stream(
                &config,
                move |data: &mut [u16], _| fill_stream_u16(data, channels, &queue_cb, &done_cb),
                err_fn,
                None,
            ),
            _ => {
                if let Some(cb) = on_done {
                    cb();
                }
                let _ = done_tx.send(());
                return;
            }
        };
        let Ok(stream) = stream else {
            if let Some(cb) = on_done {
                cb();
            }
            let _ = done_tx.send(());
            return;
        };
        IS_SPEAKING.store(true, Ordering::SeqCst);
        let _ = stream.play();
        let vol = clamp_volume(volume);
        while is_playback_session_active(session_gen) {
            match wav_rx.recv_timeout(Duration::from_millis(30)) {
                Ok(wav) => {
                    if let Ok((mut samples, rate)) = decode_wav_mono_f32(&wav) {
                        samples = resample_f32(&samples, rate, dst_rate);
                        for s in &mut samples {
                            *s *= vol;
                        }
                        crate::aec::push_playback_f32(&samples, dst_rate);
                        queue.lock().unwrap().extend(samples);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        input_done.store(true, Ordering::SeqCst);
        while is_playback_session_active(session_gen) && !queue.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(12));
        }
        drop(stream);
        IS_SPEAKING.store(false, Ordering::SeqCst);
        SPEAKING_ENDED_MS.store(epoch_ms(), Ordering::SeqCst);
        if let Some(cb) = on_done {
            cb();
        }
        let _ = done_tx.send(());
    });
}

fn fill_stream_f32(data: &mut [f32], channels: usize, queue: &Mutex<VecDeque<f32>>, input_done: &AtomicBool) {
    let ch = channels.max(1);
    let mut q = queue.lock().unwrap();
    for frame in data.chunks_mut(ch) {
        let sample = q.pop_front().unwrap_or(0.0);
        for out in frame.iter_mut() {
            *out = sample;
        }
    }
    let _ = input_done;
}

fn fill_stream_i16(data: &mut [i16], channels: usize, queue: &Mutex<VecDeque<f32>>, input_done: &AtomicBool) {
    let ch = channels.max(1);
    let mut q = queue.lock().unwrap();
    for frame in data.chunks_mut(ch) {
        let sample = q.pop_front().unwrap_or(0.0);
        let v = sample_to_i16(sample);
        for out in frame.iter_mut() {
            *out = v;
        }
    }
    let _ = input_done;
}

fn fill_stream_u16(data: &mut [u16], channels: usize, queue: &Mutex<VecDeque<f32>>, input_done: &AtomicBool) {
    let ch = channels.max(1);
    let mut q = queue.lock().unwrap();
    for frame in data.chunks_mut(ch) {
        let sample = q.pop_front().unwrap_or(0.0);
        let v = (sample_to_i16(sample) as i32 + 32768) as u16;
        for out in frame.iter_mut() {
            *out = v;
        }
    }
    let _ = input_done;
}
