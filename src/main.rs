//! Snowy: a prompt at the top of the screen which carries out what you ask.
//!
//! Nothing runs in the background. The shortcut starts this program, which stays while there is a
//! conversation to follow up and then exits.

mod anim;
mod backdrop;
mod config;
mod engine;
mod field;
mod gfx;
mod grants;
mod hear;
mod input;
mod mcp;
mod mic;
mod paste;
mod phone;
mod policy;
mod quick;
mod remote;
mod setup;
mod shaders;
mod text;
mod tokens;
mod tools;
mod view;
mod voice;
mod x11;

use backdrop::{Area, Patch, Watcher};
use config::Config;
use engine::Engine;
use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextApi, ContextAttributesBuilder, GlProfile, NotCurrentGlContext, PossiblyCurrentContext, Version};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SwapInterval, WindowSurface};
use glutin_winit::{ApiPreference, DisplayBuilder, GlWindow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::ffi::CString;
use std::io::{BufRead, BufReader, Read, Write};
use std::num::NonZeroU32;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tools::{Ask, Tools};
use view::{Hit, Mic, View, WINDOW_H, WINDOW_W};
use voice::{Heard, Voice};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::x11::{EventLoopBuilderExtX11, WindowAttributesExtX11, WindowType};
use winit::window::{CursorIcon, Window, WindowAttributes, WindowId, WindowLevel};

/// How far beyond the window the screen is read, for the blur to draw from.
const BACKDROP_PAD: i32 = 64;
/// How long the engine is kept ready after a reply. A later follow-up starts it again.
const ENGINE_LINGER: Duration = Duration::from_secs(60);

/// A conversation larger than this, in tokens, is not carried on after a pause: every step reads all of it again.
const LARGE: u64 = 60_000;
/// How many requests and replies a fresh conversation is told about.
const RECENT: usize = 5;

#[derive(Debug)]
pub enum Cmd {
    Toggle,
    /// Starts hidden, for a call that is about to arrive.
    Idle,
    Remote(Remote),
    RemoteGone(u64),
    /// The remote device's button again. Answers whether there is a call.
    Press(mpsc::Sender<bool>),
    Request(String),
    Stop,
    /// The settings have changed.
    Reload,
    Quit,
    Status(mpsc::Sender<Value>),
    Step(String),
    Text(u64, String),
    Done { generation: u64, session: Option<String>, text: String, failed: bool },
    /// The engine has taken in a message.
    Taken(u64),
    /// A simple command is over, one way or the other.
    Quick(u64, quick::End),
    EngineExit(u64),
    /// Esc was pressed, in whichever window.
    Escape,
    Usage(f64),
    Ask(Ask),
    AskExpired,
    Backdrop(u64, Patch),
    /// Lets clicks through the panel, or stops that. Answers with its window and where its glass is.
    Aside(bool, mpsc::Sender<Option<(u32, Vec<Area>)>>),
    Heard(u64, Heard),
}

/// A call from another device, which stays open until the panel closes or the device leaves.
#[derive(Debug)]
pub struct Remote {
    id: u64,
    /// The socket its sound comes from.
    mic: String,
    out: mpsc::Sender<Value>,
    told: Value,
}

/// The tools of the request in progress, if there is one, for calls arriving on the socket.
type Current = Arc<Mutex<Option<Arc<Tools>>>>;

fn serve(listener: UnixListener, proxy: EventLoopProxy<Cmd>, token: String, current: Current) {
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let (proxy, token, current) = (proxy.clone(), token.clone(), current.clone());
            std::thread::spawn(move || {
                if let Some(answer) = handle(&conn, &proxy, &token, &current) {
                    let _ = writeln!(&conn, "{answer}");
                }
            });
        }
    });
}

fn handle(conn: &UnixStream, proxy: &EventLoopProxy<Cmd>, token: &str, current: &Current) -> Option<Value> {
    let mut line = String::new();
    BufReader::new(conn.take(8_000_000)).read_line(&mut line).ok()?;
    let m: Value = serde_json::from_str(&line).ok()?;
    if let Some(tool) = m["tool"].as_str() {
        let tools = current.lock().unwrap().clone();
        return Some(match tools {
            Some(t) if m["token"] == token => t.call(tool, &m["args"]),
            _ => json!({"content": [{"type": "text", "text": "No request is active."}], "isError": true}),
        });
    }
    let cmd = match m["do"].as_str()? {
        "toggle" => Cmd::Toggle,
        "ask" => Cmd::Request(m["text"].as_str()?.to_string()),
        "stop" => Cmd::Stop,
        "remote" => {
            take_call(conn, proxy, m["mic"].as_str()?);
            return None;
        }
        "press" => {
            let (tx, rx) = mpsc::channel();
            proxy.send_event(Cmd::Press(tx)).ok()?;
            return Some(json!({"ok": rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)}));
        }
        "reload" => Cmd::Reload,
        "quit" => Cmd::Quit,
        "status" => {
            let (tx, rx) = mpsc::channel();
            proxy.send_event(Cmd::Status(tx)).ok()?;
            return rx.recv_timeout(Duration::from_secs(5)).ok();
        }
        _ => return None,
    };
    proxy.send_event(cmd).ok()?;
    Some(json!({"ok": true}))
}

/// Passes on what happens during a call until one side ends it.
fn take_call(mut conn: &UnixStream, proxy: &EventLoopProxy<Cmd>, mic: &str) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::path::Path::new(mic);
    let ours = path.parent() == Some(&config::runtime_dir())
        && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(remote::PREFIX));
    let (out, rx) = mpsc::channel();
    let Ok(mut other) = conn.try_clone() else { return };
    if !ours || proxy.send_event(Cmd::Remote(Remote { id, mic: mic.into(), out, told: Value::Null })).is_err() {
        return;
    }
    let gone = proxy.clone();
    std::thread::spawn(move || {
        while matches!(other.read(&mut [0; 64]), Ok(1..)) {}
        let _ = gone.send_event(Cmd::RemoteGone(id));
    });
    for v in rx {
        if writeln!(conn, "{v}").is_err() {
            break;
        }
    }
    let _ = conn.shutdown(std::net::Shutdown::Both);
    let _ = std::fs::remove_file(path);
}

/// Sends a command to a running Snowy. None if there is none.
fn send(message: Value) -> Option<Value> {
    let mut s = UnixStream::connect(config::socket_path()).ok()?;
    writeln!(s, "{message}").ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok().or(Some(Value::Null))
}

fn setting(schema: &str, key: &str) -> String {
    let o = std::process::Command::new("gsettings").args(["get", schema, key]).output();
    o.map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase()).unwrap_or_default()
}

/// Whether the panel is dark, and whether it moves.
fn looks(cfg: &Config) -> (bool, bool) {
    let cinnamon = "org.cinnamon.desktop.interface";
    let dark = match cfg.appearance.as_str() {
        "dark" => true,
        "light" => false,
        _ => setting("org.gnome.desktop.interface", "color-scheme").contains("dark") || setting(cinnamon, "gtk-theme").contains("dark"),
    };
    let still = |schema| setting(schema, "enable-animations").contains("false");
    // Each desktop has its own switch, and the other one's means nothing there.
    let schema = if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("Cinnamon")) { cinnamon } else { "org.gnome.desktop.interface" };
    (dark, cfg.animations && !still(schema))
}

