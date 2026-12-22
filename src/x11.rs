//! Direct X11 access: full-screen capture, window hints, and focus.

use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

use std::sync::Arc;

/// Pixels from a capture, however they arrived.
pub enum Capture {
    Socket(Vec<u8>),
    Shared { map: SharedMap, seg: u32, conn: Arc<RustConnection> },
}

impl std::ops::Deref for Capture {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Capture::Socket(v) => v,
            // SAFETY: the mapping is `len` bytes and lives as long as `map`. The server
            // has finished writing because its reply to the request has arrived.
            Capture::Shared { map, .. } => unsafe {
                std::slice::from_raw_parts(map.ptr as *const u8, map.len)
            },
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Capture::Shared { seg, conn, .. } = self {
            let _ = shm::detach(&**conn, *seg);
            let _ = conn.flush();
        }
    }
}

/// Anonymous memory shared with the X server, released as soon as a capture is used.
pub struct SharedMap {
    fd: std::os::fd::OwnedFd,
    ptr: *mut libc::c_void,
    len: usize,
}

impl SharedMap {
    fn new(len: usize) -> Option<Self> {
        use std::os::fd::{FromRawFd, OwnedFd};
        // SAFETY: the name is a valid C string, the descriptor is checked before being
        // owned, and the mapping is checked against MAP_FAILED before use.
        unsafe {
            let raw = libc::memfd_create(c"snowy-capture".as_ptr(), libc::MFD_CLOEXEC);
            if raw < 0 {
                return None;
            }
            let fd = OwnedFd::from_raw_fd(raw);
            if libc::ftruncate(raw, len as libc::off_t) != 0 {
                return None;
            }
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                raw,
                0,
            );
            if ptr == libc::MAP_FAILED {
                return None;
            }
            Some(Self { fd, ptr, len })
        }
    }
}

impl Drop for SharedMap {
    fn drop(&mut self) {
        // SAFETY: ptr and len came from a successful mmap and are unmapped only here.
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

pub struct X11 {
    pub conn: Arc<RustConnection>,
    has_shm: bool,
    pub root: Window,
    size: (u16, u16),
    active: Atom,
    wm_state: Atom,
    above: Atom,
    skip_taskbar: Atom,
    skip_pager: Atom,
}

impl X11 {
    pub fn connect() -> Option<Self> {
        let (conn, screen_num) = RustConnection::connect(None).ok()?;
        let screen = &conn.setup().roots[screen_num];
        let (root, size) = (screen.root, (screen.width_in_pixels, screen.height_in_pixels));
        let atom = |name: &str| -> Option<Atom> {
            Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
        };
        let active = atom("_NET_ACTIVE_WINDOW")?;
        let wm_state = atom("_NET_WM_STATE")?;
        let above = atom("_NET_WM_STATE_ABOVE")?;
        let skip_taskbar = atom("_NET_WM_STATE_SKIP_TASKBAR")?;
        let skip_pager = atom("_NET_WM_STATE_SKIP_PAGER")?;
        let has_shm = conn
            .shm_query_version()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 2));
        let conn = Arc::new(conn);
        Some(Self { conn, has_shm, root, size, active, wm_state, above, skip_taskbar, skip_pager })
    }

    /// Reads a rectangle of the screen as tightly packed BGRX. The X server writes
    /// straight into shared memory when it can, which avoids copying through the socket.
    pub fn capture(&self, x: i16, y: i16, w: u16, h: u16) -> Option<Capture> {
        self.capture_window(self.root, x, y, w, h)
    }

    pub fn screen_size(&self) -> (u16, u16) {
        self.size
    }

    /// The top left of the desktop's usable area, which excludes its panels.
    pub fn work_area(&self) -> (i32, i32) {
        let v = self.property(self.root, "_NET_WORKAREA", AtomEnum::CARDINAL);
        (v.first().map_or(0, |v| *v as i32), v.get(1).map_or(0, |v| *v as i32))
    }

