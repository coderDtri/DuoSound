//! Security primitives: CSPRNG pairing codes, constant-time comparisons,
//! persisted TLS 1.3 cert/key bundle, hashed long-lived reconnect token store
//! (NEVER stores ephemeral UDP keys), and per-IP sliding-window rate limiter.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

/// 32 unambiguous uppercase characters (excludes 0, 1, I, O).
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const CODE_LEN: usize = 6;

pub fn generate_pairing_code() -> String {
    let mut bytes = [0u8; CODE_LEN];
    OsRng.fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|b| CODE_ALPHABET[(*b as usize) % CODE_ALPHABET.len()] as char)
        .collect()
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.ct_eq(b).into()
}

pub fn generate_session_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    OsRng.fill_bytes(&mut key);
    key
}

pub fn generate_session_id() -> u32 {
    let mut b = [0u8; 4];
    OsRng.fill_bytes(&mut b);
    let v = u32::from_be_bytes(b);
    if v == 0 { 1 } else { v }
}

pub fn generate_device_id() -> String {
    let mut b = [0u8; 8];
    OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

pub fn generate_token() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    hex::encode(digest)
}

pub fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local).join("DuoSound");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config").join("duosound-v2");
    }
    PathBuf::from(".duosound-data")
}

/// Persisted self-signed TLS 1.3 certificate & private key for stable QR/TOFU pinning.
#[derive(Clone)]
pub struct CertBundle {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_fp: String,
}

impl CertBundle {
    pub fn load_or_create(data_dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let cert_path = data_dir.join("server-cert.pem");
        let key_path = data_dir.join("server-key.pem");
        let fp_path = data_dir.join("server-cert.fp");

        if cert_path.exists() && key_path.exists() {
            let cert_pem = std::fs::read_to_string(&cert_path)?;
            let key_pem = std::fs::read_to_string(&key_path)?;
            if !cert_pem.is_empty() && !key_pem.is_empty() {
                // Recompute fingerprint directly from cert DER (never blindly trust cached .fp file)
                let computed_fp = compute_pem_cert_fp(&cert_pem)?;
                let _ = atomic_write(&fp_path, computed_fp.as_bytes());
                return Ok(Self {
                    cert_pem,
                    key_pem,
                    cert_fp: computed_fp,
                });
            }
        }

        let certified = rcgen::generate_simple_self_signed(vec![
            "duosound.local".to_string(),
            "localhost".to_string(),
        ])?;
        let der = certified.cert.der();
        let fp = URL_SAFE_NO_PAD.encode(Sha256::digest(der.as_ref()));
        let cert_pem = certified.cert.pem();
        let key_pem = certified.key_pair.serialize_pem();

        atomic_write(&cert_path, cert_pem.as_bytes())?;
        atomic_write(&key_path, key_pem.as_bytes())?;
        atomic_write(&fp_path, fp.as_bytes())?;
        restrict_file_permissions(&key_path);

        Ok(Self {
            cert_pem,
            key_pem,
            cert_fp: fp,
        })
    }
}

fn compute_pem_cert_fp(cert_pem: &str) -> anyhow::Result<String> {
    let mut b64 = String::new();
    let mut saw_begin = false;
    let mut saw_end = false;
    for line in cert_pem.lines() {
        let t = line.trim();
        if t == "-----BEGIN CERTIFICATE-----" {
            saw_begin = true;
            continue;
        }
        if t == "-----END CERTIFICATE-----" {
            if saw_begin {
                saw_end = true;
            }
            break;
        }
        if saw_begin {
            b64.push_str(t);
        }
    }
    if !saw_begin || !saw_end || b64.is_empty() {
        anyhow::bail!("invalid or truncated PEM certificate");
    }
    let der = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes())?;
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(&der)))
}

fn atomic_write(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = path.with_file_name(format!(".{fname}.tmp"));
    std::fs::write(&tmp, data)?;
    restrict_file_permissions(&tmp);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(unix)]
