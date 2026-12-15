
use crate::keymap::{Fake, KeyState, KeyTable};
use crate::session::XTarget;
use crate::tiles::Frame;
use std::os::fd::AsRawFd;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, EventMask, PropMode, Window};
use x11rb::protocol::{damage, randr, shm, xfixes, xtest, Event};
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::wrapper::ConnectionExt as _;

pub type XResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const CLIP_MAX: usize = 256 * 1024;

pub fn connect(t: &XTarget) -> XResult<RustConnection> {
    let addr = x11rb_protocol::parse_display::ConnectAddress::Socket(format!("/tmp/.X11-unix/X{}", t.display).into());
    let (stream, _) = DefaultStream::connect(&addr)?;
    let conn = RustConnection::connect_to_stream_with_auth_info(stream, 0, b"MIT-MAGIC-COOKIE-1".to_vec(), t.cookie.to_vec())?;
    Ok(conn)
}

pub fn connect_from_env() -> XResult<(RustConnection, usize)> {
    let bad = |m: &str| -> Box<dyn std::error::Error + Send + Sync> { m.to_string().into() };
    let d = std::env::var("DISPLAY").map_err(|_| bad("DISPLAY not set"))?;
    let num: u32 = d.trim_start_matches(':').split('.').next().unwrap_or("").parse().map_err(|_| bad("DISPLAY must look like :N"))?;
    let path = std::env::var("XAUTHORITY").unwrap_or_else(|_| format!("{}/.Xauthority", std::env::var("HOME").unwrap_or_default()));
    let data = std::fs::read(&path)?;
    let mut cookie = None;
    let mut i = 0;
    let read_field = |i: &mut usize| -> Option<Vec<u8>> {
        let n = u16::from_be_bytes([*data.get(*i)?, *data.get(*i + 1)?]) as usize;
        let v = data.get(*i + 2..*i + 2 + n)?.to_vec();
        *i += 2 + n;
        Some(v)
    };
    while i + 2 <= data.len() {
        i += 2;
        let (Some(_addr), Some(number), Some(name), Some(value)) = (read_field(&mut i), read_field(&mut i), read_field(&mut i), read_field(&mut i)) else {
            break;
        };
        if name == b"MIT-MAGIC-COOKIE-1" && (number.is_empty() || number == num.to_string().as_bytes()) && value.len() == 16 {
            let mut c = [0u8; 16];
            c.copy_from_slice(&value);
            cookie = Some(c);
            break;
        }
    }
    let cookie = cookie.ok_or_else(|| bad("no cookie for this display in the Xauthority file"))?;
    let t = XTarget { display: num, cookie, pulse_server: None, uid: 0, gid: 0 };
    Ok((connect(&t)?, 0))
}

struct ShmImage {
    seg: shm::Seg,
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for ShmImage {}

impl ShmImage {
    fn new(conn: &RustConnection, len: usize) -> XResult<Self> {
        let seg = conn.generate_id()?;
        let reply = shm::create_segment(conn, seg, len as u32, false)?.reply()?;
        let fd = reply.shm_fd;
        let ptr = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0)
        };
        if ptr == libc::MAP_FAILED {
            let _ = shm::detach(conn, seg);
            return Err("mmap of shm segment failed".into());
        }
        Ok(ShmImage { seg, ptr: ptr as *mut u8, len })
    }

    fn release(&mut self, conn: &RustConnection) {
        let _ = shm::detach(conn, self.seg);
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
        self.len = 0;
    }
}

pub struct Atoms {
    clipboard: u32,
    utf8: u32,
    targets: u32,
    text: u32,
    prop: u32,
    incr: u32,
}

pub enum XNotice {
    Damage,
    Clipboard(String),
    Cursor(u16, u16, u16, u16, Vec<u8>),
}

