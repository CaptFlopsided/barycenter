//! Hidden chats and off-the-record mode.
//!
//! Hidden chats live outside the sessions folder in hidden_chats/, encrypted at
//! rest. The Hidden section is locked behind a PIN/passphrase; only a salted
//! PBKDF2-HMAC-SHA256 hash of it is stored (hidden_chats/lock.json).
//!
//! At-rest encryption:
//! - Windows with USE_DPAPI_ON_WINDOWS: DPAPI CryptProtectData, tied to the Windows user.
//! - Otherwise (Barycenter, cross-platform): ChaCha20 + HMAC-SHA256
//!   (encrypt-then-MAC) with a key derived from the PIN, held in memory only
//!   while the Hidden section is unlocked.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// When true, Windows uses DPAPI. Barycenter sets this to false so hidden chats
/// are encrypted with a key derived from the PIN on every platform.
pub const USE_DPAPI_ON_WINDOWS: bool = false;

pub const IDLE_LOCK_SECS: u64 = 600;
const PBKDF2_ITERATIONS: u32 = 150_000;
const MIN_PIN_CHARS: usize = 4;

static UNLOCKED: AtomicBool = AtomicBool::new(false);
static LAST_ACTIVITY: AtomicU64 = AtomicU64::new(0);
/// True while the active chat is hidden or off-the-record. Background writers
/// (project memory, durable runs, memory tools, diagnostics) check this.
static PRIVATE_ACTIVE: AtomicBool = AtomicBool::new(false);
static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn vault_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("hidden_chats")
}

fn lock_path(data_dir: &Path) -> PathBuf {
    vault_dir(data_dir).join("lock.json")
}

pub fn hidden_index_path(data_dir: &Path) -> PathBuf {
    vault_dir(data_dir).join("index.hidden")
}

pub fn hidden_session_path(data_dir: &Path, session_id: &str) -> PathBuf {
    vault_dir(data_dir).join(format!("{}.hidden", crate::sessions::sanitize_id(session_id)))
}

pub fn is_private_active() -> bool {
    PRIVATE_ACTIVE.load(Ordering::SeqCst)
}

pub fn set_private_active(private: bool) {
    PRIVATE_ACTIVE.store(private, Ordering::SeqCst);
}

pub fn touch() {
    LAST_ACTIVITY.store(now_secs(), Ordering::SeqCst);
}

/// Unlocked and not idle-expired. Expiry locks automatically.
pub fn is_unlocked() -> bool {
    if !UNLOCKED.load(Ordering::SeqCst) {
        return false;
    }
    let last = LAST_ACTIVITY.load(Ordering::SeqCst);
    if now_secs().saturating_sub(last) >= IDLE_LOCK_SECS {
        lock();
        return false;
    }
    true
}

pub fn lock() {
    UNLOCKED.store(false, Ordering::SeqCst);
    if let Ok(mut k) = KEY.lock() {
        if let Some(key) = k.as_mut() {
            key.iter_mut().for_each(|b| *b = 0);
        }
        *k = None;
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner);
    outer.finalize().into()
}

pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut block = salt.to_vec();
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &block);
    let mut out = u;
    for _ in 1..iterations.max(1) {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn random_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

#[derive(Serialize, Deserialize)]
struct LockFile {
    version: u32,
    kdf: String,
    iterations: u32,
    salt: String,
    hash: String,
}

pub fn pin_is_set(data_dir: &Path) -> bool {
    lock_path(data_dir).is_file()
}

fn derive_enc_key(pin: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut material = b"hidden-chat-encryption:".to_vec();
    material.extend_from_slice(pin.as_bytes());
    pbkdf2_sha256(&material, salt, iterations)
}

pub fn set_pin(data_dir: &Path, pin: &str) -> Result<(), String> {
    if pin_is_set(data_dir) {
        return Err("A hidden-chat PIN is already set.".to_string());
    }
    if pin.chars().count() < MIN_PIN_CHARS {
        return Err(format!(
            "Use at least {} characters for the PIN or passphrase.",
            MIN_PIN_CHARS
        ));
    }
    let salt = random_bytes(16);
    let hash = pbkdf2_sha256(pin.as_bytes(), &salt, PBKDF2_ITERATIONS);
    let file = LockFile {
        version: 1,
        kdf: "pbkdf2-hmac-sha256".to_string(),
        iterations: PBKDF2_ITERATIONS,
        salt: hex(&salt),
        hash: hex(&hash),
    };
    std::fs::create_dir_all(vault_dir(data_dir)).map_err(|e| e.to_string())?;
    let raw = serde_json::to_vec_pretty(&file).map_err(|e| e.to_string())?;
    std::fs::write(lock_path(data_dir), raw).map_err(|e| e.to_string())?;
    unlock_with(data_dir, pin)
}

fn unlock_with(data_dir: &Path, pin: &str) -> Result<(), String> {
    let raw = std::fs::read(lock_path(data_dir))
        .map_err(|_| "No hidden-chat PIN is set yet.".to_string())?;
    let file: LockFile =
        serde_json::from_slice(&raw).map_err(|_| "Hidden-chat lock file is unreadable.".to_string())?;
    let salt = unhex(&file.salt).ok_or_else(|| "Hidden-chat lock file is unreadable.".to_string())?;
    let expected =
        unhex(&file.hash).ok_or_else(|| "Hidden-chat lock file is unreadable.".to_string())?;
    let actual = pbkdf2_sha256(pin.as_bytes(), &salt, file.iterations);
    if !ct_eq(&expected, &actual) {
        return Err("Incorrect PIN or passphrase.".to_string());
    }
    let key = derive_enc_key(pin, &salt, file.iterations);
    if let Ok(mut k) = KEY.lock() {
        *k = Some(key);
    }
    UNLOCKED.store(true, Ordering::SeqCst);
    touch();
    Ok(())
}

pub fn unlock(data_dir: &Path, pin: &str) -> Result<(), String> {
    unlock_with(data_dir, pin)
}

fn dpapi_enabled() -> bool {
    cfg!(windows) && USE_DPAPI_ON_WINDOWS
}

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            descr: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            descr: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    const UI_FORBIDDEN: u32 = 0x1;
    const ENTROPY: &[u8] = b"hidden-chat-v1";

    fn call(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
        let input = DataBlob {
            cb_data: data.len() as u32,
            pb_data: data.as_ptr() as *mut u8,
        };
        let entropy = DataBlob {
            cb_data: ENTROPY.len() as u32,
            pb_data: ENTROPY.as_ptr() as *mut u8,
        };
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            if protect {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    UI_FORBIDDEN,
                    &mut out,
                )
            }
        };
        if ok == 0 {
            return Err("Windows could not encrypt or decrypt the hidden chat.".to_string());
        }
        let result =
            unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() };
        unsafe {
            LocalFree(out.pb_data as *mut c_void);
        }
        Ok(result)
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        call(data, true)
    }
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        call(data, false)
    }
}

