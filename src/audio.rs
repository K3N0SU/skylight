
use crate::session::XTarget;
use crate::viewer::FromViewer;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc::Sender;

pub const RATE: u32 = 48_000;
pub const FRAME_SAMPLES: usize = 960;
pub const CHANNELS: usize = 2;

pub fn audio_message(ts_us: u64, packet: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(9 + packet.len());
    b.push(crate::protocol::MSG_AUDIO);
    b.extend_from_slice(&ts_us.to_le_bytes());
    b.extend_from_slice(packet);
    b
}

pub struct AudioStream {
    stop: Arc<AtomicBool>,
    child: Child,
}

impl AudioStream {
    pub fn start(t: &XTarget, bitrate: i32, tx: Sender<FromViewer>) -> Result<Self, String> {
        let server = t.pulse_server.clone().ok_or("this session has no audio server")?;
        let mut cmd = Command::new("parec");
        cmd.args(["--server", &server, "-d", "skylight.monitor", "--format=s16le", "--rate=48000", "--channels=2", "--latency-msec=20", "--raw"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if unsafe { libc::geteuid() } == 0 {
            cmd.uid(t.uid).gid(t.gid);
        }
        let mut child = cmd.spawn().map_err(|e| format!("parec: {e}"))?;
        let mut out = child.stdout.take().ok_or("no stdout")?;
        let mut enc = opus::Encoder::new(RATE, opus::Channels::Stereo, opus::Application::LowDelay).map_err(|e| e.to_string())?;
        enc.set_bitrate(opus::Bitrate::Bits(bitrate)).map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let mut raw = vec![0u8; FRAME_SAMPLES * CHANNELS * 2];
                let mut pcm = vec![0i16; FRAME_SAMPLES * CHANNELS];
                let mut pkt = vec![0u8; 4000];
                let mut ts: u64 = 0;
                while !stop2.load(Ordering::Relaxed) {
                    if out.read_exact(&mut raw).is_err() {
                        break;
                    }
                    for (i, s) in raw.chunks_exact(2).enumerate() {
                        pcm[i] = i16::from_le_bytes([s[0], s[1]]);
                    }
                    let n = match enc.encode(&pcm, &mut pkt) {
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if tx.blocking_send(FromViewer::Binary(audio_message(ts, &pkt[..n]))).is_err() {
                        break;
                    }
                    ts += 20_000;
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(AudioStream { stop, child })
    }
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