struct Gfx {
    window: Window,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    renderer: gfx::Renderer,
}

fn create_gfx(el: &ActiveEventLoop) -> Gfx {
    let attrs = WindowAttributes::default()
        .with_title("Snowy")
        .with_name("snowy", "snowy")
        .with_transparent(true)
        .with_decorations(false)
        .with_resizable(false)
        .with_visible(false)
        .with_active(false)
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_x11_window_type(vec![WindowType::Utility])
        .with_inner_size(LogicalSize::new(WINDOW_W, WINDOW_H));
    let template = ConfigTemplateBuilder::new().with_alpha_size(8).with_transparency(true);
    let (window, config) = DisplayBuilder::new()
        .with_preference(ApiPreference::PreferEgl)
        .with_window_attributes(Some(attrs))
        .build(el, template, |mut all| {
            let first = all.next().expect("no OpenGL configuration available");
            if first.supports_transparency() == Some(true) { return first; }
            all.find(|c| c.supports_transparency() == Some(true)).unwrap_or(first)
        })
        .expect("OpenGL setup");
    let window = window.expect("window");
    let raw = window.window_handle().ok().map(|h| h.as_raw());
    let display = config.display();
    let attrs = ContextAttributesBuilder::new()
        .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
        .with_profile(GlProfile::Core)
        .build(raw);
    let surface_attrs = window.build_surface_attributes(Default::default()).expect("surface");
    // SAFETY: the window outlives the surface, and both live in Gfx until the program ends.
    let (context, surface) = unsafe {
        let c = display.create_context(&config, &attrs).expect("OpenGL 3.3 context");
        (c, display.create_window_surface(&config, &surface_attrs).expect("window surface"))
    };
    let context = context.make_current(&surface).expect("make current");
    let _ = surface.set_swap_interval(&context, SwapInterval::Wait(NonZeroU32::MIN));
    // SAFETY: the context is current and the loader returns its own functions.
    let gl = unsafe {
        glow::Context::from_loader_function(|s| display.get_proc_address(&CString::new(s).unwrap()))
    };
    Gfx { window, surface, context, renderer: gfx::Renderer::new(gl) }
}

struct Quick {
    id: u64,
    text: String,
    spoken: bool,
}

struct App {
    proxy: EventLoopProxy<Cmd>,
    cfg: Config,
    engine: Engine,
    current: Current,
    first: Option<Cmd>,
    gfx: Option<Gfx>,
    x11: Option<x11::X11>,
    view: View,

    visible: bool,
    shown_at: Instant,
    last_frame: Instant,
    origin: (f32, f32),
    watcher: Option<Watcher>,
    /// Which backdrop the watcher's pictures belong to.
    backdrop: u64,
    area: Option<Area>,
    region: Vec<gfx::Rect>,

    previous_window: Option<u32>,
    /// Present only while listening. Dropping it closes the microphone.
    voice: Option<Voice>,
    /// Typed before speaking; what is heard goes after it.
    typed: String,
    focused: bool,
    /// When to check whether focus has really gone elsewhere.
    focus_check: Option<Instant>,
    /// Typing counts from here. None while the keys that opened the panel are still down.
    keys_from: Option<Instant>,
    /// The user turned the microphone off with its button.
    muted: bool,
    /// Present while the panel is open.
    escape: Option<input::EscapeWatch>,
    /// Whether anything was asked since the panel opened.
    asked: bool,
    /// The latest requests and replies, in short.
    recent: VecDeque<String>,
    request: String,
    /// The simple command being carried out, and what to do if the model is needed after all.
    quick: Option<Quick>,
    quick_count: u64,
    /// What was said while it was being carried out.
    next: VecDeque<(String, bool)>,
    /// Done without the model, which has yet to hear of it.
    unseen: VecDeque<String>,
    grants: Arc<Mutex<grants::Grants>>,
    aside: bool,
    remote: Option<Remote>,
    /// The desktop's own look, which calls from elsewhere do not use.
    dark: bool,
    mods: ModifiersState,
    pointer: (f32, f32),
    selecting: bool,
    clicked_at: Option<Instant>,
    escape_at: Option<Instant>,
    hide_at: Option<Instant>,
    used_at: Instant,
    /// Start the engine once the next frame is up, so that it does not hold the panel back.
    warm_up: bool,
    trace: Option<Instant>,
}

