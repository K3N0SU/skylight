
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::env::args().nth(1).ok_or("usage: skylight-snap out.png")?;
    let (conn, screen) = skylight::xconn::connect_from_env().map_err(|e| e.to_string())?;
    let root = conn.setup().roots[screen].root;
    let g = conn.get_geometry(root)?.reply()?;
    let img = conn.get_image(ImageFormat::Z_PIXMAP, root, 0, 0, g.width, g.height, !0)?.reply()?;
    let mut rgb = Vec::with_capacity(g.width as usize * g.height as usize * 3);
    for px in img.data.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let f = std::fs::File::create(&out)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), g.width as u32, g.height as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.write_header()?.write_image_data(&rgb)?;
    println!("{}x{} -> {out}", g.width, g.height);
    Ok(())
}