// ChaCha20 (RFC 8439), implemented locally so no extra crates are needed.
fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut s = [0u32; 16];
    s[0] = 0x6170_7865;
    s[1] = 0x3320_646e;
    s[2] = 0x7962_2d32;
    s[3] = 0x6b20_6574;
    for i in 0..8 {
        s[4 + i] = u32::from_le_bytes(key[i * 4..i * 4 + 4].try_into().unwrap());
    }
    s[12] = counter;
    for i in 0..3 {
        s[13 + i] = u32::from_le_bytes(nonce[i * 4..i * 4 + 4].try_into().unwrap());
    }
    let mut w = s;
    #[allow(clippy::many_single_char_names)]
    let qr = |w: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize| {
        w[a] = w[a].wrapping_add(w[b]);
        w[d] = (w[d] ^ w[a]).rotate_left(16);
        w[c] = w[c].wrapping_add(w[d]);
        w[b] = (w[b] ^ w[c]).rotate_left(12);
        w[a] = w[a].wrapping_add(w[b]);
        w[d] = (w[d] ^ w[a]).rotate_left(8);
        w[c] = w[c].wrapping_add(w[d]);
        w[b] = (w[b] ^ w[c]).rotate_left(7);
    };
    for _ in 0..10 {
        qr(&mut w, 0, 4, 8, 12);
        qr(&mut w, 1, 5, 9, 13);
        qr(&mut w, 2, 6, 10, 14);
        qr(&mut w, 3, 7, 11, 15);
        qr(&mut w, 0, 5, 10, 15);
        qr(&mut w, 1, 6, 11, 12);
        qr(&mut w, 2, 7, 8, 13);
        qr(&mut w, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[i * 4..i * 4 + 4].copy_from_slice(&w[i].wrapping_add(s[i]).to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (i, chunk) in data.chunks(64).enumerate() {
        let block = chacha20_block(key, 1 + i as u32, nonce);
        out.extend(chunk.iter().enumerate().map(|(j, b)| b ^ block[j]));
    }
    out
}

fn subkeys(master: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    (hmac_sha256(master, b"enc"), hmac_sha256(master, b"mac"))
}

fn current_key() -> Result<[u8; 32], String> {
    KEY.lock()
        .ok()
        .and_then(|k| *k)
        .ok_or_else(|| "Hidden chats are locked.".to_string())
}

const MAGIC_DPAPI: &[u8; 4] = b"HDW1";
const MAGIC_PIN: &[u8; 4] = b"HDP1";

pub fn encrypt(plain: &[u8]) -> Result<Vec<u8>, String> {
    if dpapi_enabled() {
        #[cfg(windows)]
        {
            let mut out = MAGIC_DPAPI.to_vec();
            out.extend(dpapi::protect(plain)?);
            return Ok(out);
        }
    }
    let master = current_key()?;
    let (enc, mac) = subkeys(&master);
    let nonce_v = random_bytes(12);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&nonce_v);
    let ct = chacha20_xor(&enc, &nonce, plain);
    let mut out = MAGIC_PIN.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    let tag = hmac_sha256(&mac, &out);
    out.extend_from_slice(&tag);
    Ok(out)
}

pub fn decrypt(blob: &[u8]) -> Result<Vec<u8>, String> {
    if blob.len() < 4 {
        return Err("Hidden chat file is damaged.".to_string());
    }
    if &blob[..4] == MAGIC_DPAPI {
        #[cfg(windows)]
        {
            return dpapi::unprotect(&blob[4..]);
        }
        #[cfg(not(windows))]
        {
            return Err("This hidden chat was encrypted with Windows DPAPI.".to_string());
        }
    }
    if &blob[..4] != MAGIC_PIN || blob.len() < 4 + 12 + 32 {
        return Err("Hidden chat file is damaged.".to_string());
    }
    let master = current_key()?;
    let (enc, mac) = subkeys(&master);
    let body = &blob[..blob.len() - 32];
    let tag = &blob[blob.len() - 32..];
    if !ct_eq(&hmac_sha256(&mac, body), tag) {
        return Err("Hidden chat could not be decrypted (wrong PIN or damaged file).".to_string());
    }
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&body[4..16]);
    Ok(chacha20_xor(&enc, &nonce, &body[16..]))
}

pub fn write_encrypted(path: &Path, plain: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let blob = encrypt(plain)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, blob).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn read_encrypted(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(blob) => decrypt(&blob).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Serializes tests that touch the global lock state.
#[cfg(test)]
pub static TEST_GUARD: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_matches_known_vector() {
        let out = pbkdf2_sha256(b"passwd", b"salt", 1);
        assert_eq!(
            hex(&out),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
        let out2 = pbkdf2_sha256(b"Password", b"NaCl", 80000);
        assert_eq!(
            hex(&out2),
            "4ddcd8f60b98be21830cee5ef22701f9641a4418d04c0414aeff08876b34ab56"
        );
    }

    #[test]
    fn chacha20_matches_rfc8439_block() {
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        let nonce: [u8; 12] = [0, 0, 0, 9, 0, 0, 0, 0x4a, 0, 0, 0, 0];
        let block = chacha20_block(&key, 1, &nonce);
        assert_eq!(hex(&block[..16]), "10f1e7e4d13b5915500fdd1fa32071c4");
    }

    #[test]
    fn pin_hash_unlock_lock_and_encryption_roundtrip() {
        let _g = TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("hidden-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!pin_is_set(&dir));
        assert!(set_pin(&dir, "abc").is_err());
        set_pin(&dir, "correct horse").unwrap();
        assert!(pin_is_set(&dir));
        let stored = std::fs::read_to_string(lock_path(&dir)).unwrap();
        assert!(!stored.contains("correct horse"));
        lock();
        assert!(!is_unlocked());
        assert!(unlock(&dir, "wrong").is_err());
        assert!(!is_unlocked());
        unlock(&dir, "correct horse").unwrap();
        assert!(is_unlocked());
        let path = hidden_session_path(&dir, "sess_abc");
        write_encrypted(&path, b"secret-marker-text").unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("secret-marker-text"));
        assert_eq!(read_encrypted(&path).unwrap().unwrap(), b"secret-marker-text");
        if !dpapi_enabled() {
            lock();
            assert!(read_encrypted(&path).is_err());
            unlock(&dir, "correct horse").unwrap();
            let mut bad = raw.clone();
            let n = bad.len();
            bad[n - 1] ^= 1;
            std::fs::write(&path, bad).unwrap();
            assert!(read_encrypted(&path).is_err());
        }
        lock();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
