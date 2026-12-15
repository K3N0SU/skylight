
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct XTarget {
    pub display: u32,
    pub cookie: [u8; 16],
    pub pulse_server: Option<String>,
    pub uid: u32,
    pub gid: u32,
}

pub trait Desktop: Send + Sync {
    fn target(&self) -> XTarget;
    fn is_alive(&self) -> bool;
    fn terminate(&self);
    fn stats(&self) -> Option<serde_json::Value> {
        None
    }
}

#[derive(Debug)]
pub enum LaunchError {
    DisplayBusy,
    Failed(String),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchError::DisplayBusy => write!(f, "display busy"),
            LaunchError::Failed(s) => write!(f, "{s}"),
        }
    }
}

pub trait Launcher: Send + Sync {
    fn launch(&self, user: &str, display: u32) -> Result<Arc<dyn Desktop>, LaunchError>;
}

pub struct Session {
    pub user: String,
    pub display: u32,
    pub desktop: Arc<dyn Desktop>,
    pub created: Instant,
    viewers: AtomicUsize,
    last_active: Mutex<Instant>,
}

impl Session {
    pub fn viewers(&self) -> usize {
        self.viewers.load(Ordering::SeqCst)
    }
    pub fn touch(&self, now: Instant) {
        *self.last_active.lock().unwrap() = now;
    }
    pub fn last_active(&self) -> Instant {
        *self.last_active.lock().unwrap()
    }
}

pub struct ViewerGuard {
    session: Arc<Session>,
}

impl ViewerGuard {
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.session.viewers.fetch_sub(1, Ordering::SeqCst);
        self.session.touch(Instant::now());
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionInfo {
    pub user: String,
    pub display: u32,
    pub viewers: usize,
    pub age_s: u64,
    pub idle_s: u64,
    pub stats: Option<serde_json::Value>,
}

#[derive(Debug)]
pub enum SessionError {
    TooManySessions,
    Launch(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::TooManySessions => write!(f, "server is at its session limit"),
            SessionError::Launch(s) => write!(f, "could not start desktop: {s}"),
        }
    }
}

pub struct SessionManager {
    launcher: Arc<dyn Launcher>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    reserved: Mutex<HashSet<u32>>,
    user_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub idle_timeout: Duration,
    pub max_sessions: usize,
    pub display_base: u32,
}

impl SessionManager {
    pub fn new(launcher: Arc<dyn Launcher>, idle_timeout: Duration, max_sessions: usize, display_base: u32) -> Self {
        SessionManager {
            launcher,
            sessions: Mutex::new(HashMap::new()),
            reserved: Mutex::new(HashSet::new()),
            user_locks: Mutex::new(HashMap::new()),
            idle_timeout,
            max_sessions,
            display_base,
        }
    }

    fn user_lock(&self, user: &str) -> Arc<Mutex<()>> {
        self.user_locks.lock().unwrap().entry(user.to_string()).or_default().clone()
    }

    fn reserve_display(&self, skip: &HashSet<u32>) -> u32 {
        let sessions = self.sessions.lock().unwrap();
        let mut reserved = self.reserved.lock().unwrap();
        let used: HashSet<u32> = sessions.values().map(|s| s.display).collect();
        let mut d = self.display_base;
        while used.contains(&d) || reserved.contains(&d) || skip.contains(&d) {
            d += 1;
        }
        reserved.insert(d);
        d
    }

    pub fn get_or_create(&self, user: &str) -> Result<Arc<Session>, SessionError> {
        let lock = self.user_lock(user);
        let _g = lock.lock().unwrap();

        let dead = {
            let mut sessions = self.sessions.lock().unwrap();
            match sessions.get(user) {
                Some(s) if s.desktop.is_alive() => return Ok(s.clone()),
                Some(_) => sessions.remove(user),
                None => None,
            }
        };
        if let Some(d) = dead {
            tracing::warn!(user, dpy = d.display, "desktop died, starting a new one");
            d.desktop.terminate();
        }
        if self.sessions.lock().unwrap().len() >= self.max_sessions {
            return Err(SessionError::TooManySessions);
        }

        let mut busy = HashSet::new();
        for _attempt in 0..32 {
            let display = self.reserve_display(&busy);
            let r = self.launcher.launch(user, display);
            self.reserved.lock().unwrap().remove(&display);
            match r {
                Ok(desktop) => {
                    let now = Instant::now();
                    let s = Arc::new(Session {
                        user: user.to_string(),
                        display,
                        desktop,
                        created: now,
                        viewers: AtomicUsize::new(0),
                        last_active: Mutex::new(now),
                    });
                    self.sessions.lock().unwrap().insert(user.to_string(), s.clone());
                    let dpy = display;
                    tracing::info!(user, dpy, "session started");
                    return Ok(s);
                }
                Err(LaunchError::DisplayBusy) => {
                    busy.insert(display);
                }
                Err(LaunchError::Failed(e)) => return Err(SessionError::Launch(e)),
            }
        }
        Err(SessionError::Launch("no free display number".into()))
    }

