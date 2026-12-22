//! Mouse and keyboard input, made directly through the X server.
//!
//! No helper programs: a click takes a few milliseconds, and the server keeps events in order.

use crate::x11::{Rect, X11};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;

/// Long enough for toolkits which look at the time between events.
const TAP: Duration = Duration::from_millis(12);

fn lost<E>(_: E) -> String {
    "The mouse and keyboard cannot be reached.".into()
}

/// The X symbol for a key named as in "ctrl+Page_Down".
fn symbol(name: &str) -> Option<u32> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(of_char(c));
    }
    let n = name.to_lowercase().replace(['_', '-', ' '], "");
    if let Some(f) = n.strip_prefix('f').and_then(|d| d.parse::<u32>().ok()).filter(|f| (1..=24).contains(f)) {
        return Some(0xffbd + f);
    }
    Some(match n.as_str() {
        "return" | "enter" => 0xff0d,
        "tab" => 0xff09,
        "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" => 0xff63,
        "home" => 0xff50,
        "end" => 0xff57,
        "left" | "arrowleft" => 0xff51,
        "up" | "arrowup" => 0xff52,
        "right" | "arrowright" => 0xff53,
        "down" | "arrowdown" => 0xff54,
        "pageup" | "prior" | "pgup" => 0xff55,
        "pagedown" | "next" | "pgdn" => 0xff56,
        "menu" => 0xff67,
        "print" | "printscreen" => 0xff61,
        "space" => 0x20,
        "plus" => '+' as u32,
        "minus" => '-' as u32,
        "equal" => '=' as u32,
        "comma" => ',' as u32,
        "period" => '.' as u32,
        "slash" => '/' as u32,
        "backslash" => '\\' as u32,
        "semicolon" => ';' as u32,
        "apostrophe" => '\'' as u32,
        "grave" => '`' as u32,
        "bracketleft" => '[' as u32,
        "bracketright" => ']' as u32,
        "ctrl" | "control" | "controll" => 0xffe3,
        "shift" | "shiftl" => 0xffe1,
        "alt" | "altl" | "option" => 0xffe9,
        "super" | "superl" | "meta" | "win" | "cmd" => 0xffeb,
        "xf86audioraisevolume" => 0x1008ff13,
        "xf86audiolowervolume" => 0x1008ff11,
        "xf86audiomute" => 0x1008ff12,
        "xf86audioplay" => 0x1008ff14,
        "xf86audiostop" => 0x1008ff15,
        "xf86audioprev" => 0x1008ff16,
        "xf86audionext" => 0x1008ff17,
        _ => return None,
    })
}

fn of_char(c: char) -> u32 {
    match c {
        '\n' => 0xff0d,
        '\t' => 0xff09,
        c if (c as u32) < 0x100 => c as u32,
        c => 0x0100_0000 | c as u32,
    }
}

/// Finds which key, and whether with Shift, makes a symbol.
struct Keymap {
    first: u8,
    per: usize,
    syms: Vec<u32>,
    shift: u8,
    caps: bool,
}

impl Keymap {
    fn find(&self, sym: u32) -> Option<(u8, bool)> {
        let at = |level: usize| self.syms.chunks_exact(self.per).position(|k| k.get(level) == Some(&sym)).map(|i| self.first + i as u8);
        let (key, shift) = at(0).map(|k| (k, false)).or_else(|| at(1).map(|k| (k, true)))?;
        // Caps Lock swaps the two for letters.
        let letter = char::from_u32(sym).is_some_and(char::is_alphabetic);
        Some((key, shift ^ (self.caps && letter)))
    }
}

pub struct Input<'a> {
    x: &'a X11,
    map: Keymap,
}

impl<'a> Input<'a> {
    pub fn new(x: &'a X11) -> Result<Self, String> {
        let c = &*x.conn;
        let (min, max) = (c.setup().min_keycode, c.setup().max_keycode);
        let r = c.get_keyboard_mapping(min, max - min + 1).map_err(lost)?.reply().map_err(lost)?;
        let caps = c.query_pointer(x.root).map_err(lost)?.reply().map_err(lost)?.mask.contains(KeyButMask::LOCK);
        let mut map = Keymap { first: min, per: r.keysyms_per_keycode as usize, syms: r.keysyms, shift: 0, caps };
        map.shift = map.find(0xffe1).ok_or("The keyboard has no Shift key.")?.0;
        Ok(Self { x, map })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.x.conn.xtest_fake_input(kind, detail, 0, self.x.root, x, y, 0).map_err(lost)?.ignore_error();
        Ok(())
    }

