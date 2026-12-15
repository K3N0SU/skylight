
use crate::tiles::Frame;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode, UsageType};
use openh264::formats::YUVSlices;
use rayon::prelude::*;
use openh264::OpenH264API;

pub struct VideoEncoder {
    enc: Encoder,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub bitrate: u32,
    pub fps: u32,
}

impl VideoEncoder {
    pub fn new(width: u32, height: u32, bitrate: u32, fps: u32) -> Result<Self, String> {
        if width % 2 != 0 || height % 2 != 0 {
            return Err("H.264 needs even dimensions".into());
        }
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 10));
        let enc = Encoder::with_api_config(OpenH264API::from_source(), cfg).map_err(|e| e.to_string())?;
        let (w, h) = (width as usize, height as usize);
        Ok(VideoEncoder { enc, y: vec![0; w * h], u: vec![0; w * h / 4], v: vec![0; w * h / 4], width, height, bitrate, fps })
    }

    pub fn encode(&mut self, f: &Frame, force_key: bool) -> Result<(Vec<u8>, bool), String> {
        if f.width != self.width || f.height != self.height {
            return Err("frame size changed".into());
        }
        bgrx_to_i420(f, &mut self.y, &mut self.u, &mut self.v);
        let (w, h) = (f.width as usize, f.height as usize);
        let yuv = YUVSlices::new((&self.y, &self.u, &self.v), (w, h), (w, w / 2, w / 2));
        if force_key {
            self.enc.force_intra_frame();
        }
        let bs = self.enc.encode(&yuv).map_err(|e| e.to_string())?;
        let key = matches!(bs.frame_type(), FrameType::IDR | FrameType::I);
        Ok((bs.to_vec(), key))
    }
}


pub fn bgrx_to_i420(f: &Frame, y: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    let w = f.width as usize;
    let cw = w / 2;
    y.par_chunks_mut(2 * w)
        .zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw)))
        .enumerate()
        .for_each(|(cy, (yrows, (urow, vrow)))| {
            for r in 0..2 {
                let src = &f.data[(2 * cy + r) * w * 4..(2 * cy + r + 1) * w * 4];
                let dst = &mut yrows[r * w..(r + 1) * w];
                for (d, p) in dst.iter_mut().zip(src.chunks_exact(4)) {
                    let (b, g, rr) = (p[0] as i32, p[1] as i32, p[2] as i32);
                    *d = (((66 * rr + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                }
            }
            let r0 = &f.data[2 * cy * w * 4..];
            let r1 = &f.data[(2 * cy + 1) * w * 4..];
            for cx in 0..cw {
                let o = cx * 8;
                let mut s = [0i32; 3];
                for p in [&r0[o..o + 4], &r0[o + 4..o + 8], &r1[o..o + 4], &r1[o + 4..o + 8]] {
                    s[0] += p[0] as i32;
                    s[1] += p[1] as i32;
                    s[2] += p[2] as i32;
                }
                let (b, g, r) = (s[0] / 4, s[1] / 4, s[2] / 4);
                urow[cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                vrow[cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
            }
        });
}
pub fn video_message(seq: u32, w: u32, h: u32, encode_us: u32, key: bool, data: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(14 + data.len());
    b.push(crate::protocol::MSG_VIDEO);
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(&(w as u16).to_le_bytes());
    b.extend_from_slice(&(h as u16).to_le_bytes());
    b.extend_from_slice(&encode_us.to_le_bytes());
    b.push(key as u8);
    b.extend_from_slice(data);
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiles::Rect;

    fn nal_types(au: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        let mut i = 0;
        while i + 3 < au.len() {
            if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
                t.push(au[i + 3] & 0x1f);
                i += 3;
            }
            i += 1;
        }
        t
    }

    #[test]
    fn first_frame_is_idr_with_parameter_sets() {
        let mut f = Frame::new(320, 240);
        f.fill(Rect::new(10, 10, 100, 50), 0xff8800);
        let mut e = VideoEncoder::new(320, 240, 1_000_000, 30).unwrap();
        let (au, key) = e.encode(&f, false).unwrap();
        assert!(key);
        let t = nal_types(&au);
        assert!(t.contains(&7) && t.contains(&8) && t.contains(&5), "nal types {t:?}");
        f.fill(Rect::new(50, 50, 20, 20), 0x0000ff);
        let (au2, key2) = e.encode(&f, false).unwrap();
        assert!(!key2);
        assert!(au2.len() < au.len());
        let (_, key3) = e.encode(&f, true).unwrap();
        assert!(key3, "forced keyframe");
    }

    #[test]
    fn colour_conversion_matches_bt601() {
        let mut f = Frame::new(4, 2);
        f.fill(Rect::new(0, 0, 2, 2), 0xffffff);
        f.fill(Rect::new(2, 0, 2, 2), 0xff0000);
        let (mut y, mut u, mut v) = (vec![0; 8], vec![0; 2], vec![0; 2]);
        bgrx_to_i420(&f, &mut y, &mut u, &mut v);
        assert_eq!(y[0], 235);
        assert_eq!(y[2], 82);
        assert_eq!((u[0], v[0]), (128, 128));
        assert_eq!((u[1], v[1]), (90, 240));
    }

    #[test]
    fn odd_sizes_rejected() {
        assert!(VideoEncoder::new(321, 240, 1_000_000, 30).is_err());
    }

    #[test]
    fn message_layout() {
        let m = video_message(7, 1280, 720, 1500, true, &[0, 0, 0, 1, 0x67]);
        assert_eq!(m[0], 3);
        assert_eq!(u32::from_le_bytes(m[1..5].try_into().unwrap()), 7);
        assert_eq!(u16::from_le_bytes(m[5..7].try_into().unwrap()), 1280);
        assert_eq!(m[13], 1);
        assert_eq!(&m[14..], &[0, 0, 0, 1, 0x67]);
    }
}
