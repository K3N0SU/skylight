
use rayon::prelude::*;

pub const TILE: u32 = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Self {
        Frame { width, height, data: vec![0; (width * height * 4) as usize] }
    }

    #[inline]
    fn offset(&self, x: u32, y: u32) -> usize {
        ((y * self.width + x) * 4) as usize
    }

    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> u32 {
        let o = self.offset(x, y);
        u32::from_le_bytes([self.data[o], self.data[o + 1], self.data[o + 2], 0])
    }

    pub fn fill(&mut self, r: Rect, rgb: u32) {
        let b = [(rgb & 0xff) as u8, ((rgb >> 8) & 0xff) as u8, ((rgb >> 16) & 0xff) as u8, 0];
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let o = self.offset(x, y);
                self.data[o..o + 4].copy_from_slice(&b);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Rect { x, y, w, h }
    }
}

pub fn grid(width: u32, height: u32) -> Vec<Rect> {
    let mut v = Vec::with_capacity(((width + TILE - 1) / TILE * ((height + TILE - 1) / TILE)) as usize);
    let mut y = 0;
    while y < height {
        let h = TILE.min(height - y);
        let mut x = 0;
        while x < width {
            let w = TILE.min(width - x);
            v.push(Rect::new(x, y, w, h));
            x += TILE;
        }
        y += TILE;
    }
    v
}

pub fn tile_index(width: u32, x: u32, y: u32) -> usize {
    let cols = (width + TILE - 1) / TILE;
    ((y / TILE) * cols + x / TILE) as usize
}

pub fn tile_differs(prev: &Frame, cur: &Frame, r: Rect) -> bool {
    let len = (r.w * 4) as usize;
    for y in r.y..r.y + r.h {
        let o = cur.offset(r.x, y);
        if prev.data[o..o + len] != cur.data[o..o + len] {
            return true;
        }
    }
    false
}

