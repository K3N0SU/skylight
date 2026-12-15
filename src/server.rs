
use crate::auth::{token_from_cookie, valid_username, RateLimiter, TokenStore, UserDb};
use crate::protocol::{ClientMsg, ServerMsg};
use crate::session::SessionManager;
use crate::viewer::{self, FromViewer, ToViewer, ViewerConfig};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct AppState {
    pub users: UserDb,
    pub tokens: TokenStore,
    pub limiter: RateLimiter,
    pub sessions: Arc<SessionManager>,
    pub viewer: ViewerConfig,
    pub secure_cookie: bool,
    pub trust_proxy: bool,
    pub token_ttl: Duration,
    pub accounts: crate::desktop::AccountResolver,
    pub admins: std::collections::HashSet<String>,
    pub max_upload: usize,
}

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const STYLE_CSS: &str = include_str!("../static/style.css");
const ADMIN_HTML: &str = include_str!("../static/admin.html");
const ADMIN_JS: &str = include_str!("../static/admin.js");

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], INDEX_HTML) }))
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], APP_JS) }))
        .route("/style.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLE_CSS) }))
        .route("/admin", get(|| async { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], ADMIN_HTML) }))
        .route("/admin.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], ADMIN_JS) }))
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/files", get(crate::files::list))
        .route("/api/files/download", get(crate::files::download))
        .route(
            "/api/files/upload",
            post(crate::files::upload).layer(axum::extract::DefaultBodyLimit::max(state.max_upload)),
        )
        .route("/api/admin/sessions", get(admin_sessions))
        .route("/api/admin/terminate", post(admin_terminate))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/ws", get(ws_handler))
        .layer(axum::middleware::map_response(security_headers))
        .with_state(state)
}

async fn security_headers(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' blob: data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn client_ip(st: &AppState, addr: SocketAddr, headers: &HeaderMap) -> String {
    if st.trust_proxy {
        if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first) = v.split(',').next() {
                return first.trim().to_string();
            }
        }
    }
    addr.ip().to_string()
}

pub fn session_user(st: &AppState, headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    st.tokens.check(token_from_cookie(cookie)?, Instant::now())
}

pub fn origin_ok(headers: &HeaderMap, trust_proxy: bool) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = if trust_proxy { headers.get("x-forwarded-host").or(headers.get(header::HOST)) } else { headers.get(header::HOST) };
    let Some(host) = host.and_then(|v| v.to_str().ok()) else { return false };
    match origin.split_once("://") {
        Some((_, rest)) => rest.trim_end_matches('/').eq_ignore_ascii_case(host),
        None => false,
    }
}

#[derive(Deserialize)]
struct LoginReq {
    user: String,
    password: String,
}