impl App {
    fn window_id(&self) -> Option<u32> {
        match self.gfx.as_ref()?.window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(h) => Some(h.window as u32),
            RawWindowHandle::Xcb(h) => Some(h.window.get()),
            _ => None,
        }
    }

    fn redraw(&self) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    // --- showing and hiding ---

    /// The panel is closing, and with it what was allowed for this chain of requests.
    fn end_chain(&mut self) {
        self.view.closing = true;
        self.view.open = false;
        self.escape = None;
        self.asked = false;
        self.stop_listening();
        self.end_call("done", "");
        self.close_grants();
    }

    fn close_grants(&mut self) {
        self.grants.lock().unwrap().end(Instant::now(), Duration::from_secs(self.cfg.input_minutes * 60));
    }

    /// Puts the window on screen, without taking the keyboard.
    fn appear(&mut self, el: &ActiveEventLoop) {
        self.grants.lock().unwrap().begin(Instant::now());
        self.hide_at = None;
        self.view.closing = false;
        if self.visible {
            self.redraw();
            return;
        }
        let Some(own) = self.window_id() else { return };
        let (Some(g), Some(x)) = (self.gfx.as_mut(), self.x11.as_ref()) else { return };
        let at = x.pointer().unwrap_or((0, 0));
        let monitors: Vec<_> = el.available_monitors().collect();
        let holds = |m: &&winit::monitor::MonitorHandle| {
            let (p, s) = (m.position(), m.size());
            at.0 >= p.x && at.1 >= p.y && at.0 < p.x + s.width as i32 && at.1 < p.y + s.height as i32
        };
        let Some(m) = monitors.iter().find(holds).or(monitors.first()) else { return };
        let (mp, ms, scale) = (m.position(), m.size(), m.scale_factor());
        let monitor = Area { x: mp.x, y: mp.y, w: ms.width as i32, h: ms.height as i32 };
        let (w, h) = ((WINDOW_W as f64 * scale).round() as i32, (WINDOW_H as f64 * scale).round() as i32);
        // Below a desktop panel along the top edge, where there is one.
        let work = x.work_area();
        let top = if work.1 > monitor.y && work.1 < monitor.y + 200 { work.1 } else { monitor.y };
        let (wx, wy) = (monitor.x + (monitor.w - w) / 2, top);

        // Read while hidden, so the snapshot holds only what is behind the panel.
        let pad = (BACKDROP_PAD as f64 * scale) as i32;
        let (x0, y0) = ((wx - pad).max(monitor.x), (wy - pad).max(monitor.y));
        let (x1, y1) = ((wx + w + pad).min(monitor.x + monitor.w), (wy + h + pad).min(monitor.y + monitor.h));
        let area = Area { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
        self.backdrop += 1;
        if let Some(px) = x.capture(x0 as i16, y0 as i16, area.w as u16, area.h as u16) {
            g.renderer.set_backdrop(&px, area.w, area.h);
            let (proxy, n) = (self.proxy.clone(), self.backdrop);
            let send = move |p| proxy.send_event(Cmd::Backdrop(n, p)).is_ok();
            self.watcher = backdrop::follow(own, monitor, area, px.to_vec(), send);
        } else {
            g.renderer.set_backdrop(&[58, 62, 74, 255].repeat(64), 8, 8);
        }
        self.area = Some(area);
        self.origin = ((wx - x0) as f32, (wy - y0) as f32);
        g.window.set_outer_position(PhysicalPosition::new(wx, wy));
        if g.window.inner_size() != PhysicalSize::new(w as u32, h as u32) {
            let _ = g.window.request_inner_size(LogicalSize::new(WINDOW_W, WINDOW_H));
        }
        g.window.set_visible(true);
        g.window.set_window_level(WindowLevel::AlwaysOnTop);
        g.window.set_outer_position(PhysicalPosition::new(wx, wy));
        self.visible = true;
        self.region.clear();
        self.last_frame = Instant::now();
        self.redraw();
    }

    /// Keeps track of the window in use, which is never one that has been closed or put away.
    fn remember_window(&mut self) {
        let own = self.window_id();
        let Some(x) = &self.x11 else { return };
        if let Some(w) = x.active_window().filter(|w| Some(*w) != own && x.usable(*w)) {
            self.previous_window = Some(w);
        } else if self.previous_window.is_none_or(|w| !x.usable(w)) {
            self.previous_window = x.apps().into_iter().find(|a| !a.minimized && a.here).map(|a| a.id);
        }
    }

    fn expand(&mut self, el: &ActiveEventLoop) {
        self.remember_window();
        self.view.expanded = true;
        self.view.open = true;
        if self.escape.is_none() {
            let proxy = self.proxy.clone();
            self.escape = input::EscapeWatch::start(move || drop(proxy.send_event(Cmd::Escape)));
        }
        self.view.typed();
        self.shown_at = Instant::now();
        self.appear(el);
        if let (Some(g), Some(id), Some(x)) = (&self.gfx, self.window_id(), &self.x11) {
            g.window.set_ime_allowed(true);
            x.set_takes_keyboard(id, true);
            g.window.focus_window();
            x.activate(id);
        }
    }

    /// Closes the panel. Progress, or an approval, stays on screen until it is over.
    fn collapse(&mut self, give_back_focus: bool) {
        self.view.open = false;
        self.escape = None;
        self.stop_listening();
        self.close_prompt(give_back_focus);
    }

    /// Makes the panel small again. It stays open if it was called.
    fn close_prompt(&mut self, give_back_focus: bool) {
        self.focus_check = None;
        self.view.expanded = false;
        self.view.note.clear();
        if let (Some(id), Some(x)) = (self.window_id(), &self.x11) {
            x.set_takes_keyboard(id, false);
        }
        if give_back_focus {
            self.give_back_focus();
        }
        if !self.view.working && self.view.ask.is_none() && !self.view.open {
            self.end_chain();
        }
        self.redraw();
    }

    fn give_back_focus(&mut self) {
        let own = self.window_id();
        if self.x11.as_ref().is_some_and(|x| x.active_window().is_none_or(|w| Some(w) == own)) {
            self.remember_window();
            if let (Some(x), Some(w)) = (&self.x11, self.previous_window) {
                x.activate_window(w);
            }
        }
    }

    fn finish_hiding(&mut self) {
        self.visible = false;
        if self.view.remote && self.remote.is_none() {
            self.set_remote(false);
        }
        self.watcher = None;
        self.backdrop += 1;
        self.view.finished_hiding();
        if let Some(g) = self.gfx.as_mut() {
            g.window.set_visible(false);
            g.renderer.release_backdrop();
        }
        // SAFETY: malloc_trim has no preconditions.
        unsafe {
            libc::malloc_trim(0);
        }
    }

    /// Switches between this computer's microphone and look, and those for calls from elsewhere.
    fn set_remote(&mut self, remote: bool) {
        self.view.remote = remote;
        self.view.dark = self.dark && !remote;
        let can_hear = (remote || self.cfg.voice) && config::has_speech();
        self.view.mic = if can_hear { Mic::Off } else { Mic::None };
    }

    fn end_call(&mut self, how: &str, why: &str) -> bool {
        self.tell_remote();
        let Some(r) = self.remote.take() else { return false };
        let _ = r.out.send(json!({"end": how, "why": why}));
        self.stop_listening();
        true
    }

    fn answer_call(&mut self, el: &ActiveEventLoop, r: Remote) {
        self.end_call("replaced", "Another call was started.");
        self.stop_listening();
        self.set_remote(true);
        self.remote = Some(r);
        if !self.view.working {
            // What was said here before is not for the caller.
            self.view.set_reply("", false);
        }
        self.open_afresh(el);
    }

    fn remote_gone(&mut self, id: u64) {
        if self.remote.as_ref().is_none_or(|r| r.id != id) {
            return;
        }
        self.remote = None;
        // Work goes on, but nobody is there to say more, and this computer's microphone stays closed.
        self.view.open = false;
        self.escape = None;
        if self.view.expanded {
            self.collapse(true);
        } else {
            self.stop_listening();
            self.hide_soon();
        }
        self.redraw();
    }

    /// Takes over changed settings. The microphone and what is being worked on now keep the old ones.
    fn reload(&mut self) {
        self.cfg = Config::load();
        let (dark, animate) = looks(&self.cfg);
        self.dark = dark;
        self.view.animate = animate;
        self.view.dark = dark && !self.view.remote;
        if self.voice.is_none() {
            self.set_remote(self.view.remote);
        }
        if !self.view.working {
            self.engine.stop();
        }
        self.redraw();
    }

    /// Lets the remote device know how things stand, when that has changed.
    fn tell_remote(&mut self) {
        let Some(r) = &mut self.remote else { return };
        let v = &self.view;
        let state = match () {
            _ if v.ask.is_some() => "asking",
            _ if v.working => "working",
            _ if v.expanded || v.open && v.reply.is_empty() => "listening",
            _ => "reply",
        };
        let now = json!({
            "state": state,
            "listening": matches!(v.mic, Mic::On | Mic::Opening),
            "heard": if v.expanded { &v.field.text } else { &v.heard },
            "step": if v.working { v.step.as_str() } else { "" },
            "reply": v.reply, "failed": v.failed, "waiting": v.waiting,
            "ask": v.ask.as_ref().map(|a| json!({"title": a.title, "detail": a.detail, "reason": a.reason})),
        });
        if now != r.told {
            let _ = r.out.send(now.clone());
            r.told = now;
        }
    }

    fn toggle(&mut self, el: &ActiveEventLoop) {
        if self.end_call("local", "Snowy was opened at the computer.") || self.view.remote {
            self.set_remote(false);
            self.open_afresh(el);
        } else {
            self.press(el);
        }
    }

    /// Opens for a different place than before, so what was allowed there does not carry over.
    fn open_afresh(&mut self, el: &ActiveEventLoop) {
        if !self.view.working {
            self.close_grants();
        }
        self.view.expanded = false;
        self.press(el);
    }

    fn press(&mut self, el: &ActiveEventLoop) {
        let shown = self.visible && !self.view.closing;
        if self.voice.is_some() && shown && !(self.view.field.text.is_empty() && self.view.heard.is_empty()) {
            self.finish_listening();
            return;
        }
        // A caller's button closes the call when there is nothing to send.
        if self.remote.is_some() && self.voice.is_some() && shown && self.asked && !self.view.working {
            self.collapse(true);
            return;
        }
        if self.view.expanded && shown {
            // Holding the shortcut repeats it.
            if self.keys_from.is_some() {
                self.collapse(true);
            }
            return;
        }
        self.lighten();
        if !self.view.working {
            self.warm_up = true;
            self.used_at = Instant::now();
        }
        self.keys_from = None;
        self.muted = false;
        self.view.field.clear();
        self.expand(el);
        self.listen();
    }

    /// Whether a key press is typing, not what is left of the shortcut that opened the panel.
    fn typing(&self) -> bool {
        self.keys_from.is_some_and(|t| Instant::now() >= t)
    }

    // --- listening ---

    /// Listens until the panel closes, the user types, or the microphone is turned off.
    fn listen(&mut self) {
        if self.view.mic == Mic::None || self.muted || !self.view.open || (self.view.remote && self.remote.is_none()) {
            return;
        }
        self.typed.clear();
        if self.view.expanded && !self.view.field.text.is_empty() {
            self.typed = format!("{} ", self.view.field.text.trim_end());
        }
        if self.voice.is_none() {
            match Voice::start(&self.proxy, self.remote.as_ref().map(|r| r.mic.as_str())) {
                Ok(v) => self.voice = Some(v),
                Err(e) => {
                    self.view.note = e;
                    return;
                }
            }
            self.view.note.clear();
        }
        if self.view.mic != Mic::On {
            self.view.set_mic(Mic::Opening);
        }
        self.redraw();
    }

    fn stop_listening(&mut self) {
        self.voice = None;
        self.view.away = false;
        self.view.heard.clear();
        if self.view.mic != Mic::None {
            self.view.set_mic(Mic::Off);
        }
    }

    fn finish_listening(&mut self) {
        if let Some(v) = &mut self.voice {
            v.finish();
        }
    }

    /// After a pause, leaves a conversation that has grown large. The next one is told what was said last.
    fn lighten(&mut self) {
        if !self.view.working && self.engine.context() > LARGE && self.used_at.elapsed() >= ENGINE_LINGER {
            self.engine.forget();
        }
    }

    /// Gets the engine ready while the request is still being said or typed.
    fn warm(&mut self) {
        self.lighten();
        if !self.engine.is_running() && self.engine.start(&self.cfg).is_ok() {
            self.used_at = Instant::now();
        }
    }

    fn heard(&mut self, el: &ActiveEventLoop, id: u64, h: Heard) {
        if self.voice.as_ref().is_none_or(|v| v.id != id) {
            return;
        }
        match h {
            Heard::Ready => {
                self.view.set_mic(Mic::On);
                if std::mem::take(&mut self.view.away) {
                    self.view.note.clear();
                }
            }
            Heard::Level(l) => {
                if !self.view.loudness(l) {
                    return;
                }
            }
            Heard::Text(t) => {
                self.warm();
                if self.view.expanded {
                    self.view.field.set(&format!("{}{t}", self.typed));
                } else {
                    self.view.heard = t;
                    self.appear(el);
                }
            }
            Heard::Final(t) => {
                let more = !self.view.expanded;
                let t = if more { t } else { format!("{}{t}", self.typed) };
                self.view.heard.clear();
                self.view.field.clear();
                self.typed.clear();
                self.said(el, t, more && self.asked);
            }
            Heard::Nothing => self.view.heard.clear(),
            Heard::Waiting(why) => {
                self.view.heard.clear();
                self.view.set_mic(Mic::Opening);
                self.view.away = true;
                self.view.note = format!("{why} Listening goes on when it is back.");
            }
            Heard::Failed(why) => {
                self.end_call("failed", &why);
                self.stop_listening();
                self.view.note = why.clone();
                if !self.view.expanded && !self.view.working {
                    self.view.set_reply(&why, true);
                }
            }
        }
        self.redraw();
    }

    /// Something was said, and is over.
    fn said(&mut self, el: &ActiveEventLoop, t: String, follow_up: bool) {
        if voice::means_close(&t) {
            // With a question still open, closing is also a no.
            if self.view.ask.is_some() {
                self.stop();
                self.view.set_reply("", false);
            }
            self.collapse(true);
        } else if let (Some(ask), Some(yes)) = (&self.view.ask, voice::answer(&t)) {
            // Speech may refuse anything, but allow only a permission: a television could say "yes" too.
            if !yes || ask.plain && self.view.armed() {
                self.answer(yes);
            }
        } else if voice::means_stop(&t) {
            if self.view.working {
                self.stop();
            } else {
                self.view.set_reply("", false);
            }
        } else if !(follow_up && voice::is_remark(&t) && !self.view.reply.ends_with('?')) {
            self.request(el, if follow_up { format!("[Follow-up] {t}") } else { t }, true);
        }
    }

    /// Leaves a reply up for as long as it takes to read.
    fn hide_soon(&mut self) {
        if !self.view.expanded && !self.view.working {
            let reading = Duration::from_millis(3500 + self.view.reply.len() as u64 * 45).min(Duration::from_secs(25));
            self.hide_at = Some(self.used_at.max(Instant::now() - Duration::from_secs(3)) + reading);
        }
    }

    // --- requests ---

    fn request(&mut self, el: &ActiveEventLoop, text: String, spoken: bool) {
        if text.trim().is_empty() {
            return;
        }
        if !self.view.working && tokens::asked_for(&text) {
            // The panel knows this itself, and asking the model would use more of them.
            self.appear(el);
            self.close_prompt(true);
            self.finish(&tokens::summary(), false);
        } else if self.quick.is_some() {
            // Over in a moment, unless it is waiting for permission.
            self.next.push_back((text, spoken));
            self.view.waiting = self.next.len();
            self.close_prompt(true);
        } else if self.view.working {
            // Reaches the task between two of its steps.
            let message = format!("{}{}", if spoken { "[Spoken] " } else { "" }, text.trim());
            match self.engine.ask(&self.cfg, &message) {
                Ok(()) => {
                    self.view.waiting = self.engine.waiting;
                    if let Some(t) = &*self.current.lock().unwrap() {
                        t.nudge();
                    }
                }
                Err(e) => self.view.note = e,
            }
            self.close_prompt(true);
        } else {
            self.begin(el, text.trim(), spoken);
        }
        self.listen();
    }

    fn begin(&mut self, el: &ActiveEventLoop, text: &str, spoken: bool) {
        self.asked = true;
        self.lighten();
        self.remember_window();
        let tools = Arc::new(Tools::new(self.cfg.clone(), self.proxy.clone(), self.previous_window, self.grants.clone()));
        *self.current.lock().unwrap() = Some(tools.clone());
        let alone = self.recent.is_empty() && !self.engine.has_session();
        let simple = if self.cfg.instant_commands { quick::parse(text, alone) } else { None };
        self.view.working = true;
        self.view.set_reply("", false);
        self.view.step = simple.as_ref().map_or("Thinking".into(), |a| quick::label(&a[0]));
        self.view.note.clear();
        self.close_prompt(true);
        self.appear(el);
        self.request = text.chars().take(300).collect();
        let Some(acts) = simple else { return self.think(text, spoken, "") };
        self.quick_count += 1;
        let (id, used, proxy) = (self.quick_count, self.previous_window, self.proxy.clone());
        self.quick = Some(Quick { id, text: text.into(), spoken });
        std::thread::spawn(move || {
            let _ = proxy.send_event(Cmd::Quick(id, quick::run(&acts, &tools, used)));
        });
    }

    fn quick_over(&mut self, el: &ActiveEventLoop, id: u64, end: quick::End) {
        let Some(q) = self.quick.take_if(|q| q.id == id) else { return };
        match end {
            quick::End::Done(said) => {
                let row = format!("User: {}\nYou: {said}", self.request);
                self.recent.push_back(row.clone());
                self.recent.drain(..self.recent.len().saturating_sub(RECENT));
                if self.engine.has_session() {
                    self.unseen.push_back(row);
                    self.unseen.drain(..self.unseen.len().saturating_sub(RECENT * 2));
                }
                self.finish(&said, false);
            }
            quick::End::Think(note) => {
                self.view.step = "Thinking".into();
                self.remember_window();
                self.think(&q.text, q.spoken, &note);
                self.redraw();
            }
        }
        for (text, spoken) in std::mem::take(&mut self.next) {
            self.request(el, text, spoken);
        }
    }

    /// Hands a request to the model. `note` says what has been tried already.
    fn think(&mut self, text: &str, spoken: bool, note: &str) {
        let windows = self.x11.as_ref().map_or(String::new(), |x| {
            let open = x.apps();
            let used = open.iter().find(|a| Some(a.id) == self.previous_window);
            let used = used.map_or("none".into(), |a| format!("{} ({}), {:#x}", a.title.chars().take(120).collect::<String>(), a.class, a.id));
            format!("[Open windows, frontmost first:\n{}]\n[Window in use: {used}]", tools::window_list(x, &open))
        });
        let before = if self.engine.has_session() || self.recent.is_empty() {
            String::new()
        } else {
            format!("[Earlier in this conversation:\n{}]\n", self.recent.make_contiguous().join("\n"))
        };
        let since = if self.engine.has_session() && !self.unseen.is_empty() {
            format!("[Done since your last reply, by shortcut:\n{}]\n", self.unseen.make_contiguous().join("\n"))
        } else {
            String::new()
        };
        self.unseen.clear();
        let note = if note.is_empty() { String::new() } else { format!("[For this request: {note}]\n") };
        let message = format!(
            "{before}{since}{windows}\n{note}{}{}{text}",
            if self.view.remote { "[From phone] " } else { "" },
            if spoken { "[Spoken] " } else { "" }
        );
        if let Err(e) = self.engine.ask(&self.cfg, &message) {
            self.finish(&e, true);
        }
    }

    fn end_tools(&mut self) {
        if let Some(t) = self.current.lock().unwrap().take() {
            std::thread::spawn(move || t.stop());
        }
        self.view.ask = None; // dropping it answers no
    }

    fn stop(&mut self) {
        if self.view.working {
            self.next.clear();
            // Without the model there is nothing of it to stop, and it stays ready.
            if self.quick.take().is_none() {
                self.engine.stop();
            }
            self.finish("Stopped. Steps already finished were not undone.", false);
        }
    }

    fn finish(&mut self, text: &str, failed: bool) {
        self.end_tools();
        self.view.working = false;
        self.view.waiting = 0;
        self.view.set_reply(text, failed);
        self.used_at = Instant::now();
        if !self.view.expanded {
            let reading = Duration::from_millis(6000 + text.len() as u64 * 45).min(Duration::from_secs(60));
            self.hide_at = Some(Instant::now() + reading);
        }
        self.redraw();
    }

    fn answer(&mut self, yes: bool) {
        let Some(a) = self.view.ask.take() else { return };
        let _ = a.answer.send(yes);
        self.view.step = if yes { "Continuing" } else { "Not allowed" }.into();
        if !self.view.expanded {
            self.give_back_focus();
        }
        self.redraw();
    }

    // --- drawing ---

    fn frame(&mut self) {
        let now = Instant::now();
        // After a pause the first step is one frame, not the whole pause.
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(1.0 / 30.0);
        self.last_frame = now;
        if !self.visible {
            return;
        }
        let Some(g) = self.gfx.as_mut() else { return };
        let (size, scale) = (g.window.inner_size(), g.window.scale_factor() as f32);
        self.view.step_time(dt);
        g.renderer.begin(size.width, size.height, scale);
        self.view.draw(&mut g.renderer, self.origin);
        if g.surface.swap_buffers(&g.context).is_err() {
            eprintln!("snowy: could not present a frame");
        }
        if let Some(t) = self.trace.take() {
            mark(Some(t), "first frame");
        }
        if std::mem::take(&mut self.warm_up) && !self.view.working {
            if let Err(e) = self.engine.start(&self.cfg) {
                self.view.set_reply(&e, true);
                self.redraw();
            }
        }
        if self.view.gone() {
            self.finish_hiding();
            return;
        }
        let solid = if self.view.closing || self.aside { Vec::new() } else { self.view.solid() };
        if solid != self.region {
            if let (Some(id), Some(x)) = (self.window_id(), &self.x11) {
                let rects: Vec<_> = solid
                    .iter()
                    .map(|r| ((r.x * scale) as i16, (r.y * scale) as i16, (r.w * scale) as u16, (r.h * scale) as u16))
                    .collect();
                x.set_input_region(id, &rects);
            }
            // The rim bends in light from a little way outside, and the blur reaches further.
            if let (Some(w), Some(a), false) = (&self.watcher, self.area, solid.is_empty()) {
                let edge = |f: fn(&gfx::Rect) -> f32, pick: fn(f32, f32) -> f32| solid.iter().map(f).reduce(pick).unwrap_or(0.0) * scale;
                let (l, t) = (edge(|r| r.x, f32::min) as i32, edge(|r| r.y, f32::min) as i32);
                let (r, b) = (edge(|r| r.x + r.w, f32::max) as i32, edge(|r| r.y + r.h, f32::max) as i32);
                let pad = (48.0 * scale) as i32;
                let (ox, oy) = (a.x + self.origin.0 as i32, a.y + self.origin.1 as i32);
                w.look_at(Area { x: ox + l - pad, y: oy + t - pad, w: r - l + 2 * pad, h: b - t + 2 * pad });
            }
            self.region = solid;
        }
        if self.view.moving() {
            self.redraw();
        }
    }

    // --- input ---

    fn key(&mut self, el: &ActiveEventLoop, key: &Key, text: Option<&str>) {
        if self.view.ask.is_none() && !self.typing() {
            return;
        }
        let (ctrl, shift) = (self.mods.control_key(), self.mods.shift_key());
        let escape_before = self.escape_at.take();
        if self.view.ask.is_some() {
            // Return and Esc both choose the safe answer.
            if matches!(key, Key::Named(NamedKey::Escape | NamedKey::Enter)) {
                self.answer(false);
            }
            return;
        }
        if !self.view.expanded {
            return;
        }
        if self.voice.is_some() {
            match key {
                Key::Named(NamedKey::Enter) => return self.finish_listening(),
                Key::Named(NamedKey::Escape) => {
                    self.view.field.clear();
                    return if self.view.working { self.close_prompt(true) } else { self.collapse(true) };
                }
                Key::Named(NamedKey::Backspace | NamedKey::Delete | NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::Home | NamedKey::End) => {
                    self.stop_listening();
                }
                // Typing means the rest will be typed. Other keys and shortcuts leave the voice alone.
                Key::Character(_) | Key::Named(NamedKey::Space) if !self.mods.super_key() && !self.mods.alt_key() => self.stop_listening(),
                _ => return,
            }
        }
        let f = &mut self.view.field;
        match key {
            Key::Named(NamedKey::Escape) => {
                if self.view.working {
                    if escape_before.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
                        self.stop();
                    } else {
                        self.escape_at = Some(Instant::now());
                        self.view.note = "Press Esc again to stop".into();
                    }
                } else if !f.text.is_empty() {
                    f.clear();
                    self.listen();
                } else {
                    self.collapse(true);
                }
            }
            Key::Named(NamedKey::Enter) if shift => f.insert("\n"),
            Key::Named(NamedKey::Enter) => {
                let t = std::mem::take(&mut f.text);
                f.clear();
                self.request(el, t, false);
            }
            Key::Named(NamedKey::Backspace) => f.backspace(ctrl),
            Key::Named(NamedKey::Delete) => f.delete(ctrl),
            Key::Named(NamedKey::ArrowLeft) => f.move_left(ctrl, shift),
            Key::Named(NamedKey::ArrowRight) => f.move_right(ctrl, shift),
            Key::Named(n @ (NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::Home | NamedKey::End)) => {
                if let Some(l) = self.view.entry_layout() {
                    let f = &mut self.view.field;
                    match n {
                        NamedKey::Home => f.move_home(&l, ctrl, shift),
                        NamedKey::End => f.move_end(&l, ctrl, shift),
                        _ => {
                            f.move_vertical(&l, *n == NamedKey::ArrowDown, shift);
                        }
                    }
                }
            }
            Key::Character(c) if ctrl => match c.to_lowercase().as_str() {
                "a" => f.select_all(),
                "z" if shift => {
                    f.redo();
                }
                "z" => {
                    f.undo();
                }
                "v" => {
                    if let Ok(t) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                        f.paste(&t, true);
                    }
                }
                k @ ("c" | "x") => {
                    // With nothing selected, copying takes the reply.
                    let t = f.selected_text().unwrap_or(&self.view.reply).to_string();
                    if !t.is_empty() {
                        copy(t);
                    }
                    if k == "x" && f.selection().is_some() {
                        f.backspace(false);
                    }
                }
                _ => {}
            },
            _ => {
                if let Some(t) = text.filter(|t| !ctrl && !self.mods.super_key() && !t.chars().any(char::is_control)) {
                    f.insert(t);
                    self.warm();
                }
            }
        }
        self.view.typed();
        self.redraw();
    }

    fn click(&mut self, el: &ActiveEventLoop) {
        let double = self.clicked_at.replace(Instant::now()).is_some_and(|t| t.elapsed() < Duration::from_millis(350));
        match self.view.hit(self.pointer.0, self.pointer.1) {
            Hit::Stop => self.stop(),
            Hit::Close => self.collapse(true),
            Hit::Mic if self.view.listening() && self.view.field.text.is_empty() => {
                self.muted = true;
                self.stop_listening();
            }
            Hit::Mic if self.view.listening() => self.finish_listening(),
            Hit::Mic => {
                self.muted = false;
                self.listen();
            }
            Hit::Entry if self.view.expanded && !self.focused => self.expand(el),
            Hit::Deny => self.answer(false),
            Hit::Allow if self.view.armed() => self.answer(true),
            Hit::Entry if self.view.expanded => {
                self.view.click_entry(self.pointer.0, self.pointer.1, self.mods.shift_key(), double);
                self.selecting = !double;
            }
            Hit::Entry => self.expand(el),
            _ => {}
        }
        self.redraw();
    }

    fn deadline(&self) -> Option<Instant> {
        let quiet = !self.view.working && self.view.field.text.is_empty();
        let forget = Duration::from_secs(self.cfg.forget_after_minutes * 60);
        [
            if self.visible { self.view.next_change() } else { None },
            self.hide_at,
            self.focus_check,
            // Letting go of a key held since before the panel had focus is not reported.
            (self.view.expanded && self.keys_from.is_none()).then(|| Instant::now() + Duration::from_millis(25)),
            (quiet && self.engine.is_running()).then(|| self.used_at + ENGINE_LINGER),
            (quiet && !self.visible).then(|| self.used_at + forget),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

/// Holds the clipboard for as long as another program might ask for it.
fn copy(text: String) {
    std::thread::spawn(move || {
        use arboard::SetExtLinux;
        if let Ok(mut c) = arboard::Clipboard::new() {
            let _ = c.set().wait_until(Instant::now() + Duration::from_secs(600)).text(text);
        }
    });
}

impl ApplicationHandler<Cmd> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        self.gfx = Some(create_gfx(el));
        mark(self.trace, "graphics ready");
        self.x11 = x11::X11::connect();
        if let (Some(id), Some(x)) = (self.window_id(), &self.x11) {
            x.set_panel_hints(id);
            x.set_takes_keyboard(id, false);
        }
        if let Some(c) = self.first.take() {
            self.user_event(el, c);
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, cmd: Cmd) {
        match cmd {
            Cmd::Toggle => self.toggle(el),
            Cmd::Idle => {}
            Cmd::Remote(r) => self.answer_call(el, r),
            Cmd::RemoteGone(id) => self.remote_gone(id),
            Cmd::Press(tx) => {
                let _ = tx.send(self.remote.is_some());
                if self.remote.is_some() {
                    self.press(el);
                }
            }
            Cmd::Request(t) => self.request(el, t, false),
            Cmd::Stop => self.stop(),
            Cmd::Escape => {
                // The prompt sees its own keys. In a terminal, or anything filling the screen, Esc has a meaning of
                // its own, and while Snowy works it may be meant for what is being worked on.
                let meant = !self.view.working && self.x11.as_ref().is_some_and(|x| {
                    x.active_window().and_then(|w| x.app(w)).is_none_or(|a| !a.fullscreen && !policy::is_terminal(&a.class))
                });
                if self.view.open && !self.focused && meant {
                    self.collapse(true);
                }
            }
            Cmd::Taken(n) => {
                if n == self.engine.generation {
                    self.engine.waiting = self.engine.waiting.saturating_sub(1);
                    self.view.waiting = self.engine.waiting;
                    self.redraw();
                }
            }
            Cmd::Quick(id, end) => self.quick_over(el, id, end),
            Cmd::Reload => self.reload(),
            Cmd::Quit => el.exit(),
            Cmd::Status(tx) => {
                let v = &self.view;
                let _ = tx.send(json!({"remote": self.remote.is_some(), "light": !v.dark, "listening": self.voice.is_some(), "open": v.open, "entry": v.field.text, "heard": v.heard, "mic": format!("{:?}", v.mic), "waiting": v.waiting, "expanded": v.expanded, "note": v.note, "working": v.working, "asking": v.ask.as_ref().map(|a| [&a.title, &a.detail, &a.reason]),
                                       "conversation": self.engine.context(), "step": v.step, "reply": v.reply, "failed": v.failed}));
            }
            Cmd::Step(s) => {
                if self.view.working {
                    self.view.step = s;
                    self.redraw();
                }
            }
            Cmd::Text(n, s) => {
                if n == self.engine.generation && self.view.working && self.view.ask.is_none() && !"IGNORE.".starts_with(s.trim()) {
                    self.view.step = s.split_whitespace().collect::<Vec<_>>().join(" ");
                    self.redraw();
                }
            }
            Cmd::Done { generation, session, text, failed } => {
                if generation == self.engine.generation {
                    if let Some(s) = session {
                        self.engine.set_session(&s);
                    }
                    // Something said at the last moment starts another turn by itself.
                    if self.view.working && (failed || self.engine.waiting == 0) {
                        // Speech that was not meant for Snowy.
                        let ignored = text.trim().trim_end_matches('.') == "IGNORE";
                        if !ignored {
                            self.recent.push_back(format!("User: {}\nYou: {}", self.request, text.chars().take(400).collect::<String>()));
                            self.recent.drain(..self.recent.len().saturating_sub(RECENT));
                        }
                        self.finish(if ignored { "" } else { &text }, failed);
                    }
                }
            }
            Cmd::EngineExit(n) => {
                if n == self.engine.generation && self.view.working && self.quick.is_none() {
                    let log = std::fs::read_to_string(config::state_dir().join("engine.log")).unwrap_or_default();
                    let last: String = log.trim().lines().last().unwrap_or("").chars().take(200).collect();
                    self.engine.forget();
                    self.finish(&format!("The engine stopped unexpectedly. {last}"), true);
                }
            }
            Cmd::Usage(u) => {
                if u >= 0.7 {
                    self.view.note = format!("{:.0}% of your Claude plan limit used", u * 100.0);
                }
            }
            Cmd::Ask(a) => {
                if self.view.working {
                    self.aside = false;
                    if !self.view.expanded {
                        self.remember_window();
                    }
                    self.view.show_ask(a);
                    self.appear(el);
                }
            }
            Cmd::AskExpired => {
                if self.view.ask.take().is_some() {
                    self.redraw();
                }
            }
            Cmd::Heard(id, h) => self.heard(el, id, h),
            Cmd::Aside(on, answer) => {
                // An approval must stay the user's to click.
                if on && self.view.ask.is_some() {
                    let _ = answer.send(None);
                    return;
                }
                let (Some(g), Some(id), Some(x)) = (&self.gfx, self.window_id(), &self.x11) else { return };
                let (at, s) = (g.window.outer_position().unwrap_or_default(), g.window.scale_factor() as f32);
                // All of the window, since glass that is fading out may be anywhere in it.
                let whole = Area { x: at.x, y: at.y, w: (WINDOW_W as f32 * s) as i32, h: (WINDOW_H as f32 * s) as i32 };
                let glass = if self.visible { vec![whole] } else { Vec::new() };
                if self.aside != on {
                    self.aside = on;
                    if on {
                        x.set_input_region(id, &[]);
                    }
                    self.region.clear();
                    self.redraw();
                }
                let _ = answer.send(Some((id, glass)));
            }
            Cmd::Backdrop(n, p) => {
                if let (true, Some(g), Some(a)) = (n == self.backdrop, self.gfx.as_mut(), self.area) {
                    g.renderer.patch_backdrop(&p.pixels, p.area.x - a.x, p.area.y - a.y, p.area.w, p.area.h);
                    self.redraw();
                }
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => self.collapse(false),
            WindowEvent::RedrawRequested => self.frame(),
            WindowEvent::Resized(s) => {
                if let (Some(g), Some(w), Some(h)) = (&self.gfx, NonZeroU32::new(s.width), NonZeroU32::new(s.height)) {
                    g.surface.resize(&g.context, w, h);
                    g.window.request_redraw();
                }
            }
            WindowEvent::Focused(false) => {
                // Any desktop shortcut takes focus for a moment, and so can mapping the window.
                self.focused = false;
                let settled = self.shown_at + Duration::from_millis(250);
                self.focus_check = Some(settled.max(Instant::now() + Duration::from_millis(90)));
            }
            WindowEvent::Focused(true) => {
                self.focused = true;
                self.focus_check = None;
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            // Synthetic presses are keys that were already down when the panel got focus.
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if event.state == ElementState::Pressed => {
                self.key(el, &event.logical_key, event.text.as_deref());
            }
            WindowEvent::Ime(ime) => {
                match ime {
                    Ime::Commit(s) if self.typing() => {
                        self.stop_listening();
                        self.view.field.preedit.clear();
                        self.view.field.insert(&s);
                    }
                    Ime::Preedit(s, _) => self.view.field.preedit = s,
                    _ => {}
                }
                self.view.typed();
                if let Some(g) = &self.gfx {
                    let (c, s) = (self.view.caret_area(), g.window.scale_factor() as f32);
                    g.window.set_ime_cursor_area(
                        PhysicalPosition::new(c.x * s, c.y * s),
                        PhysicalSize::new(c.w * s, c.h * s),
                    );
                }
                self.redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let Some(g) = &self.gfx else { return };
                let s = g.window.scale_factor();
                self.pointer = ((position.x / s) as f32, (position.y / s) as f32);
                if self.selecting {
                    self.view.click_entry(self.pointer.0, self.pointer.1, true, false);
                    self.redraw();
                    return;
                }
                let hit = self.view.hit(self.pointer.0, self.pointer.1);
                // A reply being looked at stays.
                if self.hide_at.is_some() {
                    self.hide_at = Some(Instant::now() + Duration::from_secs(6));
                }
                if hit != self.view.hover {
                    self.view.hover = hit;
                    g.window.set_cursor(match hit {
                        Hit::Entry if self.view.expanded => CursorIcon::Text,
                        _ => CursorIcon::Default,
                    });
                    self.redraw();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.view.hover = Hit::None;
                self.redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -y * 40.0,
                    MouseScrollDelta::PixelDelta(p) => -p.y as f32,
                };
                if self.view.wheel(dy) {
                    self.redraw();
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                ElementState::Pressed => self.click(el),
                ElementState::Released => self.selecting = false,
            },
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.tell_remote();
        let now = Instant::now();
        let quiet = !self.view.working && self.view.field.text.is_empty();
        if self.view.expanded && self.keys_from.is_none() && !self.x11.as_ref().is_some_and(|x| x.key_down()) {
            // Presses already on their way still count as the shortcut's.
            self.keys_from = Some(now + Duration::from_millis(80));
        }
        if self.focus_check.is_some_and(|t| now >= t) {
            self.focus_check = None;
            let gone = self.x11.as_ref().and_then(|x| x.active_window()) != self.window_id();
            // Clicking elsewhere chooses where the words will go. The panel only makes itself small.
            if self.view.expanded && gone && self.view.field.text.is_empty() {
                self.close_prompt(false);
            }
        }
        if self.hide_at.is_some_and(|t| now >= t) {
            self.hide_at = None;
            if self.view.working || self.view.expanded {
                // Has moved on.
            } else if !self.view.open {
                self.end_chain();
                self.redraw();
            } else if !self.view.reply.ends_with('?') {
                self.view.set_reply("", false);
                self.redraw();
            }
        }
        if quiet && self.engine.is_running() && now >= self.used_at + ENGINE_LINGER {
            self.engine.stop();
        }
        if quiet && !self.visible && now >= self.used_at + Duration::from_secs(self.cfg.forget_after_minutes * 60) {
            el.exit();
            return;
        }
        if self.visible && self.view.next_change().is_some_and(|t| t <= now + Duration::from_millis(2)) {
            self.redraw();
        }
        el.set_control_flow(self.deadline().map_or(ControlFlow::Wait, |t| {
            // The working symbol and caret fall due over and over; each wake-up draws one frame.
            ControlFlow::WaitUntil(t)
        }));
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.end_call("failed", "Snowy closed.");
        // First, so that a press of the shortcut from now on starts a new Snowy.
        let _ = std::fs::remove_file(config::socket_path());
        self.stop_listening();
        self.end_tools();
        self.engine.stop();
    }
}

/// Prints how long after the start a stage was reached, when SNOWY_TRACE is set.
fn mark(started: Option<Instant>, stage: &str) {
    if let Some(t) = started {
        eprintln!("snowy: {stage} {:?}", t.elapsed());
    }
}

fn run(first: Cmd) {
    let started = std::env::var_os("SNOWY_TRACE").map(|_| Instant::now());
    // SAFETY: mallopt only changes allocator settings and is called before threads start.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 256 * 1024);
    }
    let path = config::socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("snowy: cannot use {}: {e}", path.display());
            std::process::exit(1);
        }
    };
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));

    let mut raw = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut raw)).expect("random numbers");
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();

    let cfg = Config::load();
    let given = cfg.clone();
    let looks = std::thread::spawn(move || looks(&given));
    let event_loop = EventLoop::<Cmd>::with_user_event().with_x11().build().expect("Snowy needs an X11 display");
    let proxy = event_loop.create_proxy();
    let current = Current::default();
    serve(listener, proxy.clone(), token.clone(), current.clone());
    // The phone takes longer to answer than the panel takes to appear, so it is asked first.
    let can_hear = cfg.voice && config::has_speech();
    let voice = if can_hear && matches!(first, Cmd::Toggle) { Voice::start(&proxy, None).ok() } else { None };
    let (dark, animate) = looks.join().unwrap_or((true, true));
    mark(started, "theme read");
    let now = Instant::now();
    let mut app = App {
        engine: Engine::new(proxy.clone(), token),
        cfg,
        proxy,
        current,
        first: Some(first),
        gfx: None,
        x11: None,
        view: View::new(dark, animate),
        visible: false,
        shown_at: now,
        last_frame: now,
        origin: (0.0, 0.0),
        watcher: None,
        backdrop: 0,
        area: None,
        region: Vec::new(),
        previous_window: None,
        voice,
        typed: String::new(),
        focused: false,
        focus_check: None,
        keys_from: Some(now),
        muted: false,
        escape: None,
        asked: false,
        recent: VecDeque::new(),
        request: String::new(),
        quick: None,
        quick_count: 0,
        next: VecDeque::new(),
        unseen: VecDeque::new(),
        grants: Arc::default(),
        aside: false,
        remote: None,
        dark,
        mods: ModifiersState::empty(),
        pointer: (-1.0, -1.0),
        selecting: false,
        clicked_at: None,
        escape_at: None,
        hide_at: None,
        used_at: now,
        warm_up: false,
        trace: started,
    };
    mark(started, "fonts read");
    app.view.mic = if can_hear { Mic::Off } else { Mic::None };
    let _ = event_loop.run_app(&mut app);
}

