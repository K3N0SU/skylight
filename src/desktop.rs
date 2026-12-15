
use crate::auth::random_bytes;
use crate::session::{Desktop, LaunchError, Launcher, XTarget};
use std::ffi::CString;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct DesktopConfig {
    pub max_w: u32,
    pub max_h: u32,
    pub init_w: u32,
    pub init_h: u32,
    pub window_manager: Vec<String>,
    pub apps: Vec<Vec<String>>,
    pub isolate: bool,
    pub user_prefix: String,
    pub home_root: PathBuf,
    pub memory_max: Option<u64>,
    pub pids_max: Option<u64>,
    pub cpu_percent: Option<u32>,
    pub nofile: u64,
    pub background: u32,
    pub audio: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        DesktopConfig {
            max_w: 2560,
            max_h: 1600,
            init_w: 1280,
            init_h: 720,
            window_manager: vec!["openbox".into(), "--sm-disable".into()],
            apps: vec![vec!["xterm".into(), "-geometry".into(), "100x30+40+40".into()]],
            isolate: true,
            user_prefix: "sky-".into(),
            home_root: PathBuf::from("/var/lib/skylight/home"),
            memory_max: Some(2 << 30),
            pids_max: Some(512),
            cpu_percent: Some(200),
            nofile: 4096,
            background: 0x2e3440,
            audio: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

pub fn lookup_account(name: &str) -> Option<Account> {
    let c = CString::new(name).ok()?;
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe { libc::getpwnam_r(c.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut result) };
    if rc != 0 || result.is_null() {
        return None;
    }
    let home = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) }.to_string_lossy().into_owned();
    Some(Account { name: name.to_string(), uid: pw.pw_uid, gid: pw.pw_gid, home: PathBuf::from(home) })
}

fn ensure_account(cfg: &DesktopConfig, user: &str) -> Result<Account, LaunchError> {
    let name = format!("{}{}", cfg.user_prefix, user);
    if let Some(a) = lookup_account(&name) {
        return Ok(a);
    }
    std::fs::create_dir_all(&cfg.home_root).map_err(|e| LaunchError::Failed(format!("home root: {e}")))?;
    let home = cfg.home_root.join(user);
    let st = Command::new("useradd")
        .args(["--system", "--user-group", "--create-home", "--shell", "/bin/bash", "--home-dir"])
        .arg(&home)
        .arg(&name)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| LaunchError::Failed(format!("useradd: {e}")))?;
    if !st.status.success() {
        return Err(LaunchError::Failed(format!("useradd {name}: {}", String::from_utf8_lossy(&st.stderr).trim())));
    }
    let _ = std::fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    tracing::info!(account = %name, home = %home.display(), "created session account");
    lookup_account(&name).ok_or_else(|| LaunchError::Failed(format!("{name} missing after useradd")))
}

pub fn xauthority_bytes(display: u32, cookie: &[u8; 16]) -> Vec<u8> {
    let mut b = Vec::new();
    let mut field = |d: &[u8]| {
        b.extend_from_slice(&(d.len() as u16).to_be_bytes());
        b.extend_from_slice(d);
    };
    field(b"");
    field(display.to_string().as_bytes());
    field(b"MIT-MAGIC-COOKIE-1");
    field(cookie);
    let mut out = 0xffffu16.to_be_bytes().to_vec();
    out.extend_from_slice(&b);
    out
}

fn write_private(path: &Path, data: &[u8], uid: u32, gid: u32) -> io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(data)?;
    std::os::unix::fs::chown(path, Some(uid), Some(gid))
}

const CGROUP_ROOT: &str = "/sys/fs/cgroup";

fn setup_cgroup(cfg: &DesktopConfig, user: &str, display: u32) -> Option<PathBuf> {
    let root = Path::new(CGROUP_ROOT);
    if !root.join("cgroup.controllers").exists() {
        return None;
    }
    let base = root.join("skylight");
    let try_it = || -> io::Result<PathBuf> {
        std::fs::create_dir_all(&base)?;
        for c in ["+memory", "+pids", "+cpu"] {
            let _ = std::fs::write(root.join("cgroup.subtree_control"), c);
            let _ = std::fs::write(base.join("cgroup.subtree_control"), c);
        }
        let g = base.join(format!("{user}-{display}"));
        if g.exists() {
            let _ = std::fs::write(g.join("cgroup.kill"), "1");
            let _ = std::fs::remove_dir(&g);
        }
        std::fs::create_dir(&g)?;
        if let Some(m) = cfg.memory_max {
            std::fs::write(g.join("memory.max"), m.to_string())?;
        }
        if let Some(p) = cfg.pids_max {
            std::fs::write(g.join("pids.max"), p.to_string())?;
        }
        if let Some(c) = cfg.cpu_percent {
            std::fs::write(g.join("cpu.max"), format!("{} 100000", c as u64 * 1000))?;
        }
        Ok(g)
    };
    match try_it() {
        Ok(g) => Some(g),
        Err(e) => {
            tracing::warn!("cgroup limits unavailable ({e}); continuing with rlimits only");
            None
        }
    }
}

