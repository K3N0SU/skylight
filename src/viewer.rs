
use crate::adaptive::Adaptive;
use crate::audio::AudioStream;
use crate::keymap::browser_button_to_x;
use crate::protocol::{cursor_message, frame_message, ClientMsg, ServerMsg};
use crate::session::XTarget;
use crate::tiles::{self, EncoderSettings, Frame, Rect, TILE};
use crate::video::{video_message, VideoEncoder};
use crate::xconn::{XConn, XNotice};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::Sender;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Tiles,
    Hybrid,
    Video,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "tiles" => Some(Mode::Tiles),
            "hybrid" => Some(Mode::Hybrid),
            "video" | "h264" => Some(Mode::Video),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ViewerConfig {
    pub fps: u32,
    pub jpeg_quality: u8,
    pub refine_quality: u8,
    pub refine_after: Duration,
    pub max_inflight: u32,
    pub max_w: u32,
    pub max_h: u32,
    pub min_w: u32,
    pub min_h: u32,
    pub mode: Mode,
    pub video_bitrate: u32,
    pub audio_bitrate: i32,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        ViewerConfig {
            fps: 30,
            jpeg_quality: 70,
            refine_quality: 90,
            refine_after: Duration::from_millis(400),
            max_inflight: 2,
            max_w: 2560,
            max_h: 1600,
            min_w: 640,
            min_h: 400,
            mode: Mode::Hybrid,
            video_bitrate: 6_000_000,
            audio_bitrate: 96_000,
        }
    }
}

pub enum ToViewer {
    Client(ClientMsg),
    Shutdown,
}

pub enum FromViewer {
    Text(String),
    Binary(Vec<u8>),
}

pub fn clamp_size(cfg: &ViewerConfig, w: u32, h: u32) -> (u32, u32) {
    let w = w.clamp(cfg.min_w, cfg.max_w) & !7;
    let h = h.clamp(cfg.min_h, cfg.max_h) & !1;
    (w, h)
}

#[derive(Debug)]
pub struct MotionDetector {
    history: VecDeque<f32>,
    pub in_video: bool,
}

impl Default for MotionDetector {
    fn default() -> Self {
        MotionDetector { history: VecDeque::with_capacity(16), in_video: false }
    }
}

impl MotionDetector {
    pub const ENTER_FRACTION: f32 = 0.10;
    pub const ENTER_FRAMES: usize = 5;
    pub const LEAVE_FRACTION: f32 = 0.02;

    pub fn feed(&mut self, frac: f32) -> (bool, bool) {
        self.history.push_back(frac);
        while self.history.len() > 15 {
            self.history.pop_front();
        }
        let before = self.in_video;
        if !self.in_video {
            let big = self.history.iter().rev().take(10).filter(|f| **f > Self::ENTER_FRACTION).count();
            if big >= Self::ENTER_FRAMES {
                self.in_video = true;
            }
        } else if self.history.len() >= 15 && self.history.iter().all(|f| *f < Self::LEAVE_FRACTION) {
            self.in_video = false;
        }
        (self.in_video, before != self.in_video)
    }

    pub fn idle(&mut self) -> bool {
        self.history.clear();
        std::mem::replace(&mut self.in_video, false)
    }
}

struct LossyMap {
    width: u32,
    height: u32,
    lossy: Vec<bool>,
    any: bool,
}

impl LossyMap {
    fn new(w: u32, h: u32) -> Self {
        let n = tiles::grid(w, h).len();
        LossyMap { width: w, height: h, lossy: vec![false; n], any: false }
    }

    fn mark(&mut self, r: Rect, lossy: bool) {
        let mut y = r.y;
        while y < r.y + r.h {
            let mut x = r.x;
            while x < r.x + r.w {
                self.lossy[tiles::tile_index(self.width, x, y)] = lossy;
                x += TILE;
            }
            y += TILE;
        }
        if lossy {
            self.any = true;
        }
    }

    fn take(&mut self) -> Vec<Rect> {
        let g = tiles::grid(self.width, self.height);
        let out: Vec<Rect> = g.into_iter().zip(self.lossy.iter()).filter(|(_, l)| **l).map(|(r, _)| r).collect();
        self.lossy.iter_mut().for_each(|l| *l = false);
        self.any = false;
        out
    }
}