pub struct XConn {
    pub conn: RustConnection,
    pub root: Window,
    win: Window,
    atoms: Atoms,
    shm: Option<ShmImage>,
    shm_ok: bool,
    damage: damage::Damage,
    keys: KeyTable,
    keystate: KeyState,
    buttons: Vec<u8>,
    clip_out: Option<Vec<u8>>,
    last_clip_in: Option<String>,
}

fn atom(conn: &RustConnection, name: &[u8]) -> XResult<u32> {
    Ok(conn.intern_atom(false, name)?.reply()?.atom)
}

impl XConn {
    pub fn open(t: &XTarget) -> XResult<Self> {
        let conn = connect(t)?;
        let root = conn.setup().roots[0].root;
        let shm_ok = conn.extension_information(shm::X11_EXTENSION_NAME)?.is_some()
            && shm::query_version(&conn)?.reply().map(|v| v.major_version > 1 || v.minor_version >= 2).unwrap_or(false);
        damage::query_version(&conn, 1, 1)?.reply()?;
        xfixes::query_version(&conn, 5, 0)?.reply()?;
        randr::query_version(&conn, 1, 5)?.reply()?;
        xtest::get_version(&conn, 2, 2)?.reply()?;

        let atoms = Atoms {
            clipboard: atom(&conn, b"CLIPBOARD")?,
            utf8: atom(&conn, b"UTF8_STRING")?,
            targets: atom(&conn, b"TARGETS")?,
            text: atom(&conn, b"TEXT")?,
            prop: atom(&conn, b"SKYLIGHT_SELECTION")?,
            incr: atom(&conn, b"INCR")?,
        };

        let win = conn.generate_id()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            root,
            -10,
            -10,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &xproto::CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;

        let dmg = conn.generate_id()?;
        damage::create(&conn, dmg, root, damage::ReportLevel::NON_EMPTY)?;
        xfixes::select_selection_input(&conn, win, atoms.clipboard, xfixes::SelectionEventMask::SET_SELECTION_OWNER)?;
        xfixes::select_cursor_input(&conn, root, xfixes::CursorNotifyMask::DISPLAY_CURSOR)?;

        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let km = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let keys = KeyTable::from_mapping(min, km.keysyms_per_keycode, &km.keysyms);
        conn.flush()?;

        Ok(XConn {
            conn,
            root,
            win,
            atoms,
            shm: None,
            shm_ok,
            damage: dmg,
            keys,
            keystate: KeyState::default(),
            buttons: Vec::new(),
            clip_out: None,
            last_clip_in: None,
        })
    }

    pub fn screen_size(&self) -> XResult<(u32, u32)> {
        let g = self.conn.get_geometry(self.root)?.reply()?;
        Ok((g.width as u32, g.height as u32))
    }

    pub fn reset_damage(&self) -> XResult<()> {
        damage::subtract(&self.conn, self.damage, x11rb::NONE, x11rb::NONE)?;
        Ok(())
    }