struct SpawnSpec<'a> {
    account: &'a Account,
    switch_user: bool,
    cgroup_procs: Option<CString>,
    nofile: u64,
    env: Vec<(String, String)>,
    log: Option<std::fs::File>,
}

fn spawn(spec: &SpawnSpec, argv: &[String]) -> io::Result<Child> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(&spec.account.home)
        .stdin(Stdio::null());
    match &spec.log {
        Some(f) => {
            cmd.stdout(f.try_clone()?).stderr(f.try_clone()?);
        }
        None => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    let cg = spec.cgroup_procs.clone();
    let (uid, gid, switch, nofile) = (spec.account.uid, spec.account.gid, spec.switch_user, spec.nofile);
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(p) = &cg {
                let fd = libc::open(p.as_ptr(), libc::O_WRONLY);
                if fd >= 0 {
                    libc::write(fd, b"0".as_ptr() as *const libc::c_void, 1);
                    libc::close(fd);
                }
            }
            let lim = libc::rlimit { rlim_cur: nofile, rlim_max: nofile };
            libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
            let core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            libc::setrlimit(libc::RLIMIT_CORE, &core);
            if switch {
                if libc::setgroups(1, &gid) < 0 || libc::setgid(gid) < 0 || libc::setuid(uid) < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::setuid(0) == 0 {
                    return Err(io::Error::new(io::ErrorKind::Other, "failed to drop root"));
                }
            }
            Ok(())
        });
    }
    cmd.spawn()
}

pub struct XvfbDesktop {
    target: XTarget,
    pub account: Account,
    children: Mutex<Vec<Child>>,
    cgroup: Option<PathBuf>,
    terminated: Mutex<bool>,
    pulse: Mutex<Option<String>>,
}

impl XvfbDesktop {
    fn xvfb_alive(&self) -> bool {
        let mut c = self.children.lock().unwrap();
        match c.first_mut() {
            Some(x) => matches!(x.try_wait(), Ok(None)),
            None => false,
        }
    }
}

impl Desktop for XvfbDesktop {
    fn target(&self) -> XTarget {
        let mut t = self.target.clone();
        t.pulse_server = self.pulse.lock().unwrap().clone();
        t
    }

    fn stats(&self) -> Option<serde_json::Value> {
        let g = self.cgroup.as_ref()?;
        let read = |f: &str| std::fs::read_to_string(g.join(f)).ok();
        let num = |f: &str| read(f).and_then(|s| s.trim().parse::<u64>().ok());
        let cpu_us = read("cpu.stat").and_then(|s| {
            s.lines().find_map(|l| l.strip_prefix("usage_usec ").and_then(|v| v.trim().parse::<u64>().ok()))
        });
        Some(serde_json::json!({
            "memory_bytes": num("memory.current"),
            "memory_max": read("memory.max").map(|s| s.trim().to_string()),
            "pids": num("pids.current"),
            "pids_max": read("pids.max").map(|s| s.trim().to_string()),
            "cpu_usec": cpu_us,
            "cgroup": g.display().to_string(),
        }))
    }

    fn is_alive(&self) -> bool {
        !*self.terminated.lock().unwrap() && self.xvfb_alive()
    }