pub fn run(target: XTarget, user: String, cfg: ViewerConfig, rx: Receiver<ToViewer>, tx: Sender<FromViewer>) {
    let dpy = target.display;
    if let Err(e) = run_inner(target, user, cfg, rx, &tx) {
        tracing::warn!(dpy, "viewer ended: {e}");
        let _ = tx.blocking_send(FromViewer::Text(ServerMsg::Error { msg: e.to_string() }.json()));
    }
}

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn us_since(t: Instant) -> u32 {
    t.elapsed().as_micros().min(u32::MAX as u128) as u32
}

fn run_inner(target: XTarget, user: String, cfg: ViewerConfig, rx: Receiver<ToViewer>, tx: &Sender<FromViewer>) -> Res<()> {
    let mut x = XConn::open(&target)?;
    let (w, h) = x.screen_size()?;
    let send = |m: FromViewer| tx.blocking_send(m).map_err(|_| "client gone");
    send(FromViewer::Text(
        ServerMsg::Hello { user, display: target.display, w, h, max_w: cfg.max_w, max_h: cfg.max_h }.json(),
    ))?;
    if let Ok(XNotice::Cursor(xh, yh, cw, ch, rgba)) = x.current_cursor() {
        send(FromViewer::Binary(cursor_message(xh, yh, cw, ch, &tiles::encode_png_rgba(cw as u32, ch as u32, &rgba))))?;
    }

    let interval = Duration::from_micros(1_000_000 / cfg.fps.max(1) as u64);
    let mut mode = cfg.mode;
    let mut adaptive = Adaptive::new(cfg.jpeg_quality, cfg.video_bitrate, Instant::now());
    let mut motion = MotionDetector::default();
    let mut video: Option<VideoEncoder> = None;
    let mut need_key = true;
    let mut force_full = false;
    let mut audio: Option<AudioStream> = None;

    let mut prev = Frame::new(0, 0);
    let mut have_prev = false;
    let mut cur = Frame::new(0, 0);
    let mut lossy = LossyMap::new(0, 0);
    let mut dirty = true;
    let mut seq: u32 = 0;
    let mut acked: u32 = 0;
    let mut next_capture = Instant::now();
    let mut last_change = Instant::now();
    let mut last_stats = Instant::now();
    let mut frames_since_stats = 0u32;

    loop {
        let now = Instant::now();
        let wait = next_capture.saturating_duration_since(now).min(Duration::from_millis(4));
        let mut msgs = Vec::new();
        match rx.recv_timeout(wait) {
            Ok(m) => msgs.push(m),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        let mut input = false;
        for m in msgs {
            let ToViewer::Client(m) = m else {
                drop(audio);
                x.close();
                return Ok(());
            };
            match m {
                ClientMsg::Ack { seq: s } => {
                    if s.wrapping_sub(acked) <= seq.wrapping_sub(acked) {
                        acked = s;
                        adaptive.on_ack(s, Instant::now());
                    }
                }
                ClientMsg::Ping { id } => send(FromViewer::Text(ServerMsg::Pong { id }.json()))?,
                ClientMsg::Key { down, key, code, altgr } => {
                    x.key(down, &key, &code, altgr)?;
                    input = true;
                }
                ClientMsg::Move { x: px, y: py } => {
                    x.pointer_move(px, py)?;
                    input = true;
                }
                ClientMsg::Btn { b, down, x: px, y: py } => {
                    if let Some(b) = browser_button_to_x(b) {
                        x.button(b, down, px, py)?;
                        input = true;
                    }
                }
                ClientMsg::Wheel { dx, dy, x: px, y: py } => {
                    x.wheel(dx, dy, px, py)?;
                    input = true;
                }
                ClientMsg::Resize { w, h } => {
                    let (w, h) = clamp_size(&cfg, w, h);
                    if (w, h) != x.screen_size()? {
                        if let Err(e) = x.set_screen_size(w, h) {
                            tracing::warn!("resize to {w}x{h} failed: {e}");
                        }
                        dirty = true;
                    }
                }
                ClientMsg::Clip { text } => x.set_clipboard(&text)?,
                ClientMsg::Release => x.release_all()?,
                ClientMsg::Refresh => {
                    force_full = true;
                    need_key = true;
                    dirty = true;
                }
                ClientMsg::Keyframe => {
                    need_key = true;
                    dirty = true;
                }
                ClientMsg::Settings { mode: m, quality, audio: a } => {
                    if let Some(m) = m.as_deref().and_then(Mode::parse) {
                        if m != mode {
                            mode = m;
                            motion = MotionDetector::default();
                            force_full = true;
                            need_key = true;
                            dirty = true;
                        }
                    }
                    match quality {
                        Some(0) => adaptive.enabled = true,
                        Some(q) => {
                            adaptive.enabled = false;
                            adaptive.quality = q.clamp(10, 100);
                        }
                        None => {}
                    }
                    match a {
                        Some(true) if audio.is_none() => match AudioStream::start(&target, cfg.audio_bitrate, tx.clone()) {
                            Ok(s) => audio = Some(s),
                            Err(e) => send(FromViewer::Text(ServerMsg::Error { msg: format!("audio: {e}") }.json()))?,
                        },
                        Some(false) => audio = None,
                        _ => {}
                    }
                }
            }
        }
        if input {
            x.flush()?;
        }

        for n in x.poll()? {
            match n {
                XNotice::Damage => dirty = true,
                XNotice::Clipboard(text) => send(FromViewer::Text(ServerMsg::Clip { text }.json()))?,
                XNotice::Cursor(xh, yh, cw, ch, rgba) => {
                    let png = tiles::encode_png_rgba(cw as u32, ch as u32, &rgba);
                    send(FromViewer::Binary(cursor_message(xh, yh, cw, ch, &png)))?;
                }
            }
        }

        let now = Instant::now();
        if now < next_capture {
            continue;
        }
        next_capture += interval;
        if next_capture < now {
            next_capture = now + interval;
        }
        if now.duration_since(last_stats) >= Duration::from_secs(1) {
            let video_now = mode == Mode::Video || (mode == Mode::Hybrid && motion.in_video);
            send(FromViewer::Text(
                ServerMsg::Stats {
                    mode: if video_now { "video".into() } else { "tiles".into() },
                    quality: adaptive.quality,
                    adaptive: adaptive.enabled,
                    bitrate_kbps: adaptive.bitrate / 1000,
                    ack_ms: (adaptive.ack_ms * 10.0).round() / 10.0,
                    throughput_kbps: (adaptive.throughput_bps / 1000.0).round(),
                    frames: frames_since_stats,
                    audio: audio.is_some(),
                }
                .json(),
            ))?;
            last_stats = now;
            frames_since_stats = 0;
        }
        if adaptive.update(now) {
            tracing::debug!(q = adaptive.quality, br = adaptive.bitrate, ack = adaptive.ack_ms, "adaptive change");
        }

        if mode == Mode::Hybrid && motion.in_video && !dirty && now.duration_since(last_change) > Duration::from_millis(500) {
            motion.idle();
            force_full = true;
            dirty = true;
        }

        let inflight = seq.wrapping_sub(acked);
        let blocked = inflight >= cfg.max_inflight;
        if dirty || force_full {
            adaptive.on_attempt(blocked);
        }
        if blocked {
            continue;
        }

        if dirty || force_full {
            let t0 = Instant::now();
            x.reset_damage()?;
            dirty = false;
            x.capture(&mut cur)?;
            if cur.width != lossy.width || cur.height != lossy.height {
                lossy = LossyMap::new(cur.width, cur.height);
            }
            let base = if have_prev && !force_full { Some(&prev) } else { None };
            let changed = tiles::changed_tiles(base, &cur);
            let total = tiles::grid(cur.width, cur.height).len().max(1);
            let frac = if base.is_some() { changed.len() as f32 / total as f32 } else { 1.0 };

            let use_video = match mode {
                Mode::Tiles => false,
                Mode::Video => true,
                Mode::Hybrid => {
                    if force_full && !motion.in_video {
                        false
                    } else {
                        let (v, switched) = motion.feed(frac);
                        if switched {
                            if v {
                                need_key = true;
                                tracing::debug!("hybrid: switching to video");
                            } else {
                                force_full = true;
                                tracing::debug!("hybrid: switching to tiles");
                            }
                        }
                        v
                    }
                }
            };

            let mut out: Option<Vec<u8>> = None;
            if use_video {
                if force_full {
                    need_key = true;
                    force_full = false;
                }
                if !changed.is_empty() || need_key {
                    let rebuild = match &video {
                        Some(v) => {
                            v.width != cur.width
                                || v.height != cur.height
                                || (v.bitrate as f64 - adaptive.bitrate as f64).abs() > v.bitrate as f64 * 0.15
                        }
                        None => true,
                    };
                    if rebuild {
                        video = Some(VideoEncoder::new(cur.width, cur.height, adaptive.bitrate, cfg.fps)?);
                        need_key = true;
                    }
                    let (au, key) = video.as_mut().unwrap().encode(&cur, need_key)?;
                    if !au.is_empty() {
                        need_key = false;
                        seq = seq.wrapping_add(1);
                        out = Some(video_message(seq, cur.width, cur.height, us_since(t0), key, &au));
                    }
                }
            } else {
                let rects = if force_full { tiles::grid(cur.width, cur.height) } else { changed };
                force_full = false;
                let settings = EncoderSettings { jpeg_quality: adaptive.quality, ..Default::default() };
                let encoded = tiles::encode_rects(&cur, rects, &settings);
                if !encoded.is_empty() {
                    for t in &encoded {
                        lossy.mark(t.rect, t.lossy && cfg.refine_quality > 0);
                    }
                    seq = seq.wrapping_add(1);
                    out = Some(frame_message(seq, cur.width, cur.height, us_since(t0), &encoded));
                }
            }
            std::mem::swap(&mut prev, &mut cur);
            have_prev = true;
            if let Some(m) = out {
                adaptive.on_send(seq, m.len(), Instant::now());
                send(FromViewer::Binary(m))?;
                frames_since_stats += 1;
                last_change = now;
            }
        } else if lossy.any && have_prev && now.duration_since(last_change) >= cfg.refine_after && !motion.in_video && mode != Mode::Video {
            let t0 = Instant::now();
            let rects = lossy.take();
            let encoded = tiles::encode_refine(&prev, rects, cfg.refine_quality);
            seq = seq.wrapping_add(1);
            let m = frame_message(seq, prev.width, prev.height, us_since(t0), &encoded);
            adaptive.on_send(seq, m.len(), Instant::now());
            send(FromViewer::Binary(m))?;
            frames_since_stats += 1;
        }
    }
    drop(audio);
    x.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_clamping() {
        let c = ViewerConfig::default();
        assert_eq!(clamp_size(&c, 1283, 721), (1280, 720));
        assert_eq!(clamp_size(&c, 100, 100), (640, 400));
        assert_eq!(clamp_size(&c, 9999, 9999), (2560, 1600));
    }

    #[test]
    fn lossy_map_tracks_tiles() {
        let mut m = LossyMap::new(200, 100);
        m.mark(Rect::new(0, 0, 128, 64), true);
        m.mark(Rect::new(64, 0, 64, 64), false);
        assert!(m.any);
        assert_eq!(m.take(), vec![Rect::new(0, 0, 64, 64)]);
        assert!(!m.any);
        assert!(m.take().is_empty());
    }

    #[test]
    fn modes_parse() {
        assert_eq!(Mode::parse("hybrid"), Some(Mode::Hybrid));
        assert_eq!(Mode::parse("h264"), Some(Mode::Video));
        assert_eq!(Mode::parse("x"), None);
    }

    #[test]
    fn typing_never_triggers_video() {
        let mut m = MotionDetector::default();
        for _ in 0..100 {
            assert_eq!(m.feed(2.0 / 240.0), (false, false));
        }
    }

    #[test]
    fn sustained_motion_enters_and_stillness_leaves() {
        let mut m = MotionDetector::default();
        for i in 0..4 {
            assert_eq!(m.feed(0.5), (false, false), "frame {i}");
        }
        assert_eq!(m.feed(0.5), (true, true));
        for _ in 0..14 {
            assert!(m.feed(0.0).0);
        }
        assert_eq!(m.feed(0.0), (false, true));
    }

    #[test]
    fn a_single_big_change_does_not_enter_video() {
        let mut m = MotionDetector::default();
        m.feed(0.8);
        for _ in 0..20 {
            assert!(!m.feed(0.01).0);
        }
    }

    #[test]
    fn idle_resets() {
        let mut m = MotionDetector::default();
        for _ in 0..5 {
            m.feed(0.5);
        }
        assert!(m.idle());
        assert!(!m.in_video);
    }
}