fn err(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

async fn login(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> Response {
    let now = Instant::now();
    let ip_key = format!("ip:{}", client_ip(&st, addr, &headers));
    let user_key = format!("user:{}", req.user);
    if !st.limiter.allowed(&ip_key, now) || !st.limiter.allowed(&user_key, now) {
        return err(StatusCode::TOO_MANY_REQUESTS, "too many failed attempts, try again later");
    }
    let ok = if valid_username(&req.user) && req.password.len() <= 1024 {
        let st2 = st.clone();
        let (u, p) = (req.user.clone(), req.password);
        tokio::task::spawn_blocking(move || st2.users.verify(&u, &p)).await.ok().and_then(|r| r.ok()).unwrap_or(false)
    } else {
        false
    };
    if !ok {
        st.limiter.fail(&ip_key, now);
        st.limiter.fail(&user_key, now);
        tracing::info!(user = %req.user, ip = %ip_key, "login failed");
        return err(StatusCode::UNAUTHORIZED, "wrong user name or password");
    }
    st.limiter.succeed(&ip_key);
    st.limiter.succeed(&user_key);
    let token = st.tokens.issue(&req.user, now);
    let cookie = format!(
        "sky={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        st.token_ttl.as_secs(),
        if st.secure_cookie { "; Secure" } else { "" }
    );
    tracing::info!(user = %req.user, "login");
    ([(header::SET_COOKIE, cookie)], Json(json!({ "user": req.user }))).into_response()
}

async fn logout(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(t) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()).and_then(token_from_cookie) {
        st.tokens.revoke(t);
    }
    ([(header::SET_COOKIE, "sky=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")], Json(json!({}))).into_response()
}

async fn me(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    match session_user(&st, &headers) {
        Some(u) => {
            let s = st.sessions.get(&u).map(|s| json!({ "display": s.display, "viewers": s.viewers() }));
            Json(json!({ "user": u, "session": s, "admin": st.admins.contains(&u) })).into_response()
        }
        None => err(StatusCode::UNAUTHORIZED, "not logged in"),
    }
}

async fn ws_handler(State(st): State<Arc<AppState>>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let Some(user) = session_user(&st, &headers) else {
        return err(StatusCode::UNAUTHORIZED, "not logged in");
    };
    if !origin_ok(&headers, st.trust_proxy) {
        return err(StatusCode::FORBIDDEN, "bad origin");
    }
    ws.max_message_size(1 << 20).on_upgrade(move |sock| client_session(st, user, sock))
}

async fn client_session(st: Arc<AppState>, user: String, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let sessions = st.sessions.clone();
    let u = user.clone();
    let sess = match tokio::task::spawn_blocking(move || sessions.get_or_create(&u)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            tracing::warn!(user, "session: {e}");
            let _ = sink.send(Message::Text(ServerMsg::Error { msg: e.to_string() }.json().into())).await;
            return;
        }
        Err(_) => return,
    };
    let guard = st.sessions.attach(&sess);
    let (in_tx, in_rx) = std::sync::mpsc::channel::<ToViewer>();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<FromViewer>(16);
    let (target, cfg, u) = (sess.desktop.target(), st.viewer.clone(), user.clone());
    let spawned = std::thread::Builder::new()
        .name(format!("viewer-{}", sess.display))
        .spawn(move || viewer::run(target, u, cfg, in_rx, out_tx));
    if spawned.is_err() {
        return;
    }
    tracing::info!(user, dpy = sess.display, "viewer connected");

    loop {
        tokio::select! {
            m = stream.next() => match m {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(cm) = serde_json::from_str::<ClientMsg>(t.as_str()) {
                        if in_tx.send(ToViewer::Client(cm)).is_err() {
                            break;
                        }
                    }
                    guard.session().touch(Instant::now());
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            o = out_rx.recv() => match o {
                Some(FromViewer::Text(s)) => {
                    if sink.send(Message::Text(s.into())).await.is_err() { break; }
                }
                Some(FromViewer::Binary(b)) => {
                    if sink.send(Message::Binary(b.into())).await.is_err() { break; }
                }
                None => break,
            },
        }
    }
    let _ = in_tx.send(ToViewer::Shutdown);
    drop(out_rx);
    drop(guard);
    tracing::info!(user, "viewer disconnected");
}


pub fn csrf_ok(headers: &HeaderMap) -> bool {
    headers.get("x-skylight").and_then(|v| v.to_str().ok()) == Some("1")
}

fn admin_user(st: &AppState, headers: &HeaderMap) -> Result<String, Response> {
    match session_user(st, headers) {
        Some(u) if st.admins.contains(&u) => Ok(u),
        Some(_) => Err(err(StatusCode::FORBIDDEN, "admin only")),
        None => Err(err(StatusCode::UNAUTHORIZED, "not logged in")),
    }
}

async fn admin_sessions(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = admin_user(&st, &headers) {
        return r;
    }
    let list = st.sessions.list(Instant::now());
    Json(json!({ "sessions": list, "max_sessions": st.sessions.max_sessions, "idle_timeout_s": st.sessions.idle_timeout.as_secs() }))
        .into_response()
}

#[derive(Deserialize)]
struct TerminateReq {
    user: String,
}

async fn admin_terminate(State(st): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<TerminateReq>) -> Response {
    let admin = match admin_user(&st, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if !csrf_ok(&headers) {
        return err(StatusCode::FORBIDDEN, "missing x-skylight header");
    }
    let s = st.sessions.clone();
    let u = req.user.clone();
    let ok = tokio::task::spawn_blocking(move || s.terminate(&u)).await.unwrap_or(false);
    tracing::info!(admin, user = %req.user, ok, "admin terminate");
    Json(json!({ "terminated": ok })).into_response()
}
pub fn ensure_self_signed(dir: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    if cert.exists() && key.exists() {
        return Ok((cert, key));
    }
    std::fs::create_dir_all(dir)?;
    let mut names = vec!["localhost".to_string(), "127.0.0.1".to_string(), "::1".to_string()];
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        let h = h.trim();
        if !h.is_empty() {
            names.push(h.to_string());
        }
    }
    let ck = rcgen::generate_simple_self_signed(names).map_err(std::io::Error::other)?;
    std::fs::write(&cert, ck.cert.pem())?;
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&key)?;
        f.write_all(ck.key_pair.serialize_pem().as_bytes())?;
    }
    tracing::info!(cert = %cert.display(), "generated self-signed certificate");
    Ok((cert, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, HeaderValue::from_static(v));
        }
        m
    }

    #[test]
    fn origin_checks() {
        assert!(origin_ok(&h(&[("host", "a.example:8443"), ("origin", "https://a.example:8443")]), false));
        assert!(!origin_ok(&h(&[("host", "a.example:8443"), ("origin", "https://evil.example")]), false));
        assert!(origin_ok(&h(&[("host", "a.example")]), false));
        assert!(!origin_ok(&h(&[("origin", "https://a.example")]), false));
        let p = h(&[("host", "127.0.0.1:8080"), ("x-forwarded-host", "desk.example"), ("origin", "https://desk.example")]);
        assert!(origin_ok(&p, true));
        assert!(!origin_ok(&p, false));
    }

    #[test]
    fn self_signed_cert_is_created_once() {
        let dir = std::env::temp_dir().join(format!("sky-tls-{}", crate::auth::hex(&crate::auth::random_bytes::<6>())));
        let (c, k) = ensure_self_signed(&dir).unwrap();
        let first = std::fs::read(&c).unwrap();
        assert!(String::from_utf8_lossy(&first).contains("BEGIN CERTIFICATE"));
        ensure_self_signed(&dir).unwrap();
        assert_eq!(std::fs::read(&c).unwrap(), first);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&k).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