    pub fn capture(&mut self, frame: &mut Frame) -> XResult<()> {
        let (w, h) = self.screen_size()?;
        let len = (w * h * 4) as usize;
        if frame.width != w || frame.height != h {
            *frame = Frame::new(w, h);
        }
        if self.shm_ok {
            if self.shm.as_ref().map(|s| s.len < len).unwrap_or(true) {
                if let Some(mut s) = self.shm.take() {
                    s.release(&self.conn);
                }
                match ShmImage::new(&self.conn, len) {
                    Ok(s) => self.shm = Some(s),
                    Err(e) => {
                        tracing::warn!("MIT-SHM unavailable ({e}), falling back to GetImage");
                        self.shm_ok = false;
                    }
                }
            }
        }
        if let Some(s) = &self.shm {
            let r = shm::get_image(
                &self.conn,
                self.root,
                0,
                0,
                w as u16,
                h as u16,
                !0,
                xproto::ImageFormat::Z_PIXMAP.into(),
                s.seg,
                0,
            )?
            .reply()?;
            if r.depth != 24 && r.depth != 32 {
                return Err(format!("unsupported depth {}", r.depth).into());
            }
            let src = unsafe { std::slice::from_raw_parts(s.ptr, len) };
            frame.data.copy_from_slice(src);
        } else {
            let r = self.conn.get_image(xproto::ImageFormat::Z_PIXMAP, self.root, 0, 0, w as u16, h as u16, !0)?.reply()?;
            if r.data.len() != len {
                return Err("unexpected image size (only 24/32-bit TrueColor is supported)".into());
            }
            frame.data.copy_from_slice(&r.data);
        }
        Ok(())
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> XResult<()> {
        xtest::fake_input(&self.conn, kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0)?;
        Ok(())
    }

    fn send_keys(&self, ev: &[Fake]) -> XResult<()> {
        for e in ev {
            match *e {
                Fake::Press(k) => self.fake(xproto::KEY_PRESS_EVENT, k, 0, 0)?,
                Fake::Release(k) => self.fake(xproto::KEY_RELEASE_EVENT, k, 0, 0)?,
            }
        }
        Ok(())
    }

    pub fn key(&mut self, down: bool, key: &str, code: &str, altgr: bool) -> XResult<()> {
        if !down {
            let ev = self.keystate.key_up(code);
            return self.send_keys(&ev);
        }
        let plan = self.keystate.key_down(&mut self.keys, key, code, altgr);
        if let Some((kc, ks)) = plan.remap {
            let per = self.keys.keysyms_per_keycode as usize;
            self.conn.change_keyboard_mapping(1, kc, per as u8, &vec![ks; per])?;
            self.conn.get_input_focus()?.reply()?;
        }
        self.send_keys(&plan.events)
    }

    pub fn pointer_move(&self, x: i32, y: i32) -> XResult<()> {
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, clamp16(x), clamp16(y))
    }

