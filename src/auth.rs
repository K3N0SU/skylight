
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::RngCore;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub fn valid_username(u: &str) -> bool {
    let b = u.as_bytes();
    !b.is_empty()
        && b.len() <= 24
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

pub fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(password.as_bytes(), &salt).expect("argon2 hash").to_string()
}

pub fn verify_password(phc: &str, password: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(h) => Argon2::default().verify_password(password.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

fn dummy_hash() -> &'static str {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| hash_password(&hex(&random_bytes::<16>())))
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub struct UserDb {
    path: PathBuf,
}

impl UserDb {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        UserDb { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn parse(text: &str) -> HashMap<String, String> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_once(':'))
            .filter(|(u, h)| valid_username(u) && h.starts_with("$argon2"))
            .map(|(u, h)| (u.to_string(), h.to_string()))
            .collect()
    }

    pub fn load(&self) -> io::Result<HashMap<String, String>> {
        match std::fs::read_to_string(&self.path) {
            Ok(t) => Ok(Self::parse(&t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(e),
        }
    }

    pub fn set_password(&self, user: &str, password: &str) -> io::Result<()> {
        if !valid_username(user) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "username must match [a-z][a-z0-9_-]{0,23}"));
        }
        if password.len() < 8 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "password must be at least 8 characters"));
        }
        let mut users = self.load()?;
        users.insert(user.to_string(), hash_password(password));
        let mut names: Vec<_> = users.keys().cloned().collect();
        names.sort();
        let mut out = String::from("# skylight accounts: name:argon2id-hash\n");
        for n in names {
            out.push_str(&format!("{}:{}\n", n, users[&n]));
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(out.as_bytes())?;
        }
        std::fs::rename(tmp, &self.path)
    }

    pub fn verify(&self, user: &str, password: &str) -> io::Result<bool> {
        let users = self.load()?;
        Ok(match users.get(user) {
            Some(h) => verify_password(h, password),
            None => {
                let _ = verify_password(dummy_hash(), password);
                false
            }
        })
    }
}

pub struct TokenStore {
    ttl: Duration,
    tokens: Mutex<HashMap<String, (String, Instant)>>,
}

impl TokenStore {
    pub fn new(ttl: Duration) -> Self {
        TokenStore { ttl, tokens: Mutex::new(HashMap::new()) }
    }

    pub fn issue(&self, user: &str, now: Instant) -> String {
        let t = hex(&random_bytes::<32>());
        self.tokens.lock().unwrap().insert(t.clone(), (user.to_string(), now + self.ttl));
        t
    }

    pub fn check(&self, token: &str, now: Instant) -> Option<String> {
        let mut m = self.tokens.lock().unwrap();
        match m.get(token) {
            Some((u, exp)) if *exp > now => Some(u.clone()),
            Some(_) => {
                m.remove(token);
                None
            }
            None => None,
        }
    }

    pub fn revoke(&self, token: &str) {
        self.tokens.lock().unwrap().remove(token);
    }

    pub fn purge(&self, now: Instant) {
        self.tokens.lock().unwrap().retain(|_, (_, exp)| *exp > now);
    }
}

pub struct RateLimiter {
    window: Duration,
    max_failures: usize,
    failures: Mutex<HashMap<String, Vec<Instant>>>,
}

impl RateLimiter {
    pub fn new(window: Duration, max_failures: usize) -> Self {
        RateLimiter { window, max_failures, failures: Mutex::new(HashMap::new()) }
    }

    pub fn allowed(&self, key: &str, now: Instant) -> bool {
        let mut m = self.failures.lock().unwrap();
        let Some(v) = m.get_mut(key) else { return true };
        v.retain(|t| now.duration_since(*t) < self.window);
        if v.is_empty() {
            m.remove(key);
            return true;
        }
        v.len() < self.max_failures
    }

    pub fn fail(&self, key: &str, now: Instant) {
        self.failures.lock().unwrap().entry(key.to_string()).or_default().push(now);
    }

    pub fn succeed(&self, key: &str) {
        self.failures.lock().unwrap().remove(key);
    }
}

pub fn token_from_cookie(header: &str) -> Option<&str> {
    header.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("sky="))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames() {
        assert!(valid_username("alice"));
        assert!(valid_username("a1_b-c"));
        assert!(!valid_username(""));
        assert!(!valid_username("Alice"));
        assert!(!valid_username("1abc"));
        assert!(!valid_username("a b"));
        assert!(!valid_username("../etc"));
        assert!(!valid_username(&"a".repeat(25)));
    }

    #[test]
    fn hash_and_verify() {
        let h = hash_password("correct horse");
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password(&h, "correct horse"));
        assert!(!verify_password(&h, "correct horsE"));
        assert!(!verify_password("not a hash", "x"));
        assert_ne!(h, hash_password("correct horse"));
    }

    #[test]
    fn user_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!("sky-auth-{}", hex(&random_bytes::<6>())));
        let db = UserDb::new(dir.join("users"));
        assert!(db.load().unwrap().is_empty());
        db.set_password("alice", "password-1").unwrap();
        db.set_password("bob", "password-2").unwrap();
        db.set_password("alice", "password-3").unwrap();
        assert_eq!(db.load().unwrap().len(), 2);
        assert!(db.verify("alice", "password-3").unwrap());
        assert!(!db.verify("alice", "password-1").unwrap());
        assert!(db.verify("bob", "password-2").unwrap());
        assert!(!db.verify("carol", "password-2").unwrap());
        assert!(db.set_password("Bad Name", "password-1").is_err());
        assert!(db.set_password("dave", "short").is_err());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(db.path()).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_ignores_junk() {
        let m = UserDb::parse("# comment\n\nalice:$argon2id$x\nBAD:$argon2id$y\nbob:plain\nnocolon\n");
        assert_eq!(m.len(), 1);
        assert!(m.contains_key("alice"));
    }

    #[test]
    fn tokens_expire_and_revoke() {
        let s = TokenStore::new(Duration::from_secs(60));
        let t0 = Instant::now();
        let tok = s.issue("alice", t0);
        assert_eq!(tok.len(), 64);
        assert_eq!(s.check(&tok, t0 + Duration::from_secs(59)).as_deref(), Some("alice"));
        assert_eq!(s.check(&tok, t0 + Duration::from_secs(61)), None);
        let tok2 = s.issue("bob", t0);
        s.revoke(&tok2);
        assert_eq!(s.check(&tok2, t0), None);
        assert_eq!(s.check("nonsense", t0), None);
    }

    #[test]
    fn rate_limit_window() {
        let r = RateLimiter::new(Duration::from_secs(60), 3);
        let t0 = Instant::now();
        for i in 0..3 {
            assert!(r.allowed("ip", t0 + Duration::from_secs(i)));
            r.fail("ip", t0 + Duration::from_secs(i));
        }
        assert!(!r.allowed("ip", t0 + Duration::from_secs(10)));
        assert!(r.allowed("other", t0 + Duration::from_secs(10)));
        assert!(r.allowed("ip", t0 + Duration::from_secs(61)));
        r.succeed("ip");
        assert!(r.allowed("ip", t0 + Duration::from_secs(11)));
    }

    #[test]
    fn cookie_parsing() {
        assert_eq!(token_from_cookie("a=1; sky=abc; b=2"), Some("abc"));
        assert_eq!(token_from_cookie("sky=xyz"), Some("xyz"));
        assert_eq!(token_from_cookie("skyx=1"), None);
    }
}
