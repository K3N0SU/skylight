
use crate::tiles::{EncodedTile, Rect};
#[cfg(test)]
use crate::tiles::Enc;
use serde::{Deserialize, Serialize};

pub const MSG_FRAME: u8 = 1;
pub const MSG_CURSOR: u8 = 2;
pub const MSG_VIDEO: u8 = 3;
pub const MSG_AUDIO: u8 = 4;
pub const FRAME_HEADER: usize = 1 + 4 + 2 + 2 + 4 + 2;
pub const TILE_HEADER: usize = 2 * 4 + 1 + 4;

pub fn frame_message(seq: u32, width: u32, height: u32, encode_us: u32, tiles: &[EncodedTile]) -> Vec<u8> {
    let size = FRAME_HEADER + tiles.iter().map(|t| TILE_HEADER + t.data.len()).sum::<usize>();
    let mut b = Vec::with_capacity(size);
    b.push(MSG_FRAME);
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(&(width as u16).to_le_bytes());
    b.extend_from_slice(&(height as u16).to_le_bytes());
    b.extend_from_slice(&encode_us.to_le_bytes());
    b.extend_from_slice(&(tiles.len() as u16).to_le_bytes());
    for t in tiles {
        for v in [t.rect.x, t.rect.y, t.rect.w, t.rect.h] {
            b.extend_from_slice(&(v as u16).to_le_bytes());
        }
        b.push(t.enc as u8);
        b.extend_from_slice(&(t.data.len() as u32).to_le_bytes());
        b.extend_from_slice(&t.data);
    }
    b
}

pub fn cursor_message(xhot: u16, yhot: u16, w: u16, h: u16, png: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(9 + png.len());
    b.push(MSG_CURSOR);
    for v in [xhot, yhot, w, h] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(png);
    b
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTile {
    pub rect: Rect,
    pub enc: u8,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedFrame {
    pub seq: u32,
    pub width: u32,
    pub height: u32,
    pub encode_us: u32,
    pub tiles: Vec<ParsedTile>,
}

fn rd16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn rd32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

pub fn parse_frame(b: &[u8]) -> Option<ParsedFrame> {
    if *b.first()? != MSG_FRAME {
        return None;
    }
    let seq = rd32(b, 1)?;
    let width = rd16(b, 5)? as u32;
    let height = rd16(b, 7)? as u32;
    let encode_us = rd32(b, 9)?;
    let count = rd16(b, 13)? as usize;
    let mut o = FRAME_HEADER;
    let mut tiles = Vec::with_capacity(count);
    for _ in 0..count {
        let rect = Rect::new(rd16(b, o)? as u32, rd16(b, o + 2)? as u32, rd16(b, o + 4)? as u32, rd16(b, o + 6)? as u32);
        let enc = *b.get(o + 8)?;
        let len = rd32(b, o + 9)? as usize;
        o += TILE_HEADER;
        let data = b.get(o..o + len)?.to_vec();
        o += len;
        tiles.push(ParsedTile { rect, enc, data });
    }
    if o != b.len() {
        return None;
    }
    Some(ParsedFrame { seq, width, height, encode_us, tiles })
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ClientMsg {
    Ack { seq: u32 },
    Ping { id: u64 },
    Key {
        down: bool,
        key: String,
        code: String,
        #[serde(default)]
        altgr: bool,
    },
    Move { x: i32, y: i32 },
    Btn { b: u8, down: bool, x: i32, y: i32 },
    Wheel { dx: i32, dy: i32, x: i32, y: i32 },
    Resize { w: u32, h: u32 },
    Clip { text: String },
    Settings {
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        quality: Option<u8>,
        #[serde(default)]
        audio: Option<bool>,
    },
    Keyframe,
    Release,
    Refresh,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ServerMsg {
    Hello { user: String, display: u32, w: u32, h: u32, max_w: u32, max_h: u32 },
    Pong { id: u64 },
    Clip { text: String },
    Error { msg: String },
    Stats {
        mode: String,
        quality: u8,
        adaptive: bool,
        bitrate_kbps: u32,
        ack_ms: f64,
        throughput_kbps: f64,
        frames: u32,
        audio: bool,
    },
}

impl ServerMsg {
    pub fn json(&self) -> String {
        serde_json::to_string(self).expect("serialize")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let tiles = vec![
            EncodedTile { rect: Rect::new(0, 0, 64, 64), enc: Enc::Solid, data: vec![1, 2, 3, 255], lossy: false },
            EncodedTile { rect: Rect::new(64, 128, 128, 32), enc: Enc::Jpeg, data: vec![0xff, 0xd8, 9, 9, 9], lossy: true },
        ];
        let m = frame_message(42, 1280, 720, 1234, &tiles);
        let p = parse_frame(&m).unwrap();
        assert_eq!(p.seq, 42);
        assert_eq!((p.width, p.height, p.encode_us), (1280, 720, 1234));
        assert_eq!(p.tiles.len(), 2);
        assert_eq!(p.tiles[1].rect, Rect::new(64, 128, 128, 32));
        assert_eq!(p.tiles[1].enc, 2);
        assert_eq!(p.tiles[1].data, vec![0xff, 0xd8, 9, 9, 9]);
    }

    #[test]
    fn truncated_frame_is_rejected() {
        let tiles = vec![EncodedTile { rect: Rect::new(0, 0, 8, 8), enc: Enc::Png, data: vec![7; 20], lossy: false }];
        let m = frame_message(1, 8, 8, 0, &tiles);
        assert!(parse_frame(&m[..m.len() - 1]).is_none());
        let mut extra = m.clone();
        extra.push(0);
        assert!(parse_frame(&extra).is_none());
    }

    #[test]
    fn client_messages_parse() {
        let m: ClientMsg = serde_json::from_str(r#"{"t":"key","down":true,"key":"a","code":"KeyA"}"#).unwrap();
        assert_eq!(m, ClientMsg::Key { down: true, key: "a".into(), code: "KeyA".into(), altgr: false });
        let m: ClientMsg = serde_json::from_str(r#"{"t":"btn","b":2,"down":false,"x":5,"y":6}"#).unwrap();
        assert_eq!(m, ClientMsg::Btn { b: 2, down: false, x: 5, y: 6 });
        assert!(serde_json::from_str::<ClientMsg>(r#"{"t":"nope"}"#).is_err());
    }

    #[test]
    fn server_messages_serialize() {
        assert_eq!(ServerMsg::Pong { id: 3 }.json(), r#"{"t":"pong","id":3}"#);
    }
}
