
use std::collections::HashMap;

pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_SHIFT_R: u32 = 0xffe2;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_CONTROL_R: u32 = 0xffe4;
pub const XK_ALT_L: u32 = 0xffe9;
pub const XK_ALT_R: u32 = 0xffea;
pub const XK_SUPER_L: u32 = 0xffeb;
pub const XK_SUPER_R: u32 = 0xffec;

pub fn key_to_keysym(key: &str, code: &str) -> Option<(u32, bool)> {
    let right = code.ends_with("Right");
    let named = match key {
        "Enter" => 0xff0d,
        "Backspace" => 0xff08,
        "Tab" => 0xff09,
        "Escape" => 0xff1b,
        "Delete" => 0xffff,
        "Insert" => 0xff63,
        "Home" => 0xff50,
        "End" => 0xff57,
        "PageUp" => 0xff55,
        "PageDown" => 0xff56,
        "ArrowLeft" => 0xff51,
        "ArrowUp" => 0xff52,
        "ArrowRight" => 0xff53,
        "ArrowDown" => 0xff54,
        "Shift" => if right { XK_SHIFT_R } else { XK_SHIFT_L },
        "Control" => if right { XK_CONTROL_R } else { XK_CONTROL_L },
        "Alt" => if right { XK_ALT_R } else { XK_ALT_L },
        "Meta" | "OS" | "Super" => if right { XK_SUPER_R } else { XK_SUPER_L },
        "ContextMenu" => 0xff67,
        "Pause" => 0xff13,
        "PrintScreen" => 0xff61,
        "ScrollLock" => 0xff14,
        "F1" => 0xffbe,
        "F2" => 0xffbf,
        "F3" => 0xffc0,
        "F4" => 0xffc1,
        "F5" => 0xffc2,
        "F6" => 0xffc3,
        "F7" => 0xffc4,
        "F8" => 0xffc5,
        "F9" => 0xffc6,
        "F10" => 0xffc7,
        "F11" => 0xffc8,
        "F12" => 0xffc9,
        "CapsLock" | "NumLock" | "AltGraph" | "Dead" | "Unidentified" | "Process" | "Compose" => return None,
        _ => 0,
    };
    if named != 0 {
        return Some((named, false));
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some((char_to_keysym(c), true)),
        _ => None,
    }
}

pub fn char_to_keysym(c: char) -> u32 {
    let cp = c as u32;
    match cp {
        0x20..=0x7e | 0xa0..=0xff => cp,
        _ => 0x0100_0000 | cp,
    }
}

pub fn is_shift(ks: u32) -> bool {
    ks == XK_SHIFT_L || ks == XK_SHIFT_R
}

pub fn is_modifier(ks: u32) -> bool {
    matches!(ks, 0xffe1..=0xffee)
}