    fn key(&self, code: u8, down: bool) -> Result<(), String> {
        self.fake(if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT }, code, 0, 0)
    }

    /// Waits until the server has taken in everything sent so far.
    fn sync(&self) -> Result<(), String> {
        self.x.conn.get_input_focus().map_err(lost)?.reply().map_err(lost)?;
        Ok(())
    }

    /// Lets the user let go of keys such as Super, which would change what is pressed here.
    pub fn wait_for_hands(&self) {
        let end = Instant::now() + Duration::from_millis(600);
        while self.x.key_down() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn combo(&self, text: &str) -> Result<(), String> {
        let bad = || format!("There is no key called {text}.");
        let mut held = Vec::new();
        for name in text.split('+') {
            let sym = symbol(name.trim()).ok_or_else(bad)?;
            // "ctrl+T" means the T key. Shift is named when it is wanted.
            let sym = char::from_u32(sym).filter(|c| c.is_ascii_uppercase()).map_or(sym, |c| c.to_ascii_lowercase() as u32);
            let (code, shift) = self.map.find(sym).ok_or_else(bad)?;
            let letter = char::from_u32(sym).is_some_and(char::is_alphabetic);
            // "Ctrl and plus" is pressed without Shift, and that is what programs expect for zooming in.
            if sym == '+' as u32 && !held.is_empty() {
                held.push(self.map.find('=' as u32).ok_or_else(bad)?.0);
                continue;
            }
            if shift && !letter && !held.contains(&self.map.shift) {
                held.push(self.map.shift);
            }
            held.push(code);
        }
        if held.first().is_some_and(|k| self.map.find(ESCAPE).is_some_and(|e| e.0 == *k)) {
            *OWN_ESCAPE.lock().unwrap() = Some(Instant::now());
        }
        for k in &held {
            self.key(*k, true)?;
        }
        self.sync()?;
        std::thread::sleep(TAP);
        for k in held.iter().rev() {
            self.key(*k, false)?;
        }
        self.sync()
    }

    /// Whether every character is on this keyboard. Others have to be pasted.
    pub fn can_type(&self, text: &str) -> bool {
        text.chars().all(|c| self.map.find(of_char(c)).is_some())
    }

    pub fn text(&self, text: &str, pace: Duration) -> Result<(), String> {
        for c in text.chars() {
            let (code, shift) = self.map.find(of_char(c)).ok_or("A character is not on this keyboard.")?;
            if shift {
                self.key(self.map.shift, true)?;
            }
            self.key(code, true)?;
            self.key(code, false)?;
            if shift {
                self.key(self.map.shift, false)?;
            }
            self.sync()?;
            std::thread::sleep(pace);
        }
        Ok(())
    }

    pub fn point(&self, x: i32, y: i32) -> Result<(), String> {
        self.fake(MOTION_NOTIFY_EVENT, 0, x as i16, y as i16)?;
        self.sync()
    }

    pub fn click(&self, button: u8, times: u32) -> Result<(), String> {
        // A moment for what is under the pointer to notice it.
        std::thread::sleep(TAP);
        for i in 0..times {
            if i > 0 {
                std::thread::sleep(TAP * 3);
            }
            self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
            self.sync()?;
            std::thread::sleep(TAP);
            self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
        }
        self.sync()
    }

    pub fn scroll(&self, notches: i32) -> Result<(), String> {
        let button = if notches < 0 { 4 } else { 5 };
        for _ in 0..notches.unsigned_abs().min(50) {
            self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
            self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
            self.sync()?;
            std::thread::sleep(Duration::from_millis(6));
        }
        Ok(())
    }

    pub fn drag(&self, from: (i32, i32), to: (i32, i32)) -> Result<(), String> {
        self.point(from.0, from.1)?;
        std::thread::sleep(TAP);
        self.fake(BUTTON_PRESS_EVENT, 1, 0, 0)?;
        // Drags begin only after a few movements.
        let moved = (1..=12).try_for_each(|i| {
            std::thread::sleep(Duration::from_millis(8));
            self.point(from.0 + (to.0 - from.0) * i / 12, from.1 + (to.1 - from.1) * i / 12)
        });
        std::thread::sleep(TAP * 3);
        // The button is let go whatever happened.
        self.fake(BUTTON_RELEASE_EVENT, 1, 0, 0)?;
        self.sync()?;
        moved
    }
}

const ESCAPE: u32 = 0xff1b;
/// When Snowy itself last pressed Escape.
static OWN_ESCAPE: Mutex<Option<Instant>> = Mutex::new(None);

/// Notices the user pressing Escape in any window, without taking it from that window.
pub struct EscapeWatch {
    wake: OwnedFd,
}

