//! One-time login tokens and sessions.
//!
//! Only SHA-256 hashes of tokens and session ids are kept. Hashes are compared in constant
//! time over every stored entry. Time comes from an injected clock (milliseconds), so tests
//! can move it.

use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

/// Milliseconds from any monotonic or wall clock.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// How long a login token stays valid.
pub const TOKEN_TTL_MS: i64 = 5 * 60 * 1000;
/// The name of the session cookie.
pub const COOKIE: &str = "perms_session";

const MAX_TOKENS: usize = 32;
const MAX_SESSIONS: usize = 256;

type Hash = [u8; 32];

/// SHA-256 of a text.
pub fn hash(text: &str) -> Hash {
    Sha256::digest(text.as_bytes()).into()
}

/// Compares two byte strings without stopping at the first difference. Different lengths
/// are unequal (the length is not secret here: hashes are fixed size).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 32 random bytes as 64 lower-case hex digits.
pub fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random numbers available: {e}"))?;
    Ok(to_hex(&bytes))
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // Writing to a String cannot fail.
        let _ = write!(out, "{b:02x}");
    }
    out
}

struct Token {
    hash: Hash,
    expires_ms: i64,
}

struct Session {
    hash: Hash,
    last_seen_ms: i64,
}

#[derive(Default)]
struct Inner {
    tokens: Vec<Token>,
    sessions: Vec<Session>,
}

/// Login tokens and sessions.
pub struct Auth {
    clock: Clock,
    session_ttl_ms: i64,
    inner: Mutex<Inner>,
}

impl Auth {
    pub fn new(clock: Clock, session_minutes: u64) -> Self {
        let minutes = i64::try_from(session_minutes.max(1)).unwrap_or(60);
        Self {
            clock,
            session_ttl_ms: minutes.saturating_mul(60_000),
            inner: Mutex::new(Inner::default()),
        }
    }

    /// The idle timeout of a session in seconds (for the cookie).
    pub fn session_seconds(&self) -> i64 {
        self.session_ttl_ms / 1000
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Creates a one-time token valid for five minutes; returns the token itself.
    pub fn create_token(&self) -> Result<String, String> {
        let token = random_hex()?;
        let now = (self.clock)();
        let mut inner = self.lock();
        inner.tokens.retain(|t| t.expires_ms > now);
        if inner.tokens.len() >= MAX_TOKENS {
            inner.tokens.remove(0);
        }
        inner.tokens.push(Token {
            hash: hash(&token),
            expires_ms: now.saturating_add(TOKEN_TTL_MS),
        });
        Ok(token)
    }

    /// Uses up a token. Returns a new session id when it was valid; a token never works twice.
    pub fn redeem_token(&self, token: &str) -> Option<String> {
        let wanted = hash(token);
        let now = (self.clock)();
        let valid = {
            let mut inner = self.lock();
            inner.tokens.retain(|t| t.expires_ms > now);
            let mut found: Option<usize> = None;
            for (i, t) in inner.tokens.iter().enumerate() {
                if constant_time_eq(&t.hash, &wanted) {
                    found = Some(i);
                }
            }
            found.map(|i| inner.tokens.remove(i)).is_some()
        };
        if !valid {
            return None;
        }
        let id = random_hex().ok()?;
        let mut inner = self.lock();
        let ttl = self.session_ttl_ms;
        inner.sessions.retain(|s| now - s.last_seen_ms < ttl);
        if inner.sessions.len() >= MAX_SESSIONS {
            inner.sessions.remove(0);
        }
        inner.sessions.push(Session {
            hash: hash(&id),
            last_seen_ms: now,
        });
        Some(id)
    }

    /// Whether the session id is valid; a valid session is kept alive.
    pub fn check_session(&self, id: &str) -> bool {
        let wanted = hash(id);
        let now = (self.clock)();
        let ttl = self.session_ttl_ms;
        let mut inner = self.lock();
        inner.sessions.retain(|s| now - s.last_seen_ms < ttl);
        let mut found = false;
        for s in &mut inner.sessions {
            if constant_time_eq(&s.hash, &wanted) {
                s.last_seen_ms = now;
                found = true;
            }
        }
        found
    }

    /// Ends a session.
    pub fn end_session(&self, id: &str) {
        let wanted = hash(id);
        self.lock()
            .sessions
            .retain(|s| !constant_time_eq(&s.hash, &wanted));
    }

    /// How many sessions are alive (for tests).
    #[cfg(test)]
    pub fn session_count(&self) -> usize {
        self.lock().sessions.len()
    }
}

/// The value of the session cookie in a `Cookie` header.
pub fn session_from_cookie(header: &str) -> Option<&str> {
    header.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == COOKIE && !value.is_empty()).then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;

