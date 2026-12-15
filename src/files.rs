
use crate::server::{csrf_ok, session_user, AppState};
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde_json::json;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

pub fn valid_rel_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 512
        && !p.starts_with('/')
        && !p.chars().any(|c| c.is_control() || c == '\\')
        && p.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && !c.starts_with('.'))
}

pub fn valid_file_name(n: &str) -> bool {
    valid_rel_path(n) && !n.contains('/') && n.len() <= 200
}

fn err(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

fn account(st: &AppState, headers: &HeaderMap) -> Result<crate::desktop::Account, Response> {
    let user = session_user(st, headers).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "not logged in"))?;
    st.accounts
        .resolve(&user)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no home directory yet; open the desktop once first"))
}

fn as_account(a: &crate::desktop::Account, program: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(program);
    c.env_clear()
        .env("HOME", &a.home)
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .current_dir(&a.home)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if unsafe { libc::geteuid() } == 0 {
        c.uid(a.uid).gid(a.gid);
    }
    c
}

pub async fn list(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let a = match account(&st, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let out = as_account(&a, "find")
        .args([".", "-maxdepth", "2", "-type", "f", "-not", "-path", "*/.*", "-printf", "%P\\t%s\\t%T@\\n"])
        .stdout(Stdio::piped())
        .output()
        .await;
    let out = match out {
        Ok(o) => o,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let mut files: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let name = it.next()?;
            let size: u64 = it.next()?.parse().ok()?;
            let mtime: f64 = it.next()?.parse().ok()?;
            Some(json!({ "name": name, "size": size, "mtime": mtime as u64 }))
        })
        .collect();
    files.sort_by(|x, y| y["mtime"].as_u64().cmp(&x["mtime"].as_u64()));
    files.truncate(500);
    Json(json!({ "home": a.home, "files": files })).into_response()
}

pub async fn download(State(st): State<Arc<AppState>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let a = match account(&st, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(name) = q.get("name").filter(|n| valid_rel_path(n)) else {
        return err(StatusCode::BAD_REQUEST, "bad file name");
    };
    let mut child = match as_account(&a, "cat").arg("--").arg(name).stdout(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let stdout = child.stdout.take().unwrap();
    let mut stream = tokio_util_reader(stdout);
    let first = stream.next().await;
    let status = match &first {
        Some(Ok(_)) => None,
        _ => Some(child.wait().await),
    };
    if let Some(Ok(st)) = &status {
        if !st.success() {
            return err(StatusCode::NOT_FOUND, "cannot read that file");
        }
    }
    let base = name.rsplit('/').next().unwrap_or("download").replace('"', "");
    let first_chunk = first.into_iter();
    let body = Body::from_stream(futures_util::stream::iter(first_chunk).chain(stream).chain(futures_util::stream::once(async move {
        let _ = child.wait().await;
        Ok(bytes_empty())
    })));
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{base}\"")),
        ],
        body,
    )
        .into_response()
}

fn bytes_empty() -> axum::body::Bytes {
    axum::body::Bytes::new()
}

fn tokio_util_reader(
    r: tokio::process::ChildStdout,
) -> futures_util::stream::BoxStream<'static, Result<axum::body::Bytes, std::io::Error>> {
    use tokio::io::AsyncReadExt;
    futures_util::stream::unfold(r, |mut r| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match r.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(axum::body::Bytes::from(buf)), r))
            }
            Err(e) => Some((Err(e), r)),
        }
    })
    .boxed()
}

pub async fn upload(State(st): State<Arc<AppState>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>, body: Body) -> Response {
    let a = match account(&st, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if !csrf_ok(&headers) {
        return err(StatusCode::FORBIDDEN, "missing x-skylight header");
    }
    let Some(name) = q.get("name").filter(|n| valid_file_name(n)) else {
        return err(StatusCode::BAD_REQUEST, "bad file name");
    };
    let mut child = match as_account(&a, "sh")
        .args(["-c", "mkdir -p \"$HOME/Uploads\" && cat > \"$HOME/Uploads/$1\"", "sh", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let mut stdin = child.stdin.take().unwrap();
    let mut stream = body.into_data_stream();
    let mut total: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => return err(StatusCode::BAD_REQUEST, &e.to_string()),
        };
        total += chunk.len() as u64;
        if stdin.write_all(&chunk).await.is_err() {
            break;
        }
    }
    drop(stdin);
    match child.wait_with_output().await {
        Ok(o) if o.status.success() => {
            tracing::info!(account = %a.name, file = %name, bytes = total, "upload");
            Json(json!({ "saved": format!("Uploads/{name}"), "bytes": total })).into_response()
        }
        Ok(o) => err(StatusCode::INTERNAL_SERVER_ERROR, String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_validation() {
        assert!(valid_rel_path("notes.txt"));
        assert!(valid_rel_path("Uploads/report final.pdf"));
        assert!(!valid_rel_path(""));
        assert!(!valid_rel_path("/etc/passwd"));
        assert!(!valid_rel_path("../x"));
        assert!(!valid_rel_path("a/../../x"));
        assert!(!valid_rel_path("a//b"));
        assert!(!valid_rel_path(".ssh/id_rsa"));
        assert!(!valid_rel_path("a/.hidden"));
        assert!(!valid_rel_path("a\nb"));
        assert!(!valid_rel_path("a\\b"));
        assert!(valid_file_name("photo.jpg"));
        assert!(!valid_file_name("dir/photo.jpg"));
    }
}