    pub fn attach(&self, s: &Arc<Session>) -> ViewerGuard {
        s.viewers.fetch_add(1, Ordering::SeqCst);
        s.touch(Instant::now());
        ViewerGuard { session: s.clone() }
    }

    pub fn reap(&self, now: Instant) -> Vec<String> {
        let victims: Vec<Arc<Session>> = {
            let mut sessions = self.sessions.lock().unwrap();
            let names: Vec<String> = sessions
                .iter()
                .filter(|(_, s)| {
                    !s.desktop.is_alive()
                        || (s.viewers() == 0 && now.saturating_duration_since(s.last_active()) >= self.idle_timeout)
                })
                .map(|(n, _)| n.clone())
                .collect();
            names.iter().filter_map(|n| sessions.remove(n)).collect()
        };
        for s in &victims {
            tracing::info!(user = %s.user, dpy = s.display, "session ended (idle or exited)");
            s.desktop.terminate();
        }
        victims.iter().map(|s| s.user.clone()).collect()
    }

    pub fn terminate(&self, user: &str) -> bool {
        let s = self.sessions.lock().unwrap().remove(user);
        match s {
            Some(s) => {
                tracing::info!(user, "session terminated by admin");
                s.desktop.terminate();
                true
            }
            None => false,
        }
    }

    pub fn terminate_all(&self) {
        let all: Vec<Arc<Session>> = self.sessions.lock().unwrap().drain().map(|(_, s)| s).collect();
        for s in all {
            s.desktop.terminate();
        }
    }

    pub fn get(&self, user: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(user).cloned()
    }

