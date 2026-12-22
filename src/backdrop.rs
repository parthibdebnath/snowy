//! What is behind the panel, kept current for the glass.
//!
//! A snapshot taken before the panel appears is exact. After that the panel's own pixels are in
//! the way, so the windows below are read one at a time and stacked here. Where the stack has
//! changed since the start, it replaces the snapshot. The thread sleeps until the X server
//! reports that a window below was drawn on, moved or restacked, so a still desktop costs nothing.

use crate::x11::X11;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;

/// Enough for soft, blurred motion, and cheap.
const INTERVAL: Duration = Duration::from_millis(80);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    pub fn clip(self, o: Area) -> Area {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (r, b) = ((self.x + self.w).min(o.x + o.w), (self.y + self.h).min(o.y + o.h));
        Area { x, y, w: (r - x).max(0), h: (b - y).max(0) }
    }
}

/// New pixels for part of the backdrop, as tightly packed BGRX.
#[derive(Debug)]
pub struct Patch {
    pub area: Area,
    pub pixels: Vec<u8>,
}

pub struct Watcher {
    stop: Arc<AtomicBool>,
    /// The part the glass can show. Nothing outside it is read.
    seen: Arc<Mutex<Area>>,
    wake: OwnedFd,
}

impl Watcher {
    pub fn look_at(&self, seen: Area) {
        *self.seen.lock().unwrap() = seen;
        self.poke();
    }

    fn poke(&self) {
        // SAFETY: writes eight bytes from a live u64 to an eventfd.
        unsafe {
            libc::write(self.wake.as_raw_fd(), &1u64 as *const u64 as *const libc::c_void, 8);
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.poke();
    }
}

struct Win {
    id: Window,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    opaque: bool,
}

/// The windows on this desktop that reach into the area, lowest first. Anything under a window
/// that covers the whole area is left out.
fn below(x: &X11, own: Window, area: Area) -> Vec<Win> {
    let desk = x.cardinal(x.root, "_NET_CURRENT_DESKTOP");
    let mut out = Vec::new();
    for id in x.windows(x.root, "_NET_CLIENT_LIST_STACKING").into_iter().rev() {
        if id == own {
            continue;
        }
        let on = x.cardinal(id, "_NET_WM_DESKTOP");
        if on.is_some() && on != desk && on != Some(u32::MAX) {
            continue;
        }
        let Some((gx, gy, w, h, depth)) = x.visible_geometry(id) else { continue };
        if gx >= area.x + area.w || gy >= area.y + area.h || gx + w <= area.x || gy + h <= area.y {
            continue;
        }
        let covers = gx <= area.x && gy <= area.y && gx + w >= area.x + area.w && gy + h >= area.y + area.h;
        out.push(Win { id, x: gx, y: gy, w, h, opaque: depth == 24 });
        if covers && depth == 24 {
            break;
        }
    }
    out.reverse();
    out
}

/// What the windows below `own` show in an area, as BGRX.
pub fn under(x: &X11, own: Window, area: Area) -> Vec<u8> {
    stack(x, &below(x, own, area), area)
}

/// Stacks the windows onto a clear BGRA image. Alpha is left below 255 where the wallpaper shows.
fn stack(x: &X11, wins: &[Win], area: Area) -> Vec<u8> {
    let mut dst = vec![0u8; (area.w * area.h * 4) as usize];
    for win in wins {
        let (x0, y0) = (win.x.max(area.x), win.y.max(area.y));
        let (x1, y1) = ((win.x + win.w).min(area.x + area.w), (win.y + win.h).min(area.y + area.h));
        let (w, h) = (x1 - x0, y1 - y0);
        if w <= 0 || h <= 0 {
            continue;
        }
        let Some(px) = x.capture_window(win.id, (x0 - win.x) as i16, (y0 - win.y) as i16, w as u16, h as u16) else { continue };
        let stride = (w * 4) as usize;
        for row in 0..h as usize {
            let at = (((y0 - area.y) as usize + row) * area.w as usize + (x0 - area.x) as usize) * 4;
            let (s, d) = (&px[row * stride..][..stride], &mut dst[at..at + stride]);
            if win.opaque {
                d.copy_from_slice(s);
                d.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                continue;
            }
            for (s, d) in s.chunks_exact(4).zip(d.chunks_exact_mut(4)) {
                let keep = 255 - s[3] as u32;
                for i in 0..4 {
                    d[i] = (s[i] as u32 + d[i] as u32 * keep / 255).min(255) as u8;
                }
            }
        }
    }
    dst
}

/// The part of the wallpaper behind the area, as BGRA. Read only if something moves away from it.
fn wallpaper(monitor: Area, area: Area) -> Option<Vec<u8>> {
    let get = |k: &str| {
        let o = std::process::Command::new("gsettings").args(["get", "org.cinnamon.desktop.background", k]).output().ok()?;
        Some(String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string())
    };
    let path = get("picture-uri")?.strip_prefix("file://")?.replace("%20", " ");
    let img = image::open(path).ok()?.into_rgb8();
    let k = (monitor.w as f32 / img.width() as f32).max(monitor.h as f32 / img.height() as f32);
    let (ox, oy) = ((img.width() as f32 * k - monitor.w as f32) / 2.0, (img.height() as f32 * k - monitor.h as f32) / 2.0);
    let mut out = Vec::with_capacity((area.w * area.h * 4) as usize);
    for y in 0..area.h {
        for x in 0..area.w {
            // Nearest pixel is enough: this is only ever seen blurred.
            let sx = ((x + area.x - monitor.x) as f32 + ox) / k;
            let sy = ((y + area.y - monitor.y) as f32 + oy) / k;
            let p = img.get_pixel((sx.max(0.0) as u32).min(img.width() - 1), (sy.max(0.0) as u32).min(img.height() - 1));
            out.extend([p[2], p[1], p[0], 255]);
        }
    }
    Some(out)
}

/// Whether two rows look different. Tiny differences would not survive the blur.
fn differ(a: &[u8], b: &[u8]) -> bool {
    a != b && a.iter().zip(b).fold(false, |d, (a, b)| d | (a.abs_diff(*b) > 5))
}

struct Watch<'a> {
    x: &'a X11,
    own: Window,
    monitor: Area,
    area: Area,
    snap: Vec<u8>,
    watched: Vec<(Window, u32)>,
}