    pub fn fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.conn.stream().as_raw_fd()
    }

    /// A property holding a list of windows.
    pub fn windows(&self, win: Window, name: &str) -> Vec<Window> {
        self.property(win, name, AtomEnum::WINDOW)
    }

    pub fn cardinal(&self, win: Window, name: &str) -> Option<u32> {
        self.property(win, name, AtomEnum::CARDINAL).first().copied()
    }

    fn property(&self, win: Window, name: &str, kind: AtomEnum) -> Vec<u32> {
        let read = || -> Option<Vec<u32>> {
            let atom = self.conn.intern_atom(true, name.as_bytes()).ok()?.reply().ok()?.atom;
            let r = self.conn.get_property(false, win, atom, kind, 0, 4096).ok()?.reply().ok()?;
            let v = r.value32()?.collect();
            Some(v)
        };
        read().unwrap_or_default()
    }

    /// Where a mapped window is on the screen, with its size and depth.
    pub fn visible_geometry(&self, win: Window) -> Option<(i32, i32, i32, i32, u8)> {
        let attributes = self.conn.get_window_attributes(win).ok()?;
        let geometry = self.conn.get_geometry(win).ok()?;
        let place = self.conn.translate_coordinates(win, self.root, 0, 0).ok()?;
        let (a, g, p) = (attributes.reply().ok()?, geometry.reply().ok()?, place.reply().ok()?);
        (a.map_state == MapState::VIEWABLE)
            .then_some((p.dst_x as i32, p.dst_y as i32, g.width as i32, g.height as i32, g.depth))
    }

    /// Reads part of one window. With a compositor running this works even where it is covered.
    pub fn capture_window(&self, win: Window, x: i16, y: i16, w: u16, h: u16) -> Option<Capture> {
        let len = w as usize * h as usize * 4;
        if self.has_shm {
            if let Some(c) = self.capture_shm(win, x, y, w, h, len) {
                return Some(c);
            }
        }
        let reply = self
            .conn
            
.get_image(ImageFormat::Z_PIXMAP, win, x, y, w, h, !0)
            .ok()?
            .reply()
            .ok()?;
        (reply.data.len() >= len).then_some(Capture::Socket(reply.data))
    }

    fn capture_shm(&self, win: Window, x: i16, y: i16, w: u16, h: u16, len: usize) -> Option<Capture> {
        let map = SharedMap::new(len)?;
        let seg = self.conn.generate_id().ok()?;
        let fd = map.fd.try_clone().ok()?;
        self.conn.shm_attach_fd(seg, fd, false).ok()?;
        let cap = Capture::Shared { map, seg, conn: self.conn.clone() };
        let reply = self
            .conn
            .shm_get_image(
                win,
                x,
                y,
                w,
                h,
                !0,
                u8::from(ImageFormat::Z_PIXMAP),
                seg,
                0,
            )
            .ok()?
            .reply()
            .ok()?;
        (reply.size as usize >= len).then_some(cap)
    }

    /// The window that has focus, from before the panel appears.
    pub fn active_window(&self) -> Option<u32> {
        self.conn
            .get_property(false, self.root, self.active, AtomEnum::WINDOW, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()
            .filter(|w| *w != 0)
    }

    /// The topmost window at a point, other than Snowy's own.
    pub fn window_at(&self, px: i32, py: i32) -> Option<Window> {
        let desk = self.cardinal(self.root, "_NET_CURRENT_DESKTOP");
        self.windows(self.root, "_NET_CLIENT_LIST_STACKING").into_iter().rev().find(|w| {
            let on = self.cardinal(*w, "_NET_WM_DESKTOP");
            (on.is_none() || on == desk || on == Some(u32::MAX))
                && self.visible_geometry(*w).is_some_and(|(x, y, w, h, _)| px >= x && py >= y && px < x + w && py < y + h)
                && !self.describe(*w).0.starts_with("snowy")
        })
    }

    /// Whether a window is a question or message from its program.
    pub fn is_dialog(&self, win: Window) -> bool {
        let kind = self.conn.intern_atom(true, b"_NET_WM_WINDOW_TYPE_DIALOG").ok().and_then(|c| c.reply().ok()).map_or(0, |r| r.atom);
        self.property(win, "_NET_WM_WINDOW_TYPE", AtomEnum::ATOM).contains(&kind) || !self.windows(win, "WM_TRANSIENT_FOR").is_empty()
    }

    /// Whether any key is physically down.
    pub fn key_down(&self) -> bool {
        self.conn.query_keymap().ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.keys.iter().any(|b| *b != 0))
    }

    /// The program a window belongs to, and its title.
    pub fn describe(&self, win: Window) -> (String, String) {
        let read = |name: &str| -> Option<String> {
            let a = self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
            let r = self.conn.get_property(false, win, a, AtomEnum::ANY, 0, 256).ok()?.reply().ok()?;
            let s = String::from_utf8_lossy(&r.value).replace('\0', " ").trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        (read("WM_CLASS").unwrap_or_default(), read("_NET_WM_NAME").or_else(|| read("WM_NAME")).unwrap_or_default())
    }

    /// Whether the window manager may give the keyboard to the panel. It would otherwise pass it on to
    /// the panel whenever the window in use is minimized or closed.
    pub fn set_takes_keyboard(&self, win: u32, takes: bool) {
        // WM_HINTS with only the input field set.
        let hints = [1, takes as u32, 0, 0, 0, 0, 0, 0, 0];
        let _ = self.conn.change_property32(PropMode::REPLACE, win, AtomEnum::WM_HINTS, AtomEnum::WM_HINTS, &hints);
        let _ = self.conn.flush();
    }

    pub fn activate_window(&self, win: u32) {
        let event = ClientMessageEvent::new(32, win, self.active, [2, CURRENT_TIME, 0, 0, 0]);
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
        let _ = self.conn.flush();
    }

    pub fn pointer(&self) -> Option<(i32, i32)> {
        let r = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some((r.root_x as i32, r.root_y as i32))
    }

    /// Hints applied once while unmapped: stay above, stay out of the taskbar.
    pub fn set_panel_hints(&self, win: u32) {
        // Time zero asks the window manager not to give focus when the window appears.
        if let Some(a) = self.conn.intern_atom(false, b"_NET_WM_USER_TIME").ok().and_then(|c| c.reply().ok()) {
            let _ = self.conn.change_property32(PropMode::REPLACE, win, a.atom, AtomEnum::CARDINAL, &[0]);
        }
        let states = [self.above, self.skip_taskbar, self.skip_pager];
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            self.wm_state,
            AtomEnum::ATOM,
            &states,
        );
        let _ = self.conn.flush();
    }

    /// Asks the window manager for focus as a pager would, which bypasses focus
    /// stealing prevention for a window the user has just explicitly summoned.
    pub fn activate(&self, win: u32) {
        let event = ClientMessageEvent::new(32, win, self.active, [2, CURRENT_TIME, 0, 0, 0]);
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
        let _ = self.conn.set_input_focus(InputFocus::PARENT, win, CURRENT_TIME);
        let _ = self.conn.configure_window(
            win,
            &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
        );
        let _ = self.conn.flush();
    }

    /// Limits mouse input to these rectangles, so clicks elsewhere reach the
    /// apps underneath and dismiss the panel through the normal loss of focus.
    pub fn set_input_region(&self, win: u32, rects: &[(i16, i16, u16, u16)]) {
        let list: Vec<Rectangle> = rects
            .iter()
            .map(|&(x, y, width, height)| Rectangle { x, y, width, height })
            .collect();
        let _ = self.conn.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            win,
            0,
            0,
            &list,
        );
        let _ = self.conn.flush();
    }

    // --- the windows of other programs ---

    fn atom(&self, name: &str) -> u32 {
        self.conn.intern_atom(true, name.as_bytes()).ok().and_then(|c| c.reply().ok()).map_or(0, |r| r.atom)
    }

    fn atoms(&self, win: Window, name: &str) -> Vec<u32> {
        self.property(win, name, AtomEnum::ATOM)
    }

    /// None for windows that have gone, and for the desktop, its panels and Snowy itself.
    pub fn app(&self, id: Window) -> Option<App> {
        let (class, title) = self.describe(id);
        let kinds = self.atoms(id, "_NET_WM_WINDOW_TYPE");
        if class.starts_with("snowy") || ["DESKTOP", "DOCK"].iter().any(|k| kinds.contains(&self.atom(&format!("_NET_WM_WINDOW_TYPE_{k}")))) {
            return None;
        }
        let geometry = self.conn.get_geometry(id).ok()?;
        let place = self.conn.translate_coordinates(id, self.root, 0, 0).ok()?;
        let (g, p) = (geometry.reply().ok()?, place.reply().ok()?);
        let (x, y, w, h) = (p.dst_x as i32, p.dst_y as i32, g.width as i32, g.height as i32);
        // Shadows are part of the window when a program draws its own frame, and the frame is outside it otherwise.
        let edges = |name: &str| <[u32; 4]>::try_from(self.property(id, name, AtomEnum::CARDINAL)).ok().map(|e| e.map(|v| v as i32));
        let edge = match edges("_GTK_FRAME_EXTENTS") {
            Some(e) => e,
            None => edges("_NET_FRAME_EXTENTS").unwrap_or_default().map(|v| -v),
        };
        let [l, r, t, b] = edge;
        let states = self.atoms(id, "_NET_WM_STATE");
        let is = |s: &str| states.contains(&self.atom(&format!("_NET_WM_STATE_{s}")));
        let desk = self.cardinal(id, "_NET_WM_DESKTOP");
        Some(App {
            id, class: class.to_lowercase(), title, edge,
            x: x + l, y: y + t, w: w - l - r, h: h - t - b,
            minimized: is("HIDDEN"),
            maximized: is("MAXIMIZED_VERT") && is("MAXIMIZED_HORZ"),
            tiled: is("MAXIMIZED_VERT") != is("MAXIMIZED_HORZ"),
            fullscreen: is("FULLSCREEN"),
            wants_attention: is("DEMANDS_ATTENTION"),
            here: desk.is_none() || desk == Some(u32::MAX) || desk == self.cardinal(self.root, "_NET_CURRENT_DESKTOP"),
        })
    }

    /// The windows of programs, the frontmost first.
    pub fn apps(&self) -> Vec<App> {
        self.windows(self.root, "_NET_CLIENT_LIST_STACKING").into_iter().rev().filter_map(|w| self.app(w)).collect()
    }

    /// Whether someone could be using this window now.
    pub fn usable(&self, id: Window) -> bool {
        self.windows(self.root, "_NET_CLIENT_LIST").contains(&id) && self.app(id).is_some_and(|a| !a.minimized && a.here)
    }

    /// Asks the window manager for something, as a taskbar would.
    fn request(&self, win: Window, what: &str, data: [u32; 5]) {
        let kind = self.conn.intern_atom(false, what.as_bytes()).ok().and_then(|c| c.reply().ok()).map_or(0, |r| r.atom);
        let event = ClientMessageEvent::new(32, win, kind, data);
        let _ = self.conn.send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event);
        let _ = self.conn.flush();
    }

    pub fn minimize(&self, win: Window) {
        self.request(win, "WM_CHANGE_STATE", [3, 0, 0, 0, 0]);
    }

    pub fn close(&self, win: Window) {
        self.request(win, "_NET_CLOSE_WINDOW", [CURRENT_TIME, 2, 0, 0, 0]);
    }

    pub fn maximize(&self, win: Window, on: bool) {
        let (v, h) = (self.atom("_NET_WM_STATE_MAXIMIZED_VERT"), self.atom("_NET_WM_STATE_MAXIMIZED_HORZ"));
        self.request(win, "_NET_WM_STATE", [on as u32, v, h, 2, 0]);
    }

    pub fn fullscreen(&self, win: Window, on: bool) {
        self.request(win, "_NET_WM_STATE", [on as u32, self.atom("_NET_WM_STATE_FULLSCREEN"), 0, 2, 0]);
    }

    /// Puts the visible part of a window here. Without `size`, only its position changes.
    pub fn place(&self, a: &App, x: i32, y: i32, size: Option<(i32, i32)>) {
        let [l, r, t, b] = a.edge;
        // Positions are those of the window itself (static gravity), sent on behalf of the user.
        let mut flags = 10 | 1 << 8 | 1 << 9 | 2 << 12;
        let (mut w, mut h) = (0, 0);
        if let Some(s) = size {
            flags |= 1 << 10 | 1 << 11;
            (w, h) = ((s.0 + l + r).max(1), (s.1 + t + b).max(1));
        }
        self.request(a.id, "_NET_MOVERESIZE_WINDOW", [flags, (x - l) as u32, (y - t) as u32, w as u32, h as u32]);
    }

    /// The monitor a point is on, and the part of it that panels leave free.
    pub fn monitor(&self, x: i32, y: i32) -> (Rect, Rect) {
        use x11rb::protocol::randr::ConnectionExt as _;
        let whole = (0, 0, self.size.0 as i32, self.size.1 as i32);
        let all: Vec<Rect> = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok())
            .map(|r| r.monitors.iter().map(|m| (m.x as i32, m.y as i32, m.width as i32, m.height as i32)).collect()).unwrap_or_default();
        let holds = |m: &&Rect| x >= m.0 && y >= m.1 && x < m.0 + m.2 && y < m.1 + m.3;
        let m = *all.iter().find(holds).or(all.first()).unwrap_or(&whole);
        let desk = self.cardinal(self.root, "_NET_CURRENT_DESKTOP").unwrap_or(0) as usize;
        let areas = self.property(self.root, "_NET_WORKAREA", AtomEnum::CARDINAL);
        let free = areas.chunks_exact(4).nth(desk).map_or(whole, |a| (a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32));
        let (l, t) = (m.0.max(free.0), m.1.max(free.1));
        let (r, b) = ((m.0 + m.2).min(free.0 + free.2), (m.1 + m.3).min(free.1 + free.3));
        (m, if r > l && b > t { (l, t, r - l, b - t) } else { m })
    }
}

pub type Rect = (i32, i32, i32, i32);

/// A program's window. The position and size are of what can be seen, without shadows and with the frame.
#[derive(Clone, Debug)]
pub struct App {
    pub id: Window,
    pub class: String,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub minimized: bool,
    pub maximized: bool,
    pub tiled: bool,
    pub fullscreen: bool,
    pub wants_attention: bool,
    /// On the workspace being shown.
    pub here: bool,
    /// From the window's own edges in to the visible ones: left, right, top, bottom.
    edge: [i32; 4],
}