    fn auth(minutes: u64) -> (Auth, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(1_000));
        let clock_now = Arc::clone(&now);
        let auth = Auth::new(Arc::new(move || clock_now.load(Ordering::SeqCst)), minutes);
        (auth, now)
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn random_values_are_64_hex_digits_and_differ() {
        let a = random_hex().expect("random");
        let b = random_hex().expect("random");
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn hash_is_sha256() {
        let h = hash("abc");
        assert_eq!(
            to_hex(&h),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_token_works_once() {
        let (auth, _) = auth(60);
        let token = auth.create_token().expect("token");
        let session = auth.redeem_token(&token).expect("first use");
        assert!(auth.check_session(&session));
        assert!(auth.redeem_token(&token).is_none());
    }

    #[test]
    fn a_wrong_token_does_not_use_up_the_right_one() {
        let (auth, _) = auth(60);
        let token = auth.create_token().expect("token");
        assert!(auth.redeem_token(&"0".repeat(64)).is_none());
        assert!(auth.redeem_token("").is_none());
        assert!(auth.redeem_token(&token).is_some());
    }

    #[test]
    fn a_token_expires_after_five_minutes() {
        let (auth, now) = auth(60);
        let token = auth.create_token().expect("token");
        now.fetch_add(TOKEN_TTL_MS - 1, Ordering::SeqCst);
        let again = auth.create_token().expect("token");
        assert!(auth.redeem_token(&token).is_some());
        now.fetch_add(TOKEN_TTL_MS, Ordering::SeqCst);
        assert!(auth.redeem_token(&again).is_none());
    }

    #[test]
    fn sessions_expire_when_idle_and_stay_alive_when_used() {
        let (auth, now) = auth(10);
        let token = auth.create_token().expect("token");
        let session = auth.redeem_token(&token).expect("session");
        now.fetch_add(9 * 60_000, Ordering::SeqCst);
        assert!(auth.check_session(&session), "still fresh");
        now.fetch_add(9 * 60_000, Ordering::SeqCst);
        assert!(auth.check_session(&session), "refreshed by the last check");
        now.fetch_add(10 * 60_000, Ordering::SeqCst);
        assert!(!auth.check_session(&session), "idle too long");
        assert_eq!(auth.session_count(), 0);
    }

    #[test]
    fn logout_ends_the_session() {
        let (auth, _) = auth(60);
        let token = auth.create_token().expect("token");
        let session = auth.redeem_token(&token).expect("session");
        auth.end_session(&session);
        assert!(!auth.check_session(&session));
        assert!(!auth.check_session("nonsense"));
    }

    #[test]
    fn cookie_header_parsing() {
        assert_eq!(session_from_cookie("perms_session=abc"), Some("abc"));
        assert_eq!(
            session_from_cookie("a=b; perms_session=abc; c=d"),
            Some("abc")
        );
        assert_eq!(session_from_cookie("xperms_session=abc"), None);
        assert_eq!(session_from_cookie("perms_session="), None);
        assert_eq!(session_from_cookie(""), None);
    }
}