    pub fn list(&self, now: Instant) -> Vec<SessionInfo> {
        let mut v: Vec<SessionInfo> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| SessionInfo {
                user: s.user.clone(),
                display: s.display,
                viewers: s.viewers(),
                age_s: now.saturating_duration_since(s.created).as_secs(),
                idle_s: if s.viewers() > 0 { 0 } else { now.saturating_duration_since(s.last_active()).as_secs() },
                stats: s.desktop.stats(),
            })
            .collect();
        v.sort_by(|a, b| a.user.cmp(&b.user));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct FakeDesktop {
        display: u32,
        alive: AtomicBool,
        terminated: AtomicUsize,
    }
    impl Desktop for FakeDesktop {
        fn target(&self) -> XTarget {
            XTarget { display: self.display, cookie: [0; 16], pulse_server: None, uid: 0, gid: 0 }
        }
        fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }
        fn terminate(&self) {
            self.alive.store(false, Ordering::SeqCst);
            self.terminated.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct FakeLauncher {
        launched: Mutex<Vec<Arc<FakeDesktop>>>,
        busy: HashSet<u32>,
        fail: AtomicBool,
    }
    impl Launcher for FakeLauncher {
        fn launch(&self, _user: &str, display: u32) -> Result<Arc<dyn Desktop>, LaunchError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(LaunchError::Failed("boom".into()));
            }
            if self.busy.contains(&display) {
                return Err(LaunchError::DisplayBusy);
            }
            let d = Arc::new(FakeDesktop { display, alive: AtomicBool::new(true), terminated: AtomicUsize::new(0) });
            self.launched.lock().unwrap().push(d.clone());
            Ok(d)
        }
    }

    fn mgr(l: Arc<FakeLauncher>, max: usize) -> SessionManager {
        SessionManager::new(l, Duration::from_secs(300), max, 100)
    }

    #[test]
    fn same_user_gets_same_session() {
        let l = Arc::new(FakeLauncher::default());
        let m = mgr(l.clone(), 4);
        let a = m.get_or_create("alice").unwrap();
        let b = m.get_or_create("alice").unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(l.launched.lock().unwrap().len(), 1);
    }

    #[test]
    fn users_get_distinct_displays_and_busy_ones_are_skipped() {
        let l = Arc::new(FakeLauncher { busy: [101].into_iter().collect(), ..Default::default() });
        let m = mgr(l, 4);
        assert_eq!(m.get_or_create("alice").unwrap().display, 100);
        assert_eq!(m.get_or_create("bob").unwrap().display, 102);
        assert_eq!(m.get_or_create("carol").unwrap().display, 103);
    }

    #[test]
    fn session_limit() {
        let m = mgr(Arc::new(FakeLauncher::default()), 1);
        m.get_or_create("alice").unwrap();
        assert!(matches!(m.get_or_create("bob"), Err(SessionError::TooManySessions)));
        assert!(m.get_or_create("alice").is_ok());
    }

    #[test]
    fn idle_reaping_respects_viewers() {
        let l = Arc::new(FakeLauncher::default());
        let m = mgr(l.clone(), 4);
        let s = m.get_or_create("alice").unwrap();
        let t0 = Instant::now();
        let guard = m.attach(&s);
        assert!(m.reap(t0 + Duration::from_secs(10_000)).is_empty());
        drop(guard);
        let left = s.last_active();
        assert!(m.reap(left + Duration::from_secs(299)).is_empty());
        assert_eq!(m.reap(left + Duration::from_secs(300)), vec!["alice".to_string()]);
        assert_eq!(l.launched.lock().unwrap()[0].terminated.load(Ordering::SeqCst), 1);
        assert!(m.get("alice").is_none());
        m.get_or_create("alice").unwrap();
        assert_eq!(l.launched.lock().unwrap().len(), 2);
    }

    #[test]
    fn dead_desktop_is_replaced() {
        let l = Arc::new(FakeLauncher::default());
        let m = mgr(l.clone(), 4);
        let s = m.get_or_create("alice").unwrap();
        l.launched.lock().unwrap()[0].alive.store(false, Ordering::SeqCst);
        let s2 = m.get_or_create("alice").unwrap();
        assert!(!Arc::ptr_eq(&s, &s2));
        assert_eq!(s2.display, 100, "display number is reused");
    }

    #[test]
    fn dead_desktop_is_reaped_even_with_viewers() {
        let l = Arc::new(FakeLauncher::default());
        let m = mgr(l.clone(), 4);
        let s = m.get_or_create("alice").unwrap();
        let _g = m.attach(&s);
        l.launched.lock().unwrap()[0].alive.store(false, Ordering::SeqCst);
        assert_eq!(m.reap(Instant::now()), vec!["alice".to_string()]);
    }

    #[test]
    fn launch_failure_is_reported_and_nothing_is_kept() {
        let l = Arc::new(FakeLauncher::default());
        l.fail.store(true, Ordering::SeqCst);
        let m = mgr(l, 4);
        assert!(matches!(m.get_or_create("alice"), Err(SessionError::Launch(_))));
        assert!(m.list(Instant::now()).is_empty());
    }

    #[test]
    fn terminate_all_kills_everything() {
        let l = Arc::new(FakeLauncher::default());
        let m = mgr(l.clone(), 4);
        m.get_or_create("alice").unwrap();
        m.get_or_create("bob").unwrap();
        m.terminate_all();
        assert!(l.launched.lock().unwrap().iter().all(|d| !d.is_alive()));
        assert!(m.list(Instant::now()).is_empty());
    }

    #[test]
    fn concurrent_creates_for_one_user_launch_once() {
        let l = Arc::new(FakeLauncher::default());
        let m = Arc::new(mgr(l.clone(), 4));
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let m = m.clone();
                std::thread::spawn(move || m.get_or_create("alice").unwrap().display)
            })
            .collect();
        for h in hs {
            assert_eq!(h.join().unwrap(), 100);
        }
        assert_eq!(l.launched.lock().unwrap().len(), 1);
    }
}
