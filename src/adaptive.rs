
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Adaptive {
    pub enabled: bool,
    pub quality: u8,
    pub min_q: u8,
    pub max_q: u8,
    pub bitrate: u32,
    pub min_br: u32,
    pub max_br: u32,
    sent: VecDeque<(u32, Instant, usize)>,
    pub ack_ms: f64,
    pub base_ms: f64,
    pub throughput_bps: f64,
    attempts: u32,
    blocked: u32,
    acked_bytes: usize,
    last_update: Instant,
}

impl Adaptive {
    pub fn new(quality: u8, bitrate: u32, now: Instant) -> Self {
        Adaptive {
            enabled: true,
            quality,
            min_q: 25,
            max_q: quality.max(25),
            bitrate,
            min_br: 300_000,
            max_br: bitrate.max(300_000),
            sent: VecDeque::new(),
            ack_ms: 0.0,
            base_ms: f64::MAX,
            throughput_bps: 0.0,
            attempts: 0,
            blocked: 0,
            acked_bytes: 0,
            last_update: now,
        }
    }

    pub fn on_send(&mut self, seq: u32, bytes: usize, now: Instant) {
        self.sent.push_back((seq, now, bytes));
        while self.sent.len() > 64 {
            self.sent.pop_front();
        }
    }

    pub fn on_ack(&mut self, seq: u32, now: Instant) {
        while let Some(&(s, t, b)) = self.sent.front() {
            if s.wrapping_sub(seq) as i32 > 0 {
                break;
            }
            self.sent.pop_front();
            self.acked_bytes += b;
            if s == seq {
                let ms = now.duration_since(t).as_secs_f64() * 1000.0;
                self.ack_ms = if self.ack_ms == 0.0 { ms } else { self.ack_ms * 0.8 + ms * 0.2 };
                self.base_ms = self.base_ms.min(ms);
            }
        }
    }

    pub fn on_attempt(&mut self, blocked: bool) {
        self.attempts += 1;
        if blocked {
            self.blocked += 1;
        }
    }

    pub fn update(&mut self, now: Instant) -> bool {
        let dt = now.duration_since(self.last_update);
        if dt < Duration::from_secs(1) {
            return false;
        }
        self.throughput_bps = self.acked_bytes as f64 * 8.0 / dt.as_secs_f64();
        let blocked_ratio = if self.attempts > 0 { self.blocked as f64 / self.attempts as f64 } else { 0.0 };
        let base = if self.base_ms == f64::MAX { self.ack_ms } else { self.base_ms };
        let (q0, b0) = (self.quality, self.bitrate);
        if self.enabled && self.attempts > 0 {
            let congested = blocked_ratio > 0.25 || (self.ack_ms > base * 2.0 + 40.0);
            let clear = blocked_ratio < 0.05 && self.ack_ms < base * 1.5 + 20.0;
            if congested {
                self.quality = self.quality.saturating_sub(10).max(self.min_q);
                self.bitrate = (self.bitrate / 4 * 3).max(self.min_br);
            } else if clear {
                self.quality = (self.quality + 5).min(self.max_q);
                self.bitrate = (self.bitrate / 10 * 11).min(self.max_br);
            }
        }
        if self.base_ms != f64::MAX {
            self.base_ms *= 1.02;
        }
        self.attempts = 0;
        self.blocked = 0;
        self.acked_bytes = 0;
        self.last_update = now;
        q0 != self.quality || b0 != self.bitrate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn second(a: &mut Adaptive, t: &mut Instant, seq: &mut u32, ack_ms: u64, blocked_every: u32) {
        for i in 0..30u32 {
            *seq += 1;
            a.on_send(*seq, 10_000, *t);
            a.on_attempt(blocked_every > 0 && i % blocked_every == 0);
            let ack_at = *t + Duration::from_millis(ack_ms);
            a.on_ack(*seq, ack_at);
            *t += Duration::from_millis(34);
        }
        a.update(*t);
    }

    #[test]
    fn congestion_lowers_quality_and_bitrate() {
        let mut t = Instant::now();
        let mut a = Adaptive::new(70, 4_000_000, t);
        let mut seq = 0;
        second(&mut a, &mut t, &mut seq, 10, 0);
        assert_eq!(a.quality, 70);
        second(&mut a, &mut t, &mut seq, 200, 2);
        assert_eq!(a.quality, 60);
        assert_eq!(a.bitrate, 3_000_000);
        for _ in 0..10 {
            second(&mut a, &mut t, &mut seq, 200, 2);
        }
        assert_eq!(a.quality, a.min_q);
        assert_eq!(a.bitrate, a.min_br);
    }

    #[test]
    fn recovers_when_link_is_clear() {
        let mut t = Instant::now();
        let mut a = Adaptive::new(70, 4_000_000, t);
        let mut seq = 0;
        second(&mut a, &mut t, &mut seq, 10, 0);
        for _ in 0..3 {
            second(&mut a, &mut t, &mut seq, 300, 1);
        }
        let low = a.quality;
        assert!(low < 70);
        for _ in 0..30 {
            second(&mut a, &mut t, &mut seq, 10, 0);
        }
        assert_eq!(a.quality, 70);
        assert_eq!(a.bitrate, 4_000_000);
    }

    #[test]
    fn disabled_keeps_settings() {
        let mut t = Instant::now();
        let mut a = Adaptive::new(70, 4_000_000, t);
        a.enabled = false;
        let mut seq = 0;
        for _ in 0..5 {
            second(&mut a, &mut t, &mut seq, 500, 1);
        }
        assert_eq!(a.quality, 70);
    }

    #[test]
    fn throughput_counts_acked_bytes() {
        let mut t = Instant::now();
        let mut a = Adaptive::new(70, 4_000_000, t);
        let mut seq = 0;
        second(&mut a, &mut t, &mut seq, 10, 0);
        assert!((a.throughput_bps - 2_352_941.0).abs() < 50_000.0, "{}", a.throughput_bps);
    }
}