impl EscapeWatch {
    pub fn start(pressed: impl Fn() + Send + 'static) -> Option<Self> {
        use x11rb::protocol::xinput::{self, ConnectionExt as _};
        let x = X11::connect()?;
        let key = Input::new(&x).ok()?.map.find(ESCAPE)?.0 as u32;
        x.conn.xinput_xi_query_version(2, 2).ok()?.reply().ok()?;
        let mask = xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask: vec![xinput::XIEventMask::RAW_KEY_PRESS] };
        x.conn.xinput_xi_select_events(x.root, &[mask]).ok()?.check().ok()?;
        // SAFETY: a new eventfd, owned by nobody else.
        let wake = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC);
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))?
        };
        let stop = wake.try_clone().ok()?;
        std::thread::Builder::new().stack_size(128 * 1024).spawn(move || loop {
            while let Ok(Some(e)) = x.conn.poll_for_event() {
                let Event::XinputRawKeyPress(e) = e else { continue };
                let ours = OWN_ESCAPE.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(400));
                if e.detail == key && !ours {
                    pressed();
                }
            }
            let mut fds = [x.fd(), stop.as_raw_fd()].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
            // SAFETY: two valid descriptors, both open for as long as this thread uses them.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 || fds[1].revents != 0 || fds[0].revents & libc::POLLHUP != 0 {
                return;
            }
        }).ok()?;
        Some(Self { wake })
    }
}

impl Drop for EscapeWatch {
    fn drop(&mut self) {
        // SAFETY: writes eight bytes from a live u64 to an eventfd.
        unsafe {
            libc::write(self.wake.as_raw_fd(), &1u64 as *const u64 as *const libc::c_void, 8);
        }
    }
}

/// One point in this many, each way, stands for the screen.
const COARSE: usize = 6;

/// Tells when the screen has finished changing after an action, whichever program drew on it.
/// Small steady changes, such as a blinking caret or a turning symbol, do not count.
pub struct Settle<'a> {
    x: &'a X11,
    /// Snowy's own panel moves too, and is not looked at.
    skip: Rect,
    before: Vec<u32>,
}

impl<'a> Settle<'a> {
    pub fn watch(x: &'a X11, skip: Rect) -> Self {
        let mut s = Self { x, skip, before: Vec::new() };
        s.before = s.sample();
        s
    }

    fn sample(&self) -> Vec<u32> {
        let (w, h) = self.x.screen_size();
        let Some(px) = self.x.capture(0, 0, w, h) else { return Vec::new() };
        let (w, (sx, sy, sw, sh)) = (w as usize, self.skip);
        let mut out = Vec::with_capacity((w / COARSE + 1) * (h as usize / COARSE + 1));
        for y in (0..h as usize).step_by(COARSE) {
            let own = (y as i32) >= sy && (y as i32) < sy + sh;
            for x in (0..w).step_by(COARSE) {
                let i = (y * w + x) * 4;
                let hidden = own && (x as i32) >= sx && (x as i32) < sx + sw;
                out.push(if hidden { 0 } else { u32::from_le_bytes([px[i], px[i + 1], px[i + 2], 0]) });
            }
        }
        out
    }

    /// Returns once nothing much has changed for a moment, or after `most`.
    pub fn wait(&self, most: Duration) {
        let differs = |a: &[u32], b: &[u32]| a.iter().zip(b).filter(|(a, b)| a != b).count() * 500 > a.len();
        let began = Instant::now();
        let (mut last, mut calm, mut acted) = (self.before.clone(), 0, false);
        while began.elapsed() < most {
            std::thread::sleep(Duration::from_millis(25));
            let now = self.sample();
            acted |= now != self.before;
            calm = if differs(&now, &last) { 0 } else { calm + 1 };
            last = now;
            // Until something has changed, the program may still be working out what to draw.
            if calm >= 2 && (acted || began.elapsed() >= Duration::from_millis(250)) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_known_by_their_usual_names() {
        for (name, sym) in [("Tab", 0xff09), ("ctrl", 0xffe3), ("Page_Down", 0xff56), ("F5", 0xffc2), ("w", 0x77), ("Return", 0xff0d)] {
            assert_eq!(symbol(name), Some(sym), "{name}");
        }
        assert_eq!(symbol("nonsense"), None);
    }

    #[test]
    fn caps_lock_does_not_change_what_is_typed() {
        let mut m = Keymap { first: 8, per: 2, syms: vec![0x61, 0x41, 0x31, 0x21], shift: 0, caps: false };
        assert_eq!((m.find(0x61), m.find(0x41), m.find(0x21)), (Some((8, false)), Some((8, true)), Some((9, true))));
        m.caps = true;
        assert_eq!((m.find(0x61), m.find(0x41), m.find(0x21)), (Some((8, true)), Some((8, false)), Some((9, true))));
    }
    /// Types into the windows named in SNOWY_TYPE_INTO in turn, on a desktop meant for testing.
    #[test]
    #[ignore]
    fn nothing_is_lost_after_switching_windows() {
        let x = X11::connect().unwrap();
        let names = std::env::var("SNOWY_TYPE_INTO").unwrap();
        let wins: Vec<u32> = names.split(',').map(|n| {
            x.windows(x.root, "_NET_CLIENT_LIST").into_iter().find(|w| x.describe(*w).1.contains(n)).unwrap()
        }).collect();
        for round in 0..20 {
            for w in &wins {
                x.activate_window(*w);
                while x.active_window() != Some(*w) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Input::new(&x).unwrap().text(&format!("<Round {round:02}!>"), Duration::from_millis(3)).unwrap();
            }
        }
    }
}