    fn terminate(&self) {
        let mut done = self.terminated.lock().unwrap();
        if *done {
            return;
        }
        *done = true;
        let mut children = self.children.lock().unwrap();
        for c in children.iter().rev() {
            unsafe { libc::kill(-(c.id() as i32), libc::SIGTERM) };
        }
        let deadline = Instant::now() + Duration::from_millis(1500);
        for c in children.iter_mut() {
            while matches!(c.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL) };
            let _ = c.wait();
        }
        if let Some(g) = &self.cgroup {
            let _ = std::fs::write(g.join("cgroup.kill"), "1");
            for _ in 0..50 {
                if std::fs::remove_dir(g).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = std::fs::remove_file(format!("/tmp/.X{}-lock", self.target.display));
        tracing::info!(dpy = self.target.display, account = %self.account.name, "desktop terminated");
    }
}

impl Drop for XvfbDesktop {
    fn drop(&mut self) {
        self.terminate();
    }
}

pub struct XvfbLauncher {
    pub cfg: DesktopConfig,
}

fn display_in_use(display: u32) -> bool {
    if Path::new(&format!("/tmp/.X{display}-lock")).exists() || Path::new(&format!("/tmp/.X11-unix/X{display}")).exists() {
        return true;
    }
    let name = format!("/tmp/.X11-unix/X{display}");
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return false;
        }
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (i, b) in name.bytes().enumerate() {
            addr.sun_path[i + 1] = b as libc::c_char;
        }
        let len = (std::mem::size_of::<libc::sa_family_t>() + 1 + name.len()) as libc::socklen_t;
        let r = libc::connect(fd, &addr as *const _ as *const libc::sockaddr, len);
        libc::close(fd);
        r == 0
    }
}