pub fn browser_button_to_x(b: u8) -> Option<u8> {
    match b {
        0 => Some(1),
        1 => Some(2),
        2 => Some(3),
        3 => Some(8),
        4 => Some(9),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct KeyTable {
    map: HashMap<u32, (u8, u8)>,
    spare: Vec<u8>,
    next_spare: usize,
    pub keysyms_per_keycode: u8,
}

impl KeyTable {
    pub fn from_mapping(min_keycode: u8, keysyms_per_keycode: u8, keysyms: &[u32]) -> Self {
        let per = keysyms_per_keycode.max(1) as usize;
        let mut map: HashMap<u32, (u8, u8)> = HashMap::new();
        let mut spare = Vec::new();
        for (i, syms) in keysyms.chunks(per).enumerate() {
            let kc = min_keycode as usize + i;
            if kc > 255 {
                break;
            }
            let kc = kc as u8;
            if syms.iter().all(|s| *s == 0) {
                spare.push(kc);
                continue;
            }
            for (level, sym) in syms.iter().take(2).enumerate() {
                if *sym == 0 {
                    continue;
                }
                let e = map.entry(*sym).or_insert((kc, level as u8));
                if e.1 > level as u8 {
                    *e = (kc, level as u8);
                }
            }
        }
        spare.sort_unstable_by(|a, b| b.cmp(a));
        KeyTable { map, spare, next_spare: 0, keysyms_per_keycode: per as u8 }
    }

    pub fn lookup(&self, keysym: u32) -> Option<(u8, u8)> {
        self.map.get(&keysym).copied()
    }

    pub fn bind_spare(&mut self, keysym: u32) -> Option<u8> {
        if self.spare.is_empty() {
            return None;
        }
        let kc = self.spare[self.next_spare % self.spare.len()];
        self.next_spare += 1;
        self.map.retain(|_, v| v.0 != kc);
        self.map.insert(keysym, (kc, 0));
        Some(kc)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fake {
    Press(u8),
    Release(u8),
}

#[derive(Debug, Default, PartialEq)]
pub struct KeyPlan {
    pub remap: Option<(u8, u32)>,
    pub events: Vec<Fake>,
}

#[derive(Debug, Default)]
pub struct KeyState {
    pressed: HashMap<String, u8>,
    mods: Vec<(u8, u32)>,
}

impl KeyState {
    fn held_where(&self, f: impl Fn(u32) -> bool) -> Vec<u8> {
        self.mods.iter().filter(|(_, ks)| f(*ks)).map(|(kc, _)| *kc).collect()
    }

    pub fn is_pressed(&self, code: &str) -> bool {
        self.pressed.contains_key(code)
    }

    pub fn key_down(&mut self, table: &mut KeyTable, key: &str, code: &str, altgr: bool) -> KeyPlan {
        let Some((ks, printable)) = key_to_keysym(key, code) else {
            return KeyPlan::default();
        };
        let mut plan = KeyPlan::default();

        if is_modifier(ks) {
            if self.pressed.contains_key(code) {
                return plan;
            }
            let Some((kc, _)) = table.lookup(ks) else { return plan };
            self.pressed.insert(code.to_string(), kc);
            self.mods.push((kc, ks));
            plan.events.push(Fake::Press(kc));
            return plan;
        }

        if let Some(kc) = self.pressed.remove(code) {
            plan.events.push(Fake::Release(kc));
        }

        let (kc, need_shift) = match table.lookup(ks) {
            Some((kc, level)) => (kc, Some(level == 1)),
            None => match table.bind_spare(ks) {
                Some(kc) => {
                    plan.remap = Some((kc, ks));
                    (kc, None)
                }
                None => return plan,
            },
        };

        let mut pre: Vec<Fake> = Vec::new();
        let mut post: Vec<Fake> = Vec::new();
        if printable {
            let shifts = self.held_where(is_shift);
            match need_shift {
                Some(true) if shifts.is_empty() => {
                    if let Some((skc, _)) = table.lookup(XK_SHIFT_L) {
                        pre.push(Fake::Press(skc));
                        post.push(Fake::Release(skc));
                    }
                }
                Some(false) if !shifts.is_empty() => {
                    for s in shifts {
                        pre.push(Fake::Release(s));
                        post.push(Fake::Press(s));
                    }
                }
                _ => {}
            }
            if altgr {
                for m in self.held_where(|ks| matches!(ks, XK_CONTROL_L | XK_CONTROL_R | XK_ALT_L | XK_ALT_R)) {
                    pre.push(Fake::Release(m));
                    post.push(Fake::Press(m));
                }
            }
        }
        plan.events.extend(pre.iter().copied());
        plan.events.push(Fake::Press(kc));
        plan.events.extend(post.iter().rev().copied());
        self.pressed.insert(code.to_string(), kc);
        plan
    }

    pub fn key_up(&mut self, code: &str) -> Vec<Fake> {
        match self.pressed.remove(code) {
            Some(kc) => {
                self.mods.retain(|(m, _)| *m != kc);
                vec![Fake::Release(kc)]
            }
            None => Vec::new(),
        }
    }

    pub fn release_all(&mut self) -> Vec<Fake> {
        let ev: Vec<Fake> = self.pressed.drain().map(|(_, kc)| Fake::Release(kc)).collect();
        self.mods.clear();
        ev
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us() -> KeyTable {
        let min = 8u8;
        let per = 2usize;
        let mut syms = vec![0u32; (202 - 8) * per];
        let mut set = |kc: usize, a: u32, b: u32| {
            syms[(kc - 8) * per] = a;
            syms[(kc - 8) * per + 1] = b;
        };
        set(38, 'a' as u32, 'A' as u32);
        set(54, 'c' as u32, 'C' as u32);
        set(10, '1' as u32, '!' as u32);
        set(50, XK_SHIFT_L, 0);
        set(62, XK_SHIFT_R, 0);
        set(37, XK_CONTROL_L, 0);
        set(64, XK_ALT_L, 0);
        set(23, 0xff09, 0xfe20);
        set(36, 0xff0d, 0);
        for kc in 8..202 {
            if syms[(kc - 8) * per] == 0 && kc != 200 && kc != 201 {
                syms[(kc - 8) * per] = 0x1000 + kc as u32;
            }
        }
        KeyTable::from_mapping(min, per as u8, &syms)
    }

    #[test]
    fn keysym_names_and_chars() {
        assert_eq!(key_to_keysym("Enter", "Enter"), Some((0xff0d, false)));
        assert_eq!(key_to_keysym("Shift", "ShiftRight"), Some((XK_SHIFT_R, false)));
        assert_eq!(key_to_keysym("a", "KeyA"), Some(('a' as u32, true)));
        assert_eq!(key_to_keysym(" ", "Space"), Some((0x20, true)));
        assert_eq!(key_to_keysym("é", "KeyE"), Some((0xe9, true)));
        assert_eq!(key_to_keysym("€", "KeyE"), Some((0x0100_20ac, true)));
        assert_eq!(key_to_keysym("CapsLock", "CapsLock"), None);
        assert_eq!(key_to_keysym("Dead", "Quote"), None);
        assert_eq!(key_to_keysym("F11", "F11"), Some((0xffc8, false)));
    }

    #[test]
    fn lowercase_letter_is_plain_press() {
        let mut t = us();
        let mut s = KeyState::default();
        let p = s.key_down(&mut t, "a", "KeyA", false);
        assert_eq!(p.events, vec![Fake::Press(38)]);
        assert_eq!(s.key_up("KeyA"), vec![Fake::Release(38)]);
    }

    #[test]
    fn uppercase_without_shift_adds_shift() {
        let mut t = us();
        let mut s = KeyState::default();
        let p = s.key_down(&mut t, "A", "KeyA", false);
        assert_eq!(p.events, vec![Fake::Press(50), Fake::Press(38), Fake::Release(50)]);
    }

    #[test]
    fn uppercase_with_shift_held_is_plain_press() {
        let mut t = us();
        let mut s = KeyState::default();
        assert_eq!(s.key_down(&mut t, "Shift", "ShiftLeft", false).events, vec![Fake::Press(50)]);
        assert_eq!(s.key_down(&mut t, "!", "Digit1", false).events, vec![Fake::Press(10)]);
        assert_eq!(s.key_up("Digit1"), vec![Fake::Release(10)]);
        assert_eq!(s.key_up("ShiftLeft"), vec![Fake::Release(50)]);
    }

    #[test]
    fn unshifted_char_while_shift_held_releases_shift_temporarily() {
        let mut t = us();
        let mut s = KeyState::default();
        s.key_down(&mut t, "Shift", "ShiftRight", false);
        let p = s.key_down(&mut t, "a", "KeyA", false);
        assert_eq!(p.events, vec![Fake::Release(62), Fake::Press(38), Fake::Press(62)]);
    }

    #[test]
    fn shift_tab_keeps_shift() {
        let mut t = us();
        let mut s = KeyState::default();
        s.key_down(&mut t, "Shift", "ShiftLeft", false);
        assert_eq!(s.key_down(&mut t, "Tab", "Tab", false).events, vec![Fake::Press(23)]);
    }

    #[test]
    fn ctrl_c_and_ctrl_shift_c() {
        let mut t = us();
        let mut s = KeyState::default();
        assert_eq!(s.key_down(&mut t, "Control", "ControlLeft", false).events, vec![Fake::Press(37)]);
        assert_eq!(s.key_down(&mut t, "c", "KeyC", false).events, vec![Fake::Press(54)]);
        s.key_up("KeyC");
        s.key_down(&mut t, "Shift", "ShiftLeft", false);
        assert_eq!(s.key_down(&mut t, "C", "KeyC", false).events, vec![Fake::Press(54)]);
    }

    #[test]
    fn unmapped_symbol_uses_spare_keycode() {
        let mut t = us();
        let mut s = KeyState::default();
        let p = s.key_down(&mut t, "€", "KeyE", false);
        assert_eq!(p.remap, Some((201, 0x0100_20ac)));
        assert_eq!(p.events, vec![Fake::Press(201)]);
        assert_eq!(s.key_up("KeyE"), vec![Fake::Release(201)]);
        let p = s.key_down(&mut t, "ß", "Minus", false);
        assert_eq!(p.remap, Some((200, 0xdf)));
        let p = s.key_down(&mut t, "€", "KeyE", false);
        assert_eq!(p.remap, None);
        assert_eq!(p.events, vec![Fake::Press(201)]);
    }

    #[test]
    fn release_pairs_by_physical_code_even_if_key_changed() {
        let mut t = us();
        let mut s = KeyState::default();
        s.key_down(&mut t, "1", "Digit1", false);
        assert_eq!(s.key_up("Digit1"), vec![Fake::Release(10)]);
        assert!(s.key_up("Digit1").is_empty());
    }

    #[test]
    fn autorepeat_becomes_release_press() {
        let mut t = us();
        let mut s = KeyState::default();
        s.key_down(&mut t, "a", "KeyA", false);
        assert_eq!(s.key_down(&mut t, "a", "KeyA", false).events, vec![Fake::Release(38), Fake::Press(38)]);
        s.key_down(&mut t, "Shift", "ShiftLeft", false);
        assert!(s.key_down(&mut t, "Shift", "ShiftLeft", false).events.is_empty());
    }

    #[test]
    fn altgr_char_releases_ctrl_alt_around_key() {
        let mut t = us();
        let mut s = KeyState::default();
        s.key_down(&mut t, "Control", "ControlLeft", false);
        s.key_down(&mut t, "Alt", "AltLeft", false);
        let p = s.key_down(&mut t, "!", "Digit1", true);
        assert_eq!(
            p.events,
            vec![
                Fake::Press(50),
                Fake::Release(37),
                Fake::Release(64),
                Fake::Press(10),
                Fake::Press(64),
                Fake::Press(37),
                Fake::Release(50)
            ]
        );
    }

    #[test]
    fn release_all_clears_state() {
        let mut t = us();
        let mut s = KeyState::default();
        s.key_down(&mut t, "Control", "ControlLeft", false);
        s.key_down(&mut t, "a", "KeyA", false);
        let mut r = s.release_all();
        r.sort_by_key(|f| match f {
            Fake::Release(k) => *k,
            Fake::Press(k) => *k,
        });
        assert_eq!(r, vec![Fake::Release(37), Fake::Release(38)]);
        assert!(s.release_all().is_empty());
    }

    #[test]
    fn mouse_buttons() {
        assert_eq!(browser_button_to_x(0), Some(1));
        assert_eq!(browser_button_to_x(2), Some(3));
        assert_eq!(browser_button_to_x(7), None);
    }
}