extern "C" {
    fn snowy_guard_main(argc: i32, argv: *const *const libc::c_char) -> i32;
}

/// `snowy guard COMMAND...` runs a command that cannot permanently delete existing data.
fn guard(args: &[String]) -> i32 {
    let owned: Vec<CString> = std::iter::once("snowy guard".to_string()).chain(args.iter().cloned())
        .map(|a| CString::new(a).expect("arguments cannot hold a zero byte")).collect();
    let mut argv: Vec<*const libc::c_char> = owned.iter().map(|a| a.as_ptr()).collect();
    argv.push(std::ptr::null());
    // SAFETY: argv is a null-terminated array of valid strings that outlive the call.
    unsafe { snowy_guard_main(owned.len() as i32, argv.as_ptr()) }
}

const HELP: &str = "\
Snowy: say or type what you want done, and it does it on this computer.

  snowy                     open it, or close it (what the shortcut runs)
  snowy ask WHAT TO DO      give it a request
  snowy stop                stop what it is doing
  snowy setup               install speech recognition and the shortcut
  snowy config [KEY VALUE]  show or change settings
  snowy doctor              check that everything it needs is there
  snowy tokens              how much of your Claude plan it has used
  snowy status | quit | remote | version";

/// Lets only one Snowy start, however quickly the shortcut is pressed twice.
fn sole_instance() -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::create(config::runtime_dir().join("snowy.lock")).ok()?;
    // SAFETY: flock on an open descriptor.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map_or("toggle", String::as_str) {
        "guard" => std::process::exit(guard(rest)),
        "mcp" => mcp::run(),
        "hear" => hear::run(),
        "remote" => remote::run(rest),
        verb @ ("toggle" | "ask" | "idle") => {
            let words = rest.join(" ");
            if verb == "ask" && words.trim().is_empty() {
                eprintln!("usage: snowy ask WHAT TO DO");
                std::process::exit(2);
            }
            // The one before may still be starting or ending, so neither answering nor out of the way.
            let end = Instant::now() + Duration::from_secs(3);
            let order = if verb == "idle" { json!({"do": "status"}) } else { json!({"do": verb, "text": words}) };
            while send(order.clone()).is_none() {
                if let Some(_lock) = sole_instance() {
                    run(match verb {
                        "ask" => Cmd::Request(words),
                        "idle" => Cmd::Idle,
                        _ => Cmd::Toggle,
                    });
                    return;
                }
                if Instant::now() > end {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        "setup" => std::process::exit(setup::command(rest)),
        "doctor" => std::process::exit(setup::doctor()),
        "version" | "--version" | "-V" => println!("snowy {}", env!("CARGO_PKG_VERSION")),
        "help" | "--help" | "-h" => println!("{HELP}"),
        "config" => match config::command(rest) {
            Ok(changed) => {
                if changed.as_deref() == Some("shortcut") {
                    setup::say_shortcut(&Config::load().shortcut);
                }
                if changed.is_some() {
                    send(json!({"do": "reload"}));
                }
            }
            Err(e) => {
                eprintln!("snowy: {e}");
                std::process::exit(2);
            }
        },
        "tokens" => println!("{}", tokens::summary()),
        verb @ ("stop" | "quit" | "status") => match send(json!({"do": verb})) {
            Some(v) if verb == "status" => println!("{v:#}"),
            Some(_) => {}
            None => println!("Snowy is not running."),
        },
        _ => {
            eprintln!("{HELP}");
            std::process::exit(2);
        }
    }
}