impl Launcher for XvfbLauncher {
    fn launch(&self, user: &str, display: u32) -> Result<std::sync::Arc<dyn Desktop>, LaunchError> {
        let cfg = &self.cfg;
        let dpy = display;
        if display_in_use(display) {
            return Err(LaunchError::DisplayBusy);
        }
        let is_root = unsafe { libc::geteuid() } == 0;
        let isolate = cfg.isolate && is_root;
        let account = if isolate {
            ensure_account(cfg, user)?
        } else {
            let home = cfg.home_root.join(user);
            std::fs::create_dir_all(&home).map_err(|e| LaunchError::Failed(format!("{}: {e}", home.display())))?;
            Account {
                name: std::env::var("USER").unwrap_or_else(|_| "skylight".into()),
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
                home,
            }
        };

        let cookie: [u8; 16] = random_bytes();
        let xauth = account.home.join(".Xauthority");
        write_private(&xauth, &xauthority_bytes(display, &cookie), account.uid, account.gid)
            .map_err(|e| LaunchError::Failed(format!("xauthority: {e}")))?;

        let cgroup = if is_root { setup_cgroup(cfg, user, display) } else { None };
        let log_path = account.home.join(format!(".skylight-{display}.log"));
        let log = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&log_path).ok();
        if log.is_some() {
            let _ = std::os::unix::fs::chown(&log_path, Some(account.uid), Some(account.gid));
        }
        let audio = cfg.audio && isolate;
        let pulse_sock = account.home.join(".skylight-pulse");
        let runtime_dir = account.home.join(".skylight-run");
        let mut env = vec![
            ("DISPLAY".to_string(), format!(":{display}")),
            ("XAUTHORITY".to_string(), xauth.display().to_string()),
            ("HOME".to_string(), account.home.display().to_string()),
            ("USER".to_string(), account.name.clone()),
            ("LOGNAME".to_string(), account.name.clone()),
            ("SHELL".to_string(), "/bin/bash".to_string()),
            ("PATH".to_string(), "/usr/local/bin:/usr/bin:/bin".to_string()),
            ("LANG".to_string(), "C.UTF-8".to_string()),
        ];
        if audio {
            let _ = std::fs::create_dir_all(&runtime_dir);
            let _ = std::fs::set_permissions(&runtime_dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
            let _ = std::os::unix::fs::chown(&runtime_dir, Some(account.uid), Some(account.gid));
            let _ = std::fs::remove_file(&pulse_sock);
            env.push(("XDG_RUNTIME_DIR".to_string(), runtime_dir.display().to_string()));
            env.push(("PULSE_SERVER".to_string(), format!("unix:{}", pulse_sock.display())));
        }
        let spec = SpawnSpec {
            account: &account,
            switch_user: isolate,
            cgroup_procs: cgroup.as_ref().and_then(|g| CString::new(g.join("cgroup.procs").display().to_string()).ok()),
            nofile: cfg.nofile,
            env,
            log,
        };

        let xvfb_argv: Vec<String> = vec![
            "Xvfb".into(),
            format!(":{display}"),
            "-screen".into(),
            "0".into(),
            format!("{}x{}x24", cfg.max_w, cfg.max_h),
            "-auth".into(),
            xauth.display().to_string(),
            "-nolisten".into(),
            "tcp".into(),
            "-noreset".into(),
            "-dpi".into(),
            "96".into(),
        ];
        let xvfb = spawn(&spec, &xvfb_argv).map_err(|e| LaunchError::Failed(format!("Xvfb: {e}")))?;
        let desktop = XvfbDesktop {
            target: XTarget {
                display,
                cookie,
                pulse_server: None,
                uid: account.uid,
                gid: account.gid,
            },
            account: account.clone(),
            children: Mutex::new(vec![xvfb]),
            cgroup,
            terminated: Mutex::new(false),
            pulse: Mutex::new(None),
        };

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if !desktop.xvfb_alive() {
                let busy = display_in_use(display);
                desktop.terminate();
                return Err(if busy { LaunchError::DisplayBusy } else { LaunchError::Failed(format!("Xvfb exited, see {}", log_path.display())) });
            }
            if crate::xconn::connect(&desktop.target).is_ok() {
                break;
            }
            if Instant::now() > deadline {
                desktop.terminate();
                return Err(LaunchError::Failed("Xvfb did not start within 10s".into()));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if let Err(e) = crate::xconn::init_desktop(&desktop.target, cfg.init_w, cfg.init_h, cfg.background) {
            tracing::warn!(dpy, "desktop init: {e}");
        }

        if audio {
            let argv: Vec<String> = vec![
                "pulseaudio".into(),
                "--daemonize=no".into(),
                "--exit-idle-time=-1".into(),
                "--use-pid-file=no".into(),
                "--disable-shm=yes".into(),
                "-n".into(),
                format!("--load=module-native-protocol-unix socket={} auth-anonymous=1", pulse_sock.display()),
                "--load=module-null-sink sink_name=skylight sink_properties=device.description=Skylight".into(),
            ];
            match spawn(&spec, &argv) {
                Ok(c) => {
                    desktop.children.lock().unwrap().push(c);
                    let end = Instant::now() + Duration::from_secs(5);
                    while !pulse_sock.exists() && Instant::now() < end {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if pulse_sock.exists() {
                        desktop.pulse.lock().unwrap().replace(format!("unix:{}", pulse_sock.display()));
                    } else {
                        tracing::warn!(dpy, "pulseaudio did not start; audio disabled for this session");
                    }
                }
                Err(e) => tracing::warn!(dpy, "could not start pulseaudio: {e}"),
            }
        }
        if !cfg.window_manager.is_empty() {
            match spawn(&spec, &cfg.window_manager) {
                Ok(c) => desktop.children.lock().unwrap().push(c),
                Err(e) => tracing::warn!(dpy, "could not start {}: {e}", cfg.window_manager[0]),
            }
            if !matches!(crate::xconn::wait_for_wm(&desktop.target, Duration::from_secs(5)), Ok(true)) {
                tracing::warn!(dpy, "window manager did not announce itself; starting apps anyway");
            }
        }
        for argv in cfg.apps.iter().filter(|a| !a.is_empty()) {
            match spawn(&spec, argv) {
                Ok(c) => desktop.children.lock().unwrap().push(c),
                Err(e) => tracing::warn!(dpy, "could not start {}: {e}", argv[0]),
            }
        }
        tracing::info!(dpy, account = %account.name, uid = account.uid, isolated = isolate, "desktop started");
        Ok(std::sync::Arc::new(desktop))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xauthority_layout() {
        let b = xauthority_bytes(100, &[7; 16]);
        let mut expect = vec![0xff, 0xff, 0, 0, 0, 3, b'1', b'0', b'0', 0, 18];
        expect.extend_from_slice(b"MIT-MAGIC-COOKIE-1");
        expect.extend_from_slice(&[0, 16]);
        expect.extend_from_slice(&[7; 16]);
        assert_eq!(b, expect);
    }

    #[test]
    fn root_account_lookup() {
        let a = lookup_account("root").expect("root exists");
        assert_eq!(a.uid, 0);
        assert!(lookup_account("no-such-user-skylight").is_none());
    }
}

#[derive(Clone, Debug)]
pub struct AccountResolver {
    pub isolate: bool,
    pub user_prefix: String,
    pub home_root: PathBuf,
}

impl AccountResolver {
    pub fn from_config(cfg: &DesktopConfig) -> Self {
        let isolate = cfg.isolate && unsafe { libc::geteuid() } == 0;
        AccountResolver { isolate, user_prefix: cfg.user_prefix.clone(), home_root: cfg.home_root.clone() }
    }

    pub fn resolve(&self, user: &str) -> Option<Account> {
        if self.isolate {
            lookup_account(&format!("{}{}", self.user_prefix, user))
        } else {
            let home = self.home_root.join(user);
            home.is_dir().then(|| Account {
                name: user.to_string(),
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
                home,
            })
        }
    }
}