    pub fn button(&mut self, button: u8, down: bool, x: i32, y: i32) -> XResult<()> {
        self.pointer_move(x, y)?;
        if down {
            if !self.buttons.contains(&button) {
                self.buttons.push(button);
            }
            self.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0)
        } else {
            self.buttons.retain(|b| *b != button);
            self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0)
        }
    }

    pub fn wheel(&self, dx: i32, dy: i32, x: i32, y: i32) -> XResult<()> {
        self.pointer_move(x, y)?;
        let click = |b: u8, n: i32| -> XResult<()> {
            for _ in 0..n.unsigned_abs().min(10) {
                self.fake(xproto::BUTTON_PRESS_EVENT, b, 0, 0)?;
                self.fake(xproto::BUTTON_RELEASE_EVENT, b, 0, 0)?;
            }
            Ok(())
        };
        click(if dy < 0 { 4 } else { 5 }, dy)?;
        click(if dx < 0 { 6 } else { 7 }, dx)
    }

    pub fn release_all(&mut self) -> XResult<()> {
        let ev = self.keystate.release_all();
        self.send_keys(&ev)?;
        for b in std::mem::take(&mut self.buttons) {
            self.fake(xproto::BUTTON_RELEASE_EVENT, b, 0, 0)?;
        }
        Ok(())
    }

    pub fn flush(&self) -> XResult<()> {
        self.conn.flush()?;
        Ok(())
    }

    pub fn set_clipboard(&mut self, text: &str) -> XResult<()> {
        let mut b = text.as_bytes().to_vec();
        b.truncate(CLIP_MAX);
        self.last_clip_in = Some(text.to_string());
        self.clip_out = Some(b);
        self.conn.set_selection_owner(self.win, self.atoms.clipboard, x11rb::CURRENT_TIME)?;
        self.conn.set_selection_owner(self.win, u32::from(AtomEnum::PRIMARY), x11rb::CURRENT_TIME)?;
        self.conn.flush()?;
        Ok(())
    }

    fn answer_selection_request(&self, e: &xproto::SelectionRequestEvent) -> XResult<()> {
        let prop = if e.property == x11rb::NONE { e.target } else { e.property };
        let a = &self.atoms;
        let ok = match &self.clip_out {
            Some(data) if e.owner == self.win => {
                if e.target == a.targets {
                    self.conn.change_property32(
                        PropMode::REPLACE,
                        e.requestor,
                        prop,
                        AtomEnum::ATOM,
                        &[a.targets, a.utf8, AtomEnum::STRING.into(), a.text],
                    )?;
                    true
                } else if e.target == a.utf8 || e.target == a.text || e.target == u32::from(AtomEnum::STRING) {
                    let ty: u32 = if e.target == u32::from(AtomEnum::STRING) { AtomEnum::STRING.into() } else { a.utf8 };
                    self.conn.change_property8(PropMode::REPLACE, e.requestor, prop, ty, data)?;
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        let ev = xproto::SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: if ok { prop } else { x11rb::NONE },
        };
        self.conn.send_event(false, e.requestor, EventMask::NO_EVENT, ev)?;
        self.conn.flush()?;
        Ok(())
    }

    fn fetch_cursor(&self) -> XResult<XNotice> {
        let c = xfixes::get_cursor_image(&self.conn)?.reply()?;
        let mut rgba = Vec::with_capacity(c.cursor_image.len() * 4);
        for p in &c.cursor_image {
            let a = (p >> 24) & 0xff;
            let un = |v: u32| if a == 0 { 0 } else { ((v * 255 + a / 2) / a).min(255) as u8 };
            rgba.extend_from_slice(&[un((p >> 16) & 0xff), un((p >> 8) & 0xff), un(p & 0xff), a as u8]);
        }
        Ok(XNotice::Cursor(c.xhot, c.yhot, c.width, c.height, rgba))
    }

    pub fn current_cursor(&self) -> XResult<XNotice> {
        self.fetch_cursor()
    }

    pub fn poll(&mut self) -> XResult<Vec<XNotice>> {
        let mut out = Vec::new();
        let mut damaged = false;
        while let Some(ev) = self.conn.poll_for_event()? {
            match ev {
                Event::DamageNotify(_) => damaged = true,
                Event::XfixesCursorNotify(_) => out.push(self.fetch_cursor()?),
                Event::XfixesSelectionNotify(e) => {
                    if e.owner != self.win && e.owner != x11rb::NONE && e.selection == self.atoms.clipboard {
                        self.conn.convert_selection(self.win, e.selection, self.atoms.utf8, self.atoms.prop, e.selection_timestamp)?;
                        self.conn.flush()?;
                    }
                }
                Event::SelectionNotify(e) => {
                    if e.property != x11rb::NONE && e.requestor == self.win {
                        let r = self.conn.get_property(true, self.win, e.property, AtomEnum::ANY, 0, (CLIP_MAX / 4) as u32)?.reply()?;
                        if r.type_ == self.atoms.incr {
                            tracing::debug!("ignoring INCR clipboard transfer (too large)");
                        } else {
                            let text = String::from_utf8_lossy(&r.value).into_owned();
                            if self.last_clip_in.as_deref() != Some(&text) {
                                self.last_clip_in = Some(text.clone());
                                out.push(XNotice::Clipboard(text));
                            }
                        }
                    }
                }
                Event::SelectionRequest(e) => self.answer_selection_request(&e)?,
                Event::SelectionClear(_) => {}
                _ => {}
            }
        }
        if damaged {
            out.push(XNotice::Damage);
        }
        self.conn.flush()?;
        Ok(out)
    }

    pub fn set_screen_size(&self, w: u32, h: u32) -> XResult<()> {
        set_screen_size(&self.conn, self.root, w, h)
    }

    pub fn close(mut self) {
        let _ = self.release_all();
        if let Some(mut s) = self.shm.take() {
            s.release(&self.conn);
        }
        let _ = self.conn.flush();
    }
}

fn clamp16(v: i32) -> i16 {
    v.clamp(0, i16::MAX as i32) as i16
}

pub fn set_screen_size(conn: &RustConnection, root: Window, w: u32, h: u32) -> XResult<()> {
    let res = randr::get_screen_resources(conn, root)?.reply()?;
    let (Some(&output), Some(&crtc)) = (res.outputs.first(), res.crtcs.first()) else {
        return Err("no RandR output".into());
    };
    let name = format!("{w}x{h}");
    let mut mode = None;
    let mut off = 0usize;
    for m in &res.modes {
        let n = &res.names[off..off + m.name_len as usize];
        off += m.name_len as usize;
        if n == name.as_bytes() && m.width as u32 == w && m.height as u32 == h {
            mode = Some(m.id);
        }
    }
    let mode = match mode {
        Some(m) => m,
        None => {
            let info = randr::ModeInfo {
                id: 0,
                width: w as u16,
                height: h as u16,
                dot_clock: w * h * 60,
                hsync_start: w as u16 + 1,
                hsync_end: w as u16 + 2,
                htotal: w as u16 + 3,
                hskew: 0,
                vsync_start: h as u16 + 1,
                vsync_end: h as u16 + 2,
                vtotal: h as u16 + 3,
                name_len: name.len() as u16,
                mode_flags: randr::ModeFlag::from(0u32),
            };
            let m = randr::create_mode(conn, root, info, name.as_bytes())?.reply()?.mode;
            randr::add_output_mode(conn, output, m)?.check()?;
            m
        }
    };
    let g = conn.get_geometry(root)?.reply()?;
    let (cw, ch) = (g.width as u32, g.height as u32);
    let mm = |px: u32| px * 254 / 960;
    if w > cw || h > ch {
        let (gw, gh) = (w.max(cw), h.max(ch));
        randr::set_screen_size(conn, root, gw as u16, gh as u16, mm(gw), mm(gh))?.check()?;
    }
    let r = randr::set_crtc_config(conn, crtc, x11rb::CURRENT_TIME, res.config_timestamp, 0, 0, mode, randr::Rotation::ROTATE0, &[output])?
        .reply()?;
    if r.status != randr::SetConfig::SUCCESS {
        return Err(format!("RandR SetCrtcConfig failed: {:?}", r.status).into());
    }
    randr::set_screen_size(conn, root, w as u16, h as u16, mm(w), mm(h))?.check()?;
    conn.flush()?;
    Ok(())
}

pub fn init_desktop(t: &XTarget, w: u32, h: u32, background: u32) -> XResult<()> {
    let conn = connect(t)?;
    let root = conn.setup().roots[0].root;
    randr::query_version(&conn, 1, 5)?.reply()?;
    set_screen_size(&conn, root, w, h)?;
    conn.change_window_attributes(root, &xproto::ChangeWindowAttributesAux::new().background_pixel(background))?;
    conn.clear_area(false, root, 0, 0, 0, 0)?;
    conn.set_screen_saver(0, 0, xproto::Blanking::NOT_PREFERRED, xproto::Exposures::ALLOWED)?;
    conn.change_keyboard_control(&xproto::ChangeKeyboardControlAux::new().auto_repeat_mode(xproto::AutoRepeatMode::OFF))?;
    conn.get_input_focus()?.reply()?;
    Ok(())
}

pub fn wait_for_wm(t: &XTarget, timeout: std::time::Duration) -> XResult<bool> {
    let conn = connect(t)?;
    let root = conn.setup().roots[0].root;
    let a = atom(&conn, b"_NET_SUPPORTING_WM_CHECK")?;
    let end = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < end {
        let r = conn.get_property(false, root, a, AtomEnum::WINDOW, 0, 1)?.reply()?;
        if r.value_len > 0 {
            return Ok(true);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Ok(false)
}