impl Watch<'_> {
    /// Asks for reports on these windows, and stops those on any others.
    fn follow(&mut self, wins: &[Win]) -> Option<()> {
        let c = &*self.x.conn;
        self.watched.retain(|(id, dmg)| {
            let keep = wins.iter().any(|w| w.id == *id);
            if !keep {
                let _ = c.damage_destroy(*dmg).map(|k| k.ignore_error());
            }
            keep
        });
        for w in wins {
            if !self.watched.iter().any(|(id, _)| *id == w.id) {
                let dmg = c.generate_id().ok()?;
                let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
                c.change_window_attributes(w.id, &mask).ok()?.ignore_error();
                c.damage_create(dmg, w.id, damage::ReportLevel::BOUNDING_BOX).ok()?.ignore_error();
                self.watched.push((w.id, dmg));
            }
        }
        // Re-arms the reports, which otherwise come only as the damaged part grows.
        for (_, dmg) in &self.watched {
            c.damage_subtract(*dmg, x11rb::NONE, x11rb::NONE).ok()?.ignore_error();
        }
        c.flush().ok()
    }

    fn run(&mut self, stop: &AtomicBool, wake: i32, seen: &Mutex<Area>, send: impl Fn(Patch) -> bool) -> Option<()> {
        let (x, area) = (self.x, self.area);
        let c = &*x.conn;
        c.damage_query_version(1, 1).ok()?.reply().ok()?;
        c.change_window_attributes(x.root, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE)).ok()?;
        let list = c.intern_atom(false, b"_NET_CLIENT_LIST_STACKING").ok()?.reply().ok()?.atom;
        let desk = c.intern_atom(false, b"_NET_CURRENT_DESKTOP").ok()?.reply().ok()?.atom;

        let mut wins = below(x, self.own, area);
        self.follow(&wins)?;
        let first = stack(x, &wins, area);
        let mut last = first.clone();
        let mut wall: Option<Option<Vec<u8>>> = None;
        let mut looked = Area { x: 0, y: 0, w: 0, h: 0 };

        loop {
            let (mut moved, mut drawn) = (false, false);
            let look = seen.lock().unwrap().clip(area);
            while let Some(e) = c.poll_for_event().ok()? {
                match e {
                    Event::DamageNotify(d) => {
                        let r = Area { x: d.geometry.x as i32 + d.area.x as i32, y: d.geometry.y as i32 + d.area.y as i32,
                                       w: d.area.width as i32, h: d.area.height as i32 };
                        // Frames made by the window manager shift the origin, so its place is taken from the list.
                        let r = wins.iter().find(|w| w.id == d.drawable)
                            .map_or(r, |w| Area { x: w.x + d.area.x as i32, y: w.y + d.area.y as i32, ..r }).clip(look);
                        drawn |= r.w > 0 && r.h > 0;
                    }
                    Event::PropertyNotify(p) => moved |= p.atom == list || p.atom == desk,
                    Event::ConfigureNotify(_) | Event::UnmapNotify(_) | Event::MapNotify(_) | Event::DestroyNotify(_) => moved = true,
                    _ => {}
                }
            }
            if stop.load(Ordering::SeqCst) {
                return Some(());
            }
            if look.w == 0 || look.h == 0 || !(moved || drawn || look != looked) {
                let mut p = [
                    libc::pollfd { fd: x.fd(), events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 },
                ];
                // SAFETY: two valid pollfds, then a read of eight bytes into a live u64.
                unsafe {
                    libc::poll(p.as_mut_ptr(), 2, -1);
                    if p[1].revents != 0 {
                        let mut n = 0u64;
                        libc::read(wake, &mut n as *mut u64 as *mut libc::c_void, 8);
                    }
                }
                continue;
            }
            let started = Instant::now();
            if moved {
                wins = below(x, self.own, area);
            }
            self.follow(&wins)?;
            looked = look;
            let now = stack(x, &wins, look);
            let (stride, full) = ((look.w * 4) as usize, (area.w * 4) as usize);
            let start = (look.y - area.y) as usize * full + (look.x - area.x) as usize * 4;
            let mut changed = false;
            for (row, line) in now.chunks_exact(stride).enumerate() {
                let old = &mut last[start + row * full..][..stride];
                if differ(line, old) {
                    old.copy_from_slice(line);
                    changed = true;
                }
            }
            if changed && !send(Patch { area: look, pixels: self.merge(&now, &first, look, &mut wall) }) {
                return Some(());
            }
            // Leaves far more time idle than was spent, however busy the machine is.
            std::thread::sleep(INTERVAL.saturating_sub(started.elapsed()).max(started.elapsed() * 4));
        }
    }

    /// The exact snapshot, except where the windows have changed since it was taken.
    fn merge(&self, now: &[u8], first: &[u8], look: Area, wall: &mut Option<Option<Vec<u8>>>) -> Vec<u8> {
        let (stride, full) = ((look.w * 4) as usize, (self.area.w * 4) as usize);
        let mut out = Vec::with_capacity(now.len());
        for (row, line) in now.chunks_exact(stride).enumerate() {
            let at = ((look.y - self.area.y) as usize + row) * full + (look.x - self.area.x) as usize * 4;
            let was = &first[at..at + stride];
            let from = out.len();
            out.extend_from_slice(&self.snap[at..at + stride]);
            if line == was {
                continue;
            }
            for (i, ((o, n), f)) in out[from..].chunks_exact_mut(4).zip(line.chunks_exact(4)).zip(was.chunks_exact(4)).enumerate() {
                if !differ(n, f) {
                    continue;
                }
                o.copy_from_slice(n);
                if n[3] < 255 {
                    let w = wall.get_or_insert_with(|| wallpaper(self.monitor, self.area));
                    let keep = 255 - n[3] as u32;
                    for j in 0..3 {
                        let under = w.as_ref().map_or(60, |w| w[at + i * 4 + j]) as u32;
                        o[j] = (n[j] as u32 + under * keep / 255).min(255) as u8;
                    }
                }
            }
        }
        out
    }
}

/// Follows the area until dropped. `snap` is what the screen showed there before the panel.
pub fn follow(own: Window, monitor: Area, area: Area, snap: Vec<u8>, send: impl Fn(Patch) -> bool + Send + 'static) -> Option<Watcher> {
    // SAFETY: eventfd returns a new descriptor or -1.
    let wake = unsafe {
        let raw = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
        if raw < 0 {
            return None;
        }
        OwnedFd::from_raw_fd(raw)
    };
    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Area { x: 0, y: 0, w: 0, h: 0 }));
    let (flag, look, theirs) = (stop.clone(), seen.clone(), wake.try_clone().ok()?);
    std::thread::Builder::new().name("backdrop".into()).spawn(move || {
        if let Some(x) = X11::connect() {
            Watch { x: &x, own, monitor, area, snap, watched: Vec::new() }.run(&flag, theirs.as_raw_fd(), &look, send);
        }
    }).ok()?;
    Some(Watcher { stop, seen, wake })
}