pub fn changed_tiles(prev: Option<&Frame>, cur: &Frame) -> Vec<Rect> {
    let tiles = grid(cur.width, cur.height);
    match prev {
        Some(p) if p.width == cur.width && p.height == cur.height => {
            tiles.into_par_iter().filter(|r| tile_differs(p, cur, *r)).collect()
        }
        _ => tiles,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Class {
    Solid(u32),
    Palette(Vec<u32>),
    Photo,
}

pub fn classify(f: &Frame, r: Rect, palette_max: usize) -> Class {
    let mut colors: Vec<u32> = Vec::with_capacity(16);
    let mut last = u32::MAX;
    for y in r.y..r.y + r.h {
        let row = &f.data[f.offset(r.x, y)..f.offset(r.x, y) + (r.w * 4) as usize];
        for px in row.chunks_exact(4) {
            let c = u32::from_le_bytes([px[0], px[1], px[2], 0]);
            if c == last {
                continue;
            }
            last = c;
            if !colors.contains(&c) {
                if colors.len() == palette_max {
                    return Class::Photo;
                }
                colors.push(c);
            }
        }
    }
    if colors.len() == 1 {
        Class::Solid(bgrx_to_rgb(colors[0]))
    } else {
        Class::Palette(colors)
    }
}

#[inline]
fn bgrx_to_rgb(c: u32) -> u32 {
    c & 0x00ff_ffff
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Enc {
    Solid = 0,
    Png = 1,
    Jpeg = 2,
}

#[derive(Clone, Debug)]
pub struct EncodedTile {
    pub rect: Rect,
    pub enc: Enc,
    pub data: Vec<u8>,
    pub lossy: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct EncoderSettings {
    pub jpeg_quality: u8,
    pub palette_max: usize,
}

impl Default for EncoderSettings {
    fn default() -> Self {
        EncoderSettings { jpeg_quality: 70, palette_max: 48 }
    }
}

pub fn encode_png_palette(f: &Frame, r: Rect, palette: &[u32]) -> Vec<u8> {
    let depth = match palette.len() {
        0..=2 => png::BitDepth::One,
        3..=4 => png::BitDepth::Two,
        5..=16 => png::BitDepth::Four,
        _ => png::BitDepth::Eight,
    };
    let bits = depth as u32;
    let row_bytes = ((r.w * bits + 7) / 8) as usize;
    let mut idx = vec![0u8; row_bytes * r.h as usize];
    let mut last_c = u32::MAX;
    let mut last_i = 0u8;
    for yy in 0..r.h {
        let row = &mut idx[yy as usize * row_bytes..(yy as usize + 1) * row_bytes];
        for xx in 0..r.w {
            let c = f.pixel(r.x + xx, r.y + yy);
            if c != last_c {
                last_c = c;
                last_i = palette.iter().position(|p| *p == c).unwrap_or(0) as u8;
            }
            let bit = xx * bits;
            let byte = (bit / 8) as usize;
            let shift = 8 - bits - (bit % 8);
            row[byte] |= last_i << shift;
        }
    }
    let mut plte = Vec::with_capacity(palette.len() * 3);
    for c in palette {
        plte.extend_from_slice(&[(c >> 16) as u8, (c >> 8) as u8, *c as u8]);
    }
    let mut out = Vec::with_capacity(256);
    {
        let mut enc = png::Encoder::new(&mut out, r.w, r.h);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(depth);
        enc.set_palette(plte);
        enc.set_compression(png::Compression::Fast);
        enc.set_filter(png::FilterType::NoFilter);
        let mut w = enc.write_header().expect("png header");
        w.write_image_data(&idx).expect("png data");
    }
    out
}

pub fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().expect("png header");
        wr.write_image_data(rgba).expect("png data");
    }
    out
}

pub fn encode_jpeg(f: &Frame, r: Rect, quality: u8) -> Vec<u8> {
    let mut buf = Vec::with_capacity((r.w * r.h * 4) as usize);
    for y in r.y..r.y + r.h {
        let o = f.offset(r.x, y);
        buf.extend_from_slice(&f.data[o..o + (r.w * 4) as usize]);
    }
    let mut out = Vec::with_capacity((r.w * r.h / 4) as usize);
    let enc = jpeg_encoder::Encoder::new(&mut out, quality);
    enc.encode(&buf, r.w as u16, r.h as u16, jpeg_encoder::ColorType::Bgra)
        .expect("jpeg encode");
    out
}

#[derive(Debug)]
enum Job {
    Solid(Rect, u32),
    Png(Rect, Vec<u32>),
    Jpeg(Rect),
}

fn plan(classified: Vec<(Rect, Class)>) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::with_capacity(classified.len());
    for (r, c) in classified {
        match (jobs.last_mut(), c) {
            (Some(Job::Jpeg(p)), Class::Photo) if p.y == r.y && p.h == r.h && p.x + p.w == r.x => {
                p.w += r.w;
            }
            (Some(Job::Solid(p, pc)), Class::Solid(c)) if *pc == c && p.y == r.y && p.h == r.h && p.x + p.w == r.x => {
                p.w += r.w;
            }
            (_, Class::Photo) => jobs.push(Job::Jpeg(r)),
            (_, Class::Solid(c)) => jobs.push(Job::Solid(r, c)),
            (_, Class::Palette(p)) => jobs.push(Job::Png(r, p)),
        }
    }
    jobs
}

fn run_job(f: &Frame, job: Job, s: &EncoderSettings) -> EncodedTile {
    match job {
        Job::Solid(r, c) => EncodedTile {
            rect: r,
            enc: Enc::Solid,
            data: vec![(c >> 16) as u8, (c >> 8) as u8, c as u8, 255],
            lossy: false,
        },
        Job::Png(r, p) => EncodedTile { rect: r, enc: Enc::Png, data: encode_png_palette(f, r, &p), lossy: false },
        Job::Jpeg(r) => EncodedTile { rect: r, enc: Enc::Jpeg, data: encode_jpeg(f, r, s.jpeg_quality), lossy: true },
    }
}

pub fn encode_rects(cur: &Frame, rects: Vec<Rect>, s: &EncoderSettings) -> Vec<EncodedTile> {
    let classified: Vec<(Rect, Class)> =
        rects.into_par_iter().map(|r| (r, classify(cur, r, s.palette_max))).collect();
    let jobs = plan(classified);
    jobs.into_par_iter().map(|j| run_job(cur, j, s)).collect()
}

pub fn encode_frame(prev: Option<&Frame>, cur: &Frame, s: &EncoderSettings) -> Vec<EncodedTile> {
    encode_rects(cur, changed_tiles(prev, cur), s)
}

pub fn encode_refine(cur: &Frame, rects: Vec<Rect>, quality: u8) -> Vec<EncodedTile> {
    let jobs = plan(rects.into_iter().map(|r| (r, Class::Photo)).collect());
    jobs.into_par_iter()
        .map(|j| match j {
            Job::Jpeg(r) => EncodedTile { rect: r, enc: Enc::Jpeg, data: encode_jpeg(cur, r, quality), lossy: false },
            _ => unreachable!(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noisy(f: &mut Frame, r: Rect, seed: u32) {
        let mut s = seed.wrapping_mul(2654435761).max(1);
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                let o = f.offset(x, y);
                f.data[o] = s as u8;
                f.data[o + 1] = (s >> 8) as u8;
                f.data[o + 2] = (s >> 16) as u8;
            }
        }
    }

    #[test]
    fn grid_covers_screen_with_partial_edges() {
        let g = grid(130, 70);
        assert_eq!(g.len(), 3 * 2);
        assert_eq!(g[2], Rect::new(128, 0, 2, 64));
        assert_eq!(g[5], Rect::new(128, 64, 2, 6));
        let area: u32 = g.iter().map(|r| r.w * r.h).sum();
        assert_eq!(area, 130 * 70);
        assert_eq!(tile_index(130, 129, 65), 5);
    }

    #[test]
    fn no_previous_frame_sends_everything() {
        let f = Frame::new(200, 100);
        assert_eq!(changed_tiles(None, &f).len(), grid(200, 100).len());
    }

    #[test]
    fn identical_frames_send_nothing() {
        let mut a = Frame::new(256, 128);
        noisy(&mut a, Rect::new(0, 0, 256, 128), 7);
        let b = a.clone();
        assert!(changed_tiles(Some(&a), &b).is_empty());
        assert!(encode_frame(Some(&a), &b, &EncoderSettings::default()).is_empty());
    }

    #[test]
    fn single_pixel_change_marks_one_tile() {
        let a = Frame::new(256, 128);
        let mut b = a.clone();
        b.fill(Rect::new(130, 70, 1, 1), 0xff0000);
        assert_eq!(changed_tiles(Some(&a), &b), vec![Rect::new(128, 64, 64, 64)]);
    }

    #[test]
    fn change_spanning_tile_boundary_marks_both_tiles() {
        let a = Frame::new(256, 128);
        let mut b = a.clone();
        b.fill(Rect::new(60, 10, 10, 4), 0x00ff00);
        assert_eq!(changed_tiles(Some(&a), &b), vec![Rect::new(0, 0, 64, 64), Rect::new(64, 0, 64, 64)]);
    }

    #[test]
    fn size_change_resends_everything() {
        let a = Frame::new(128, 128);
        let b = Frame::new(192, 128);
        assert_eq!(changed_tiles(Some(&a), &b).len(), 3 * 2);
    }

    #[test]
    fn classify_solid_palette_photo() {
        let mut f = Frame::new(192, 64);
        f.fill(Rect::new(0, 0, 64, 64), 0x123456);
        f.fill(Rect::new(64, 0, 64, 64), 0xffffff);
        f.fill(Rect::new(70, 10, 20, 8), 0x000000);
        noisy(&mut f, Rect::new(128, 0, 64, 64), 3);
        assert_eq!(classify(&f, Rect::new(0, 0, 64, 64), 48), Class::Solid(0x123456));
        match classify(&f, Rect::new(64, 0, 64, 64), 48) {
            Class::Palette(p) => {
                assert_eq!(p.len(), 2);
                assert!(p.contains(&0xffffff) && p.contains(&0));
            }
            c => panic!("expected palette, got {c:?}"),
        }
        assert_eq!(classify(&f, Rect::new(128, 0, 64, 64), 48), Class::Photo);
    }

    #[test]
    fn solid_tile_encodes_rgba() {
        let mut f = Frame::new(64, 64);
        f.fill(Rect::new(0, 0, 64, 64), 0xabcdef);
        let t = encode_frame(None, &f, &EncoderSettings::default());
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].enc, Enc::Solid);
        assert_eq!(t[0].data, vec![0xab, 0xcd, 0xef, 255]);
    }

    #[test]
    fn adjacent_photo_tiles_merge_into_one_jpeg() {
        let mut f = Frame::new(256, 64);
        noisy(&mut f, Rect::new(0, 0, 256, 64), 11);
        let t = encode_frame(None, &f, &EncoderSettings::default());
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].enc, Enc::Jpeg);
        assert_eq!(t[0].rect, Rect::new(0, 0, 256, 64));
        assert!(t[0].lossy);
        assert_eq!(&t[0].data[0..2], &[0xff, 0xd8]);
    }

    #[test]
    fn adjacent_solid_tiles_of_same_colour_merge() {
        let mut f = Frame::new(256, 128);
        f.fill(Rect::new(0, 0, 256, 128), 0x202020);
        let t = encode_frame(None, &f, &EncoderSettings::default());
        assert_eq!(t.len(), 2, "one run per tile row");
        assert!(t.iter().all(|t| t.enc == Enc::Solid && t.rect.w == 256));
    }

    #[test]
    fn png_palette_roundtrips_pixels() {
        let mut f = Frame::new(64, 64);
        f.fill(Rect::new(0, 0, 64, 64), 0xffffff);
        f.fill(Rect::new(3, 5, 7, 2), 0x112233);
        f.fill(Rect::new(40, 40, 3, 3), 0xff0000);
        let t = encode_frame(None, &f, &EncoderSettings::default());
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].enc, Enc::Png);
        let dec = png::Decoder::new(std::io::Cursor::new(&t[0].data));
        let mut dec = dec;
        dec.set_transformations(png::Transformations::EXPAND);
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (64, 64));
        let px = |x: usize, y: usize| {
            let o = (y * 64 + x) * 3;
            (buf[o] as u32) << 16 | (buf[o + 1] as u32) << 8 | buf[o + 2] as u32
        };
        assert_eq!(px(0, 0), 0xffffff);
        assert_eq!(px(3, 5), 0x112233);
        assert_eq!(px(9, 6), 0x112233);
        assert_eq!(px(10, 6), 0xffffff);
        assert_eq!(px(41, 41), 0xff0000);
    }

    #[test]
    fn png_bit_depths() {
        for n in [2usize, 4, 16, 40] {
            let mut f = Frame::new(64, 8);
            for i in 0..n {
                f.fill(Rect::new(i as u32, 0, 1, 8), (i as u32 + 1) * 0x010203);
            }
            let rest = n as u32;
            f.fill(Rect::new(rest, 0, 64 - rest, 8), 0x010203);
            match classify(&f, Rect::new(0, 0, 64, 8), 48) {
                Class::Palette(p) => {
                    let data = encode_png_palette(&f, Rect::new(0, 0, 64, 8), &p);
                    let mut dec = png::Decoder::new(std::io::Cursor::new(&data));
                    dec.set_transformations(png::Transformations::EXPAND);
                    let mut reader = dec.read_info().unwrap();
                    let mut buf = vec![0; reader.output_buffer_size()];
                    reader.next_frame(&mut buf).unwrap();
                    for i in 0..n {
                        let c = (i as u32 + 1) * 0x010203;
                        let o = i * 3;
                        assert_eq!(
                            (buf[o] as u32) << 16 | (buf[o + 1] as u32) << 8 | buf[o + 2] as u32,
                            c,
                            "n={n} i={i}"
                        );
                    }
                }
                c => panic!("{n}: {c:?}"),
            }
        }
    }

    #[test]
    fn text_like_tile_is_smaller_as_png_than_jpeg() {
        let mut f = Frame::new(64, 64);
        f.fill(Rect::new(0, 0, 64, 64), 0xffffff);
        for i in 0..8 {
            f.fill(Rect::new(i * 8 + 1, 4, 1, 10), 0);
            f.fill(Rect::new(i * 8 + 1, 4, 5, 1), 0);
            f.fill(Rect::new(i * 8 + 3, 20, 1, 12), 0);
        }
        let r = Rect::new(0, 0, 64, 64);
        let p = match classify(&f, r, 48) {
            Class::Palette(p) => p,
            c => panic!("{c:?}"),
        };
        let png = encode_png_palette(&f, r, &p);
        let jpg = encode_jpeg(&f, r, 70);
        assert!(png.len() < jpg.len(), "png {} jpeg {}", png.len(), jpg.len());
    }

    #[test]
    fn refine_marks_not_lossy() {
        let mut f = Frame::new(128, 64);
        noisy(&mut f, Rect::new(0, 0, 128, 64), 5);
        let t = encode_refine(&f, vec![Rect::new(0, 0, 64, 64), Rect::new(64, 0, 64, 64)], 90);
        assert_eq!(t.len(), 1);
        assert!(!t[0].lossy);
    }
}
