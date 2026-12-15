
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, CreateGCAux, CreateWindowAux, EventMask, ImageFormat, WindowClass};
use x11rb::wrapper::ConnectionExt as _;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<u32> = std::env::args().skip(1).filter_map(|s| s.parse().ok()).collect();
    let (w, h, fps) = (*a.first().unwrap_or(&640), *a.get(1).unwrap_or(&480), *a.get(2).unwrap_or(&30));
    let (conn, screen) = skylight::xconn::connect_from_env().map_err(|e| e.to_string())?;
    let s = &conn.setup().roots[screen];
    let win = conn.generate_id()?;
    conn.create_window(
        s.root_depth,
        win,
        s.root,
        0,
        0,
        w as u16,
        h as u16,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::EXPOSURE).background_pixel(0),
    )?;
    conn.change_property8(x11rb::protocol::xproto::PropMode::REPLACE, win, x11rb::protocol::xproto::AtomEnum::WM_NAME, x11rb::protocol::xproto::AtomEnum::STRING, b"skylight-pattern")?;
    let gc = conn.generate_id()?;
    conn.create_gc(gc, win, &CreateGCAux::new())?;
    conn.map_window(win)?;
    conn.flush()?;

    let sin: Vec<f32> = (0..1024).map(|i| (i as f32 / 1024.0 * std::f32::consts::TAU).sin()).collect();
    let s_at = |v: f32| sin[(v * 162.97) as i64 as usize & 1023];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let interval = Duration::from_micros(1_000_000 / fps.max(1) as u64);
    let start = Instant::now();
    let mut next = Instant::now();
    let strip = 32u32;
    loop {
        let t = start.elapsed().as_secs_f32();
        for y in 0..h {
            let fy = y as f32 / 40.0;
            for x in 0..w {
                let fx = x as f32 / 40.0;
                let v = s_at(fx + t * 1.7) + s_at(fy * 1.3 - t * 1.1) + s_at((fx + fy) * 0.7 + t * 0.9);
                let o = ((y * w + x) * 4) as usize;
                buf[o] = (128.0 + 127.0 * s_at(v * 2.0 + 4.0)) as u8;
                buf[o + 1] = (128.0 + 127.0 * s_at(v * 2.0 + 2.0)) as u8;
                buf[o + 2] = (128.0 + 127.0 * s_at(v * 2.0)) as u8;
            }
        }
        let mut y = 0;
        while y < h {
            let sh = strip.min(h - y);
            let o = (y * w * 4) as usize;
            conn.put_image(ImageFormat::Z_PIXMAP, win, gc, w as u16, sh as u16, 0, y as i16, 0, s.root_depth, &buf[o..o + (w * sh * 4) as usize])?;
            y += sh;
        }
        conn.flush()?;
        while conn.poll_for_event()?.is_some() {}
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}
