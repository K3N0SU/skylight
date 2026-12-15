use clap::{Args, Parser, Subcommand, ValueEnum};
use skylight::auth::{RateLimiter, TokenStore, UserDb};
use skylight::desktop::{DesktopConfig, XvfbLauncher};
use skylight::server::{ensure_self_signed, router, AppState};
use skylight::session::SessionManager;
use skylight::viewer::ViewerConfig;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "skylight", version, about = "Linux desktop sessions in the browser")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Serve(ServeArgs),
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
}

#[derive(Subcommand)]
enum UserCmd {
    Add {
        name: String,
        #[arg(long, default_value = "/var/lib/skylight/users")]
        users: PathBuf,
    },
    List {
        #[arg(long, default_value = "/var/lib/skylight/users")]
        users: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum TlsMode {
    SelfSigned,
    Files,
    Off,
}

#[derive(Args)]
struct ServeArgs {
    #[arg(long, default_value = "0.0.0.0:8443")]
    bind: SocketAddr,
    #[arg(long, value_enum, default_value = "self-signed")]
    tls: TlsMode,
    #[arg(long)]
    cert: Option<PathBuf>,
    #[arg(long)]
    key: Option<PathBuf>,
    #[arg(long, default_value = "/var/lib/skylight")]
    state_dir: PathBuf,
    #[arg(long)]
    users: Option<PathBuf>,
    #[arg(long, default_value_t = 900)]
    idle_timeout: u64,
    #[arg(long, default_value_t = 8)]
    max_sessions: usize,
    #[arg(long, default_value_t = 100)]
    display_base: u32,
    #[arg(long, default_value_t = 30)]
    fps: u32,
    #[arg(long, default_value_t = 70)]
    jpeg_quality: u8,
    #[arg(long, default_value_t = 90)]
    refine_quality: u8,
    #[arg(long, default_value = "2560x1600")]
    max_size: String,
    #[arg(long, default_value = "1280x720")]
    initial_size: String,
    #[arg(long)]
    no_isolation: bool,
    #[arg(long, default_value_t = 2048)]
    memory_mb: u64,
    #[arg(long, default_value_t = 512)]
    pids_max: u64,
    #[arg(long, default_value_t = 200)]
    cpu_percent: u32,
    #[arg(long, default_value = "openbox --sm-disable")]
    wm: String,
    #[arg(long = "app")]
    apps: Vec<String>,
    #[arg(long)]
    trust_proxy: bool,
    #[arg(long, default_value_t = 12)]
    token_hours: u64,
    #[arg(long, default_value = "hybrid")]
    mode: String,
    #[arg(long, default_value_t = 6000)]
    video_kbps: u32,
    #[arg(long)]
    no_audio: bool,
    #[arg(long = "admin")]
    admins: Vec<String>,
    #[arg(long, default_value_t = 1024)]
    max_upload_mb: usize,
}

fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) = s.split_once('x').ok_or_else(|| format!("bad size {s}, expected WxH"))?;
    Ok((w.parse().map_err(|_| format!("bad width in {s}"))?, h.parse().map_err(|_| format!("bad height in {s}"))?))
}

