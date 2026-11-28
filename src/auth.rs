//! Auth primitives: bearer token check, admin password hashing, sessions and
//! a global login rate limiter.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use subtle::ConstantTimeEq;

/// True when `header_value` is exactly `Bearer <expected>` (constant-time compare).
pub fn token_matches(expected: &str, header_value: Option<&str>) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(presented) = header_value.and_then(|h| h.strip_prefix("Bearer ")) else {
        return false;
    };
    // The token length is not secret, so an early length check is fine.
    if presented.len() != expected.len() {
        return false;
    }
    presented.as_bytes().ct_eq(expected.as_bytes()).into()
}

/// Hash a password as an argon2id PHC string.
pub fn hash_password(pw: &str) -> anyhow::Result<String> {
    let hash = Argon2::default()
        .hash_password(pw.as_bytes())
        .map_err(|e| anyhow!("hashing password: {e}"))?;
    Ok(hash.to_string())
}

/// Verify a password against a PHC string. A malformed hash yields false.
pub fn verify_password(hash: &str, pw: &str) -> bool {
    Argon2::default()
        .verify_password(pw.as_bytes(), hash)
        .is_ok()
}

/// In-memory admin sessions with a fixed TTL.
pub struct SessionStore {
    ttl: Duration,
    sessions: Mutex<HashMap<String, Instant>>,
}

impl SessionStore {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Create a session: 32 random bytes, hex encoded.
    pub fn create(&self) -> String {
        let mut bytes = [0u8; 32];
        rand::fill(&mut bytes);
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let expires = Instant::now() + self.ttl;
        self.lock().insert(id.clone(), expires);
        id
    }

    /// True if the session exists and has not expired; purges expired entries.
    pub fn valid(&self, id: &str) -> bool {
        let now = Instant::now();
        let mut map = self.lock();
        map.retain(|_, exp| *exp > now);
        map.contains_key(id)
    }

    pub fn remove(&self, id: &str) {
        self.lock().remove(id);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Global (not per-IP) login failure limiter: single admin.
pub struct LoginLimiter {
    max_failures: u32,
    window: Duration,
    failures: Mutex<Vec<Instant>>,
}

impl LoginLimiter {
    pub fn new(max_failures: u32, window: Duration) -> Self {
        Self {
            max_failures,
            window,
            failures: Mutex::new(Vec::new()),
        }
    }

    /// False once `max_failures` failures happened within the window.
    pub fn allowed(&self) -> bool {
        let mut f = self.lock();
        Self::prune(&mut f, self.window);
        f.len() < self.max_failures as usize
    }

    pub fn record_failure(&self) {
        let mut f = self.lock();
        Self::prune(&mut f, self.window);
        f.push(Instant::now());
    }

    fn prune(f: &mut Vec<Instant>, window: Duration) {
        let now = Instant::now();
        f.retain(|t| now.duration_since(*t) < window);
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Instant>> {
        self.failures.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Set or replace the top-level `admin_password_hash`, preserving everything else.
pub fn write_hash(config_text: &str, hash: &str) -> anyhow::Result<String> {
    let mut doc: toml_edit::DocumentMut = config_text.parse().context("parsing config TOML")?;
    doc["admin_password_hash"] = toml_edit::value(hash);
    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn empty_expected_token_never_matches() {
        assert!(!token_matches("", Some("Bearer ")));
        assert!(!token_matches("", Some("Bearer x")));
    }

    #[test]
    fn bearer_ok() {
        assert!(token_matches("abc", Some("Bearer abc")));
    }
    #[test]
    fn bearer_wrong_token() {
        assert!(!token_matches("abc", Some("Bearer abd")));
        assert!(!token_matches("abc", Some("Bearer abcd")));
    }
    #[test]
    fn bearer_missing_prefix() {
        assert!(!token_matches("abc", Some("abc")));
        assert!(!token_matches("abc", Some("bearer abc")));
    }
    #[test]
    fn bearer_none() {
        assert!(!token_matches("abc", None));
    }
    #[test]
    fn password_roundtrip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password(&h, "correct horse battery"));
    }
    #[test]
    fn password_wrong() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(!verify_password(&h, "nope"));
        assert!(!verify_password("not a phc string", "nope"));
    }
    #[test]
    fn session_expires() {
        let s = SessionStore::new(Duration::from_millis(50));
        let id = s.create();
        assert_eq!(id.len(), 64);
        assert!(s.valid(&id));
        sleep(Duration::from_millis(80));
        assert!(!s.valid(&id));
    }
    #[test]
    fn session_removed() {
        let s = SessionStore::new(Duration::from_secs(60));
        let id = s.create();
        s.remove(&id);
        assert!(!s.valid(&id));
        assert!(!s.valid("unknown"));
    }
    #[test]
    fn limiter_blocks_after_5_then_recovers() {
        let l = LoginLimiter::new(5, Duration::from_millis(100));
        for _ in 0..5 {
            assert!(l.allowed());
            l.record_failure();
        }
        assert!(!l.allowed());
        sleep(Duration::from_millis(130));
        assert!(l.allowed());
    }
    #[test]
    fn set_password_preserves_comments() {
        let text = "# my config\nport = 7878 # port\nadmin_password_hash = \"old\"\n\n[x]\na = 1\n";
        let out = write_hash(text, "NEW").unwrap();
        assert!(out.contains("# my config"));
        assert!(out.contains("# port"));
        assert!(out.contains("admin_password_hash = \"NEW\""));
        assert!(!out.contains("old"));
        assert!(out.contains("[x]\na = 1"));
    }
    #[test]
    fn set_password_appends_when_absent() {
        let text = "# c\nport = 1\n[x]\na = 1\n";
        let out = write_hash(text, "H").unwrap();
        assert!(out.contains("# c"));
        let doc: toml_edit::DocumentMut = out.parse().unwrap();
        assert_eq!(doc["admin_password_hash"].as_str(), Some("H"));
        assert_eq!(doc["x"]["a"].as_integer(), Some(1));
        assert!(
            doc["x"]
                .as_table()
                .unwrap()
                .get("admin_password_hash")
                .is_none()
        );
    }
}
