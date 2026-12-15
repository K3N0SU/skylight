
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use skylight::protocol::{parse_frame, ServerMsg};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug)]
enum Ev {
    Frame { at: Instant, bytes: usize, tiles: usize, encode_us: u32, encs: [usize; 3], w: u32, h: u32 },
    Video { at: Instant, bytes: usize, key: bool, encode_us: u32 },
    Audio { bytes: usize, packet: Vec<u8> },
    Other {
        #[allow(dead_code)]
        kind: u8,
        bytes: usize,
    },
    Text(ServerMsg),
}

struct Args {
    base: String,
    user: String,
    password: String,
    mode: String,
    text: String,
    seconds: f64,
    samples: usize,
    size: String,
    settings: Option<String>,
}

fn parse_args() -> Args {
    let mut a = Args {
        base: "127.0.0.1:8080".into(),
        user: String::new(),
        password: std::env::var("SKYLIGHT_PASSWORD").unwrap_or_default(),
        mode: "e2e".into(),
        text: String::new(),
        seconds: 10.0,
        samples: 30,
        size: "1280x720".into(),
        settings: None,
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < v.len() {
        let next = || v.get(i + 1).cloned().unwrap_or_default();
        match v[i].as_str() {
            "--base" => a.base = next(),
            "--user" => a.user = next(),
            "--password" => a.password = next(),
            "--text" => a.text = next(),
            "--seconds" => a.seconds = next().parse().unwrap_or(10.0),
            "--samples" => a.samples = next().parse().unwrap_or(30),
            "--size" => a.size = next(),
            "--settings" => a.settings = Some(next()),
            m => {
                a.mode = m.to_string();
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    a
}

async fn login(base: &str, user: &str, password: &str) -> Result<String, String> {
    let mut s = tokio::net::TcpStream::connect(base).await.map_err(|e| e.to_string())?;
    let body = json!({ "user": user, "password": password }).to_string();
    let req = format!(
        "POST /api/login HTTP/1.1\r\nHost: {base}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
    let mut resp = String::new();
    s.read_to_string(&mut resp).await.map_err(|e| e.to_string())?;
    let status = resp.lines().next().unwrap_or("").to_string();
    for line in resp.lines() {
        let l = line.to_ascii_lowercase();
        if l.starts_with("set-cookie:") {
            if let Some(i) = line.find("sky=") {
                let tok: String = line[i + 4..].chars().take_while(|c| *c != ';').collect();
                return Ok(tok);
            }
        }
    }
    Err(format!("login failed: {status}"))
}

fn key(down: bool, key: &str, code: &str) -> Message {
    Message::Text(json!({ "t": "key", "down": down, "key": key, "code": code }).to_string().into())
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return f64::NAN;
    }
    v[v.len() / 2]
}

fn pct(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let a = parse_args();
    match run(a).await {
        Ok(v) => {
            println!("{}", serde_json::to_string(&v).unwrap());
        }
        Err(e) => {
            println!("{}", json!({ "ok": false, "error": e }));
            std::process::exit(1);
        }
    }
}

type Sink = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Message,
>;

async fn type_text(tx: &mut Sink, text: &str) -> Result<(), String> {
    for (i, ch) in text.chars().enumerate() {
        let (k, code) = match ch {
            '\n' => ("Enter".to_string(), "Enter".to_string()),
            c => (c.to_string(), format!("Probe{i}")),
        };
        tx.send(key(true, &k, &code)).await.map_err(|e| e.to_string())?;
        tx.send(key(false, &k, &code)).await.map_err(|e| e.to_string())?;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    Ok(())
}

fn summarize(evs: &[Ev], secs: f64) -> Value {
    let mut frames = 0usize;
    let mut bytes = 0usize;
    let mut tiles = 0usize;
    let mut enc_us = Vec::new();
    let mut encs = [0usize; 3];
    let mut vframes = 0usize;
    let mut vbytes = 0usize;
    let mut keyframes = 0usize;
    let mut abytes = 0usize;
    let mut apackets = 0usize;
    let mut other = 0usize;
    for e in evs {
        match e {
            Ev::Frame { bytes: b, tiles: t, encode_us, encs: e, .. } => {
                frames += 1;
                bytes += b;
                tiles += t;
                enc_us.push(*encode_us as f64 / 1000.0);
                for i in 0..3 {
                    encs[i] += e[i];
                }
            }
            Ev::Video { bytes: b, key, encode_us, .. } => {
                vframes += 1;
                vbytes += b;
                enc_us.push(*encode_us as f64 / 1000.0);
                if *key {
                    keyframes += 1;
                }
            }
            Ev::Audio { bytes: b, .. } => {
                apackets += 1;
                abytes += b;
            }
            Ev::Other { bytes: b, .. } => other += b,
            Ev::Text(_) => {}
        }
    }
    let mut sorted = enc_us.clone();
    let med = median(&mut sorted);
    json!({
        "seconds": secs,
        "tile_frames": frames,
        "video_frames": vframes,
        "video_keyframes": keyframes,
        "fps": (frames + vframes) as f64 / secs,
        "mbit_per_s": ((bytes + vbytes) as f64 * 8.0 / secs / 1e6),
        "kbyte_per_frame": if frames + vframes > 0 { (bytes + vbytes) as f64 / (frames + vframes) as f64 / 1024.0 } else { 0.0 },
        "tiles_per_frame": if frames > 0 { tiles as f64 / frames as f64 } else { 0.0 },
        "tile_encodings": { "solid": encs[0], "png": encs[1], "jpeg": encs[2] },
        "server_encode_ms_median": med,
        "server_encode_ms_p90": pct(&sorted, 0.9),
        "audio_packets": apackets,
        "audio_kbit_per_s": abytes as f64 * 8.0 / secs / 1000.0,
        "other_bytes": other,
    })
}

async fn run(a: Args) -> Result<Value, String> {
    let token = login(&a.base, &a.user, &a.password).await?;
    let mut req = format!("ws://{}/ws", a.base).into_client_request().map_err(|e| e.to_string())?;
    req.headers_mut().insert("Cookie", format!("sky={token}").parse().unwrap());
    req.headers_mut().insert("Origin", format!("http://{}", a.base).parse().unwrap());
    let (ws, _) = tokio_tungstenite::connect_async(req).await.map_err(|e| e.to_string())?;
    let (mut tx, mut rx_ws) = ws.split();
    let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<String>();
    let (ev_tx, mut ev) = mpsc::unbounded_channel::<Ev>();

    tokio::spawn(async move {
        while let Some(Ok(m)) = rx_ws.next().await {
            let at = Instant::now();
            match m {
                Message::Binary(b) => match b.first() {
                    Some(1) => {
                        if let Some(f) = parse_frame(&b) {
                            let mut encs = [0usize; 3];
                            for t in &f.tiles {
                                if (t.enc as usize) < 3 {
                                    encs[t.enc as usize] += 1;
                                }
                            }
                            let _ = ack_tx.send(json!({ "t": "ack", "seq": f.seq }).to_string());
                            let _ = ev_tx.send(Ev::Frame {
                                at,
                                bytes: b.len(),
                                tiles: f.tiles.len(),
                                encode_us: f.encode_us,
                                encs,
                                w: f.width,
                                h: f.height,
                            });
                        }
                    }
                    Some(3) if b.len() >= 14 => {
                        let seq = u32::from_le_bytes(b[1..5].try_into().unwrap());
                        let encode_us = u32::from_le_bytes(b[9..13].try_into().unwrap());
                        let _ = ack_tx.send(json!({ "t": "ack", "seq": seq }).to_string());
                        let _ = ev_tx.send(Ev::Video { at, bytes: b.len(), key: b[13] == 1, encode_us });
                    }
                    Some(4) => {
                        let _ = ev_tx.send(Ev::Audio { bytes: b.len(), packet: b[9..].to_vec() });
                    }
                    Some(k) => {
                        let _ = ev_tx.send(Ev::Other { kind: *k, bytes: b.len() });
                    }
                    None => {}
                },
                Message::Text(t) => {
                    if let Ok(m) = serde_json::from_str::<ServerMsg>(t.as_str()) {
                        let _ = ev_tx.send(Ev::Text(m));
                    }
                }
                _ => {}
            }
        }
    });

    async fn wait_collect(
        tx: &mut Sink,
        ack_rx: &mut mpsc::UnboundedReceiver<String>,
        ev: &mut mpsc::UnboundedReceiver<Ev>,
        dur: Duration,
        stop_on_quiet: Option<Duration>,
    ) -> Vec<Ev> {
        let end = Instant::now() + dur;
        let mut out = Vec::new();
        let mut last = Instant::now();
        loop {
            while let Ok(a) = ack_rx.try_recv() {
                let _ = tx.send(Message::Text(a.into())).await;
            }
            let now = Instant::now();
            if now >= end {
                break;
            }
            if let Some(q) = stop_on_quiet {
                if now.duration_since(last) >= q {
                    break;
                }
            }
            match tokio::time::timeout(Duration::from_millis(2), ev.recv()).await {
                Ok(Some(e)) => {
                    if matches!(e, Ev::Frame { .. } | Ev::Video { .. }) {
                        last = Instant::now();
                    }
                    out.push(e);
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
        out
    }

    if let Some(s) = &a.settings {
        tx.send(Message::Text(s.clone().into())).await.map_err(|e| e.to_string())?;
    }
    let first = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_secs(15), Some(Duration::from_millis(1500))).await;
    let hello = first.iter().find_map(|e| match e {
        Ev::Text(ServerMsg::Hello { display, w, h, user, .. }) => Some(json!({ "display": display, "w": w, "h": h, "user": user })),
        _ => None,
    });
    let initial_frames = first.iter().filter(|e| matches!(e, Ev::Frame { .. } | Ev::Video { .. })).count();
    let initial_bytes: usize = first
        .iter()
        .map(|e| match e {
            Ev::Frame { bytes, .. } | Ev::Video { bytes, .. } => *bytes,
            _ => 0,
        })
        .sum();
    let first_size = first.iter().find_map(|e| match e {
        Ev::Frame { w, h, .. } => Some((*w, *h)),
        _ => None,
    });

    let result = match a.mode.as_str() {
        "e2e" | "type" => {
            type_text(&mut tx, &a.text).await?;
            let after = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_secs(5), Some(Duration::from_millis(1500))).await;
            let n = after.iter().filter(|e| matches!(e, Ev::Frame { .. } | Ev::Video { .. })).count();
            let tiles: usize = after.iter().map(|e| if let Ev::Frame { tiles, .. } = e { *tiles } else { 0 }).sum();
            json!({
                "ok": hello.is_some() && initial_frames > 0 && (a.mode == "type" || n > 0),
                "hello": hello,
                "first_frame_size": first_size,
                "initial_frames": initial_frames,
                "initial_bytes": initial_bytes,
                "frames_after_typing": n,
                "tiles_after_typing": tiles,
            })
        }
        "latency" => {
            let mut lat = Vec::new();
            for i in 0..a.samples {
                let (k, code) = if i % 2 == 0 { ("x", "KeyX") } else { ("Backspace", "Backspace") };
                let _ = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_millis(250), None).await;
                let t0 = Instant::now();
                tx.send(key(true, k, code)).await.map_err(|e| e.to_string())?;
                tx.send(key(false, k, code)).await.map_err(|e| e.to_string())?;
                let got = loop {
                    let evs = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_millis(5), None).await;
                    if let Some(at) = evs.iter().find_map(|e| match e {
                        Ev::Frame { at, .. } | Ev::Video { at, .. } => Some(*at),
                        _ => None,
                    }) {
                        break Some(at);
                    }
                    if t0.elapsed() > Duration::from_secs(2) {
                        break None;
                    }
                };
                if let Some(at) = got {
                    lat.push(at.duration_since(t0).as_secs_f64() * 1000.0);
                }
            }
            let mut s = lat.clone();
            let med = median(&mut s);
            json!({
                "ok": !lat.is_empty(),
                "samples": lat.len(),
                "keypress_to_frame_ms_median": med,
                "p90": pct(&s, 0.9),
                "min": s.first(),
                "max": s.last(),
            })
        }
        "stream" => {
            if !a.text.is_empty() {
                type_text(&mut tx, &a.text).await?;
            }
            let t0 = Instant::now();
            let evs = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_secs_f64(a.seconds), None).await;
            let mut s = summarize(&evs, t0.elapsed().as_secs_f64());
            s["ok"] = json!(hello.is_some());
            s["initial_frames"] = json!(initial_frames);
            s["initial_bytes"] = json!(initial_bytes);
            s
        }
        "clip" => {
            tx.send(Message::Text(json!({ "t": "clip", "text": a.text }).to_string().into())).await.map_err(|e| e.to_string())?;
            let evs = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_secs_f64(a.seconds), None).await;
            let clips: Vec<String> = first
                .iter()
                .chain(evs.iter())
                .filter_map(|e| match e {
                    Ev::Text(ServerMsg::Clip { text }) => Some(text.clone()),
                    _ => None,
                })
                .collect();
            json!({ "ok": true, "clipboard_from_session": clips })
        }
        "resize" => {
            let (w, h) = a.size.split_once('x').map(|(w, h)| (w.parse::<u32>().unwrap(), h.parse::<u32>().unwrap())).unwrap();
            tx.send(Message::Text(json!({ "t": "resize", "w": w, "h": h }).to_string().into())).await.map_err(|e| e.to_string())?;
            let evs = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_secs(3), Some(Duration::from_millis(1000))).await;
            let sizes: Vec<(u32, u32)> = evs.iter().filter_map(|e| if let Ev::Frame { w, h, .. } = e { Some((*w, *h)) } else { None }).collect();
            json!({ "ok": sizes.last() == Some(&(w, h)), "before": first_size, "frame_sizes": sizes })
        }
        "audio" => {
            tx.send(Message::Text(json!({ "t": "settings", "audio": true }).to_string().into())).await.map_err(|e| e.to_string())?;
            let t0 = Instant::now();
            let evs = wait_collect(&mut tx, &mut ack_rx, &mut ev, Duration::from_secs_f64(a.seconds), None).await;
            let secs = t0.elapsed().as_secs_f64();
            let mut dec = opus::Decoder::new(48000, opus::Channels::Stereo).map_err(|e| e.to_string())?;
            let mut pcm = vec![0i16; 5760 * 2];
            let mut left: Vec<f64> = Vec::new();
            let mut packets = 0usize;
            let mut bytes = 0usize;
            for e in &evs {
                if let Ev::Audio { packet, bytes: b } = e {
                    packets += 1;
                    bytes += b;
                    let n = dec.decode(packet, &mut pcm, false).map_err(|e| e.to_string())?;
                    left.extend(pcm[..n * 2].iter().step_by(2).map(|s| *s as f64 / 32768.0));
                }
            }
            let body = if left.len() > 4800 { &left[4800..] } else { &left[..] };
            let rms = (body.iter().map(|s| s * s).sum::<f64>() / body.len().max(1) as f64).sqrt();
            let crossings = body.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            let freq = crossings as f64 / (body.len().max(1) as f64 / 48000.0);
            json!({
                "ok": packets > 0,
                "packets": packets,
                "packets_per_s": packets as f64 / secs,
                "kbit_per_s": bytes as f64 * 8.0 / secs / 1000.0,
                "decoded_seconds": left.len() as f64 / 48000.0,
                "rms": rms,
                "estimated_hz": freq,
            })
        }
        m => return Err(format!("unknown mode {m}")),
    };
    let _ = tx.send(Message::Close(None)).await;
    Ok(result)
}