fn split_cmd(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

fn read_password() -> std::io::Result<String> {
    if let Ok(p) = std::env::var("SKYLIGHT_PASSWORD") {
        return Ok(p);
    }
    eprint!("password: ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "skylight=info".into()))
        .init();
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::User { cmd: UserCmd::Add { name, users } } => {
            match read_password().and_then(|p| UserDb::new(users).set_password(&name, &p)) {
                Ok(()) => {
                    println!("account {name} saved");
                    0
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            }
        }
        Cmd::User { cmd: UserCmd::List { users } } => match UserDb::new(users).load() {
            Ok(m) => {
                let mut v: Vec<_> = m.keys().collect();
                v.sort();
                v.iter().for_each(|n| println!("{n}"));
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Cmd::Serve(a) => match serve(a) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
    };
    std::process::exit(code);
}

fn serve(a: ServeArgs) -> Result<(), Box<dyn std::error::Error>> {
    let (max_w, max_h) = parse_size(&a.max_size)?;
    let (init_w, init_h) = parse_size(&a.initial_size)?;
    let viewer = ViewerConfig {
        fps: a.fps.clamp(1, 60),
        jpeg_quality: a.jpeg_quality.clamp(10, 100),
        refine_quality: a.refine_quality.min(100),
        max_w,
        max_h,
        mode: skylight::viewer::Mode::parse(&a.mode).ok_or("--mode must be tiles, hybrid or video")?,
        video_bitrate: a.video_kbps.max(300) * 1000,
        ..Default::default()
    };
    let (init_w, init_h) = skylight::viewer::clamp_size(&viewer, init_w, init_h);
    let apps = if a.apps.is_empty() {
        DesktopConfig::default().apps
    } else {
        a.apps.iter().map(|s| split_cmd(s)).collect()
    };
    let dcfg = DesktopConfig {
        max_w,
        max_h,
        init_w,
        init_h,
        window_manager: split_cmd(&a.wm),
        apps,
        isolate: !a.no_isolation,
        home_root: a.state_dir.join("home"),
        memory_max: (a.memory_mb > 0).then_some(a.memory_mb << 20),
        pids_max: (a.pids_max > 0).then_some(a.pids_max),
        cpu_percent: (a.cpu_percent > 0).then_some(a.cpu_percent),
        audio: !a.no_audio,
        ..Default::default()
    };
    if dcfg.isolate && unsafe { libc::geteuid() } != 0 {
        tracing::warn!("not running as root: sessions will run as this user, without per-session accounts or cgroups");
    }
    std::fs::create_dir_all(&a.state_dir)?;
    let accounts = skylight::desktop::AccountResolver::from_config(&dcfg);
    let sessions = Arc::new(SessionManager::new(
        Arc::new(XvfbLauncher { cfg: dcfg }),
        Duration::from_secs(a.idle_timeout),
        a.max_sessions,
        a.display_base,
    ));
    let token_ttl = Duration::from_secs(a.token_hours * 3600);
    let state = Arc::new(AppState {
        users: UserDb::new(a.users.clone().unwrap_or_else(|| a.state_dir.join("users"))),
        tokens: TokenStore::new(token_ttl),
        limiter: RateLimiter::new(Duration::from_secs(300), 5),
        sessions: sessions.clone(),
        viewer,
        secure_cookie: a.tls != TlsMode::Off,
        trust_proxy: a.trust_proxy,
        token_ttl,
        accounts,
        admins: a.admins.iter().cloned().collect(),
        max_upload: a.max_upload_mb << 20,
    });

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    rt.block_on(async move {
        let st = state.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(10));
            loop {
                iv.tick().await;
                let s = st.sessions.clone();
                let _ = tokio::task::spawn_blocking(move || s.reap(Instant::now())).await;
                st.tokens.purge(Instant::now());
            }
        });
        let s = sessions.clone();
        tokio::spawn(async move {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            tracing::info!("shutting down, terminating sessions");
            let _ = tokio::task::spawn_blocking(move || s.terminate_all()).await;
            std::process::exit(0);
        });

        let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
        match a.tls {
            TlsMode::Off => {
                tracing::info!("listening on http://{} (plain HTTP; put a TLS proxy in front)", a.bind);
                let l = tokio::net::TcpListener::bind(a.bind).await?;
                axum::serve(l, app).await?;
            }
            mode => {
                #[allow(deprecated)]
                let _ = rustls::crypto::ring::default_provider().install_default();
                let (cert, key) = if mode == TlsMode::Files {
                    (a.cert.ok_or("--tls files needs --cert")?, a.key.ok_or("--tls files needs --key")?)
                } else {
                    ensure_self_signed(&a.state_dir)?
                };
                let cfg = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
                tracing::info!("listening on https://{}", a.bind);
                axum_server::bind_rustls(a.bind, cfg).serve(app).await?;
            }
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}