fn restrict_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file_permissions(_path: &Path) {
    // %LOCALAPPDATA% is scoped to the current Windows user profile by OS ACLs.
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDeviceRecord {
    pub device_id: String,
    pub name: String,
    pub token_hash: String,
    pub created_at: u64,
}

/// Persisted registry of hashed long-lived reconnect tokens.
/// UDP ChaCha20 keys are strictly ephemeral in memory and NEVER stored here.
pub struct TokenStore {
    path: PathBuf,
    devices: HashMap<String, PairedDeviceRecord>,
}

impl TokenStore {
    pub fn load(data_dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let path = data_dir.join("paired-devices.json");
        let devices = if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            match serde_json::from_str(&text) {
                Ok(d) => d,
                Err(e) => {
                    // Preserve corrupt file for inspection instead of silently wiping paired devices
                    let backup = path.with_extension("json.corrupt");
                    let _ = std::fs::copy(&path, &backup);
                    anyhow::bail!("corrupt paired-devices.json (backed up to {}): {e}", backup.display());
                }
            }
        } else {
            HashMap::new()
        };
        Ok(Self { path, devices })
    }

    fn save(&self) -> anyhow::Result<()> {
        let json = serde_json::to_string_pretty(&self.devices)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        restrict_file_permissions(&tmp);
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Registers a new paired device and returns `(device_id, plaintext_reconnect_token)`.
    pub fn add_device(&mut self, name: &str) -> anyhow::Result<(String, String)> {
        let device_id = generate_device_id();
        let token = generate_token();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let clean_name: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
        self.devices.insert(
            device_id.clone(),
            PairedDeviceRecord {
                device_id: device_id.clone(),
                name: if clean_name.is_empty() {
                    "Android Device".to_string()
                } else {
                    clean_name
                },
                token_hash: hash_token(&token),
                created_at: now,
            },
        );
        self.save()?;
        Ok((device_id, token))
    }

    pub fn verify_device(&self, device_id: &str, token: &str) -> Option<PairedDeviceRecord> {
        let rec = self.devices.get(device_id)?;
        let given_hash = hash_token(token);
        if constant_time_eq(rec.token_hash.as_bytes(), given_hash.as_bytes()) {
            Some(rec.clone())
        } else {
            None
        }
    }

    pub fn revoke(&mut self, device_id: &str) -> anyhow::Result<bool> {
        let Some(removed) = self.devices.remove(device_id) else {
            return Ok(false);
        };
        if let Err(e) = self.save() {
            // Keep in-memory state consistent with disk if save fails.
            self.devices.insert(device_id.to_string(), removed);
            return Err(e);
        }
        Ok(true)
    }

    pub fn list(&self) -> Vec<PairedDeviceRecord> {
        let mut out: Vec<_> = self.devices.values().cloned().collect();
        out.sort_by_key(|r| r.created_at);
        out
    }
}

#[derive(Debug, Default)]
struct IpAttempts {
    failures: VecDeque<Instant>,
    locked_until: Option<Instant>,
    lockout_tier: usize,
}

/// Per-IP sliding-window rate limiter:
/// Max 5 failures within 60 s -> progressive lockouts: 30 s, 120 s, 600 s.
pub struct RateLimiter {
    window: Duration,
    max_failures: usize,
    tiers: [Duration; 3],
    entries: HashMap<IpAddr, IpAttempts>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            window: Duration::from_secs(60),
            max_failures: 5,
            tiers: [
                Duration::from_secs(30),
                Duration::from_secs(120),
                Duration::from_secs(600),
            ],
            entries: HashMap::new(),
        }
    }

    pub fn check(&mut self, ip: IpAddr) -> Result<(), u64> {
        self.check_at(ip, Instant::now())
    }

    pub fn check_at(&mut self, ip: IpAddr, now: Instant) -> Result<(), u64> {
        let ip = ip.to_canonical();
        if self.entries.len() > 1024 {
            let window = self.window;
            self.entries.retain(|_, e| {
                e.locked_until.is_some_and(|u| u > now)
                    || e.failures.back().is_some_and(|t| now.duration_since(*t) <= window)
            });
        }
        let Some(entry) = self.entries.get_mut(&ip) else {
            return Ok(());
        };
        if let Some(until) = entry.locked_until {
            if now < until {
                let remaining = until.duration_since(now).as_secs().max(1);
                return Err(remaining);
            }
            entry.locked_until = None;
        }
        while entry
            .failures
            .front()
            .is_some_and(|t| now.duration_since(*t) > self.window)
        {
            entry.failures.pop_front();
        }
        Ok(())
    }

    pub fn record_failure(&mut self, ip: IpAddr) -> Option<u64> {
        self.record_failure_at(ip, Instant::now())
    }

    pub fn record_failure_at(&mut self, ip: IpAddr, now: Instant) -> Option<u64> {
        let ip = ip.to_canonical();
        let entry = self.entries.entry(ip).or_default();
        while entry
            .failures
            .front()
            .is_some_and(|t| now.duration_since(*t) > self.window)
        {
            entry.failures.pop_front();
        }
        entry.failures.push_back(now);
        if entry.failures.len() >= self.max_failures {
            let tier_idx = entry.lockout_tier.min(self.tiers.len() - 1);
            let dur = self.tiers[tier_idx];
            entry.locked_until = Some(now + dur);
            entry.lockout_tier = entry.lockout_tier.saturating_add(1);
            entry.failures.clear();
            return Some(dur.as_secs());
        }
        None
    }

    pub fn record_success(&mut self, ip: IpAddr) {
        self.entries.remove(&ip.to_canonical());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn pairing_code_uses_unambiguous_alphabet() {
        for _ in 0..50 {
            let c = generate_pairing_code();
            assert_eq!(c.len(), CODE_LEN);
            for b in c.bytes() {
                assert!(CODE_ALPHABET.contains(&b), "unexpected char {b}");
                assert!(!b"01IO".contains(&b));
            }
        }
    }

    #[test]
    fn constant_time_compare_works() {
        assert!(constant_time_eq(b"AB23CD", b"AB23CD"));
        assert!(!constant_time_eq(b"AB23CD", b"AB23CE"));
        assert!(!constant_time_eq(b"AB23CD", b"AB23"));
    }

    #[test]
    fn rate_limiter_progressive_lockout_and_reset() {
        let mut rl = RateLimiter::new();
        let ip = IpAddr::V4(Ipv4Addr::new(10, 221, 154, 50));
        let t0 = Instant::now();

        for _ in 0..4 {
            assert_eq!(rl.record_failure_at(ip, t0), None);
            assert_eq!(rl.check_at(ip, t0), Ok(()));
        }
        assert_eq!(rl.record_failure_at(ip, t0), Some(30));
        assert!(rl.check_at(ip, t0 + Duration::from_secs(5)).is_err());

        // After 30s, next 5 failures escalate to 120s
        let t1 = t0 + Duration::from_secs(31);
        assert_eq!(rl.check_at(ip, t1), Ok(()));
        for _ in 0..4 {
            assert_eq!(rl.record_failure_at(ip, t1), None);
        }
        assert_eq!(rl.record_failure_at(ip, t1), Some(120));

        // Success clears entry completely
        rl.record_success(ip);
        assert_eq!(rl.check_at(ip, t1), Ok(()));
    }

    #[test]
    fn token_store_persists_verifies_and_revokes() {
        let dir = std::env::temp_dir().join(format!("duosound-toktest-{}", generate_device_id()));
        let mut store = TokenStore::load(&dir).unwrap();
        let (id, tok) = store.add_device("Galaxy Tab A9+").unwrap();
        assert!(store.verify_device(&id, &tok).is_some());
        assert!(store.verify_device(&id, "wrong").is_none());

        // Reload from disk and verify raw token is not stored in plaintext
        let raw = std::fs::read_to_string(dir.join("paired-devices.json")).unwrap();
        assert!(!raw.contains(&tok));
        let reloaded = TokenStore::load(&dir).unwrap();
        assert!(reloaded.verify_device(&id, &tok).is_some());

        assert!(store.revoke(&id).unwrap());
        assert!(store.verify_device(&id, &tok).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cert_bundle_persists_stable_fingerprint() {
        let dir = std::env::temp_dir().join(format!("duosound-certtest-{}", generate_device_id()));
        let c1 = CertBundle::load_or_create(&dir).unwrap();
        let c2 = CertBundle::load_or_create(&dir).unwrap();
        assert_eq!(c1.cert_fp, c2.cert_fp);
        assert_eq!(c1.cert_pem, c2.cert_pem);
        let _ = std::fs::remove_dir_all(dir);
    }
}
