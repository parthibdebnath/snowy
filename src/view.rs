//! What the panel looks like: one piece of glass that changes shape between a prompt, a small
//! progress pill with a Stop button, a reply, and an approval card.

use crate::anim::Spring;
use crate::field::Field;
use crate::gfx::{rgba, Color, GlassParams, Rect, Renderer, Shape};
use crate::text::{Face, Style, TextEngine, TextLayout};
use crate::tools::Ask;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const WINDOW_W: f32 = 700.0;
pub const WINDOW_H: f32 = 600.0;
/// From the top of the window to the top of the glass.
const TOP: f32 = 14.0;
const PROMPT_W: f32 = 604.0;
const BAR_H: f32 = 56.0;
const PILL_H: f32 = 44.0;
const CARD_W: f32 = 440.0;
const GAP: f32 = 10.0;
const REPLY_MAX: f32 = 300.0;
const DETAIL_MAX: f32 = 190.0;

const PROMPT: Style = Style::new(19.0, 400, Face::Display, 26.0, -0.011);
const BODY: Style = Style::new(14.5, 400, Face::Text, 20.0, -0.006);
const STEP: Style = Style::new(14.0, 500, Face::Text, 18.0, -0.006);
const TITLE: Style = Style::new(15.0, 600, Face::Text, 20.0, -0.008);
const SMALL: Style = Style::new(13.0, 400, Face::Text, 18.0, -0.002);
const BUTTON: Style = Style::new(13.5, 500, Face::Text, 18.0, -0.004);
const MONO: Style = Style::new(12.0, 400, Face::Mono, 17.0, 0.0);

/// A click meant for something else must not land on Allow as the card appears.
const ARM: Duration = Duration::from_millis(700);
const ARM_STEP: Duration = Duration::from_millis(125);
const BLINK: Duration = Duration::from_millis(530);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    None,
    Entry,
    Stop,
    Close,
    Mic,
    Deny,
    Allow,
    Scroll,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mic {
    /// There is no microphone to offer.
    None,
    Off,
    Opening,
    On,
}

const BARS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Hidden,
    Prompt,
    Pill,
    Reply,
    Ask,
}

struct Palette {
    primary: Color,
    secondary: Color,
    hint: Color,
    caret: Color,
    selection: Color,
    fill: Color,
    fill_hover: Color,
    well: Color,
    hairline: Color,
    accent: Color,
    accent_hover: Color,
    caution: Color,
    danger: Color,
}

const DARK: Palette = Palette {
    primary: rgba(255, 255, 255, 0.95),
    secondary: rgba(235, 238, 245, 0.66),
    hint: rgba(225, 233, 248, 0.62),
    caret: rgba(170, 205, 255, 0.95),
    selection: rgba(90, 145, 255, 0.45),
    fill: rgba(255, 255, 255, 0.14),
    fill_hover: rgba(255, 255, 255, 0.21),
    well: rgba(0, 0, 0, 0.22),
    hairline: rgba(255, 255, 255, 0.105),
    accent: rgba(10, 132, 255, 1.0),
    accent_hover: rgba(50, 152, 255, 1.0),
    caution: rgba(255, 214, 10, 0.95),
    danger: rgba(255, 105, 97, 1.0),
};
const LIGHT: Palette = Palette {
    primary: rgba(26, 28, 36, 0.93),
    secondary: rgba(50, 54, 70, 0.72),
    hint: rgba(60, 64, 80, 0.74),
    caret: rgba(0, 122, 255, 0.95),
    selection: rgba(86, 148, 255, 0.34),
    fill: rgba(0, 0, 0, 0.085),
    fill_hover: rgba(0, 0, 0, 0.13),
    well: rgba(255, 255, 255, 0.42),
    hairline: rgba(30, 34, 52, 0.135),
    accent: rgba(0, 122, 255, 1.0),
    accent_hover: rgba(0, 108, 235, 1.0),
    caution: rgba(178, 80, 0, 1.0),
    danger: rgba(205, 45, 38, 1.0),
};

pub struct View {
    te: TextEngine,
    pub field: Field,
    pub expanded: bool,
    /// Called, and staying until the user closes it.
    pub open: bool,
    /// The phone went away, and is listened to again when it is back.
    pub away: bool,
    pub working: bool,
    pub step: String,
    pub reply: String,
    pub failed: bool,
    pub note: String,
    pub ask: Option<Ask>,
    pub mic: Mic,
    /// A follow-up being spoken while the prompt is closed.
    pub heard: String,
    /// Requests given while another is being carried out.
    pub waiting: usize,
    /// Recent loudness, newest last.
    levels: [f32; BARS],
    asked_at: Instant,
    pub dark: bool,
    /// Called from elsewhere, and listening there.
    pub remote: bool,
    pub animate: bool,

    mode: Mode,
    x: Spring,
    w: Spring,
    h: Spring,
    r: Spring,
    /// How far the Stop button has separated from the glass it came from.
    drop: Spring,
    drop_size: f32,
    presence: Spring,
    fade: f32,
    pub closing: bool,

    hits: Vec<(Rect, Hit)>,
    pub hover: Hit,
    scroll: f32,
    scroll_max: f32,
    entry_at: (f32, f32),
    entry: Option<Rc<TextLayout>>,
    typed_at: Instant,
    started: Instant,
}

fn spring(v: f32) -> Spring {
    // Quick with a slight overshoot, like the system's own glass.
    Spring::new(v, 340.0, 29.0)
}

impl View {
    pub fn new(dark: bool, animate: bool) -> Self {
        Self {
            te: TextEngine::new(),
            field: Field::default(),
            expanded: false,
            open: false,
            away: false,
            working: false,
            step: String::new(),
            reply: String::new(),
            failed: false,
            note: String::new(),
            ask: None,
            mic: Mic::None,
            heard: String::new(),
            waiting: 0,
            levels: [0.0; BARS],
            asked_at: Instant::now(),
            dark,
            remote: false,
            animate,
            mode: Mode::Hidden,
            x: spring(0.0),
            w: spring(0.0),
            h: spring(0.0),
            r: spring(0.0),
            drop: spring(0.0),
            drop_size: PILL_H,
            presence: Spring::new(0.0, 420.0, 38.0),
            fade: 0.0,
            closing: false,
            hits: Vec::new(),
            hover: Hit::None,
            scroll: 0.0,
            scroll_max: 0.0,
            entry_at: (0.0, 0.0),
            entry: None,
            typed_at: Instant::now(),
            started: Instant::now(),
        }
    }

    pub fn mode(&self) -> Mode {
        if self.ask.is_some() {
            Mode::Ask
        } else if self.expanded {
            Mode::Prompt
        } else if !self.heard.is_empty() {
            Mode::Reply
        } else if self.working {
            Mode::Pill
        } else if !self.reply.is_empty() {
            Mode::Reply
        } else if self.open {
            Mode::Pill
        } else {
            Mode::Hidden
        }
    }

    pub fn show_ask(&mut self, ask: Ask) {
        self.ask = Some(ask);
        self.asked_at = Instant::now();
        self.scroll = 0.0;
    }

    pub fn set_reply(&mut self, text: &str, failed: bool) {
        self.reply = text.replace("**", "").replace('`', "").trim().to_string();
        self.failed = failed;
        self.scroll = 0.0;
    }

    pub fn set_mic(&mut self, mic: Mic) {
        self.mic = mic;
        self.levels = [0.0; BARS];
    }

    pub fn listening(&self) -> bool {
        matches!(self.mic, Mic::Opening | Mic::On)
    }

    /// Returns whether that can be seen.
    pub fn loudness(&mut self, level: f32) -> bool {
        if level == 0.0 {
            return std::mem::replace(&mut self.levels, [0.0; BARS]) != [0.0; BARS];
        }
        self.levels.rotate_left(1);
        self.levels[BARS - 1] = level;
        true
    }

    /// What the small form says while there is nothing to do.
    fn resting(&self) -> &'static str {
        match self.mic {
            _ if self.away => "Waiting for a microphone",
            Mic::On | Mic::Opening => "Listening",
            _ => "Ask Snowy",
        }
    }

    pub fn typed(&mut self) {
        self.typed_at = Instant::now();
    }

    pub fn armed(&self) -> bool {
        self.asked_at.elapsed() >= ARM
    }

    // --- motion ---

    pub fn step_time(&mut self, dt: f32) {
        self.presence.target = if self.closing { 0.0 } else { 1.0 };
        if !self.animate {
            for s in [&mut self.x, &mut self.w, &mut self.h, &mut self.r, &mut self.drop, &mut self.presence] {
                s.snap(s.target);
            }
            self.fade = 1.0;
            return;
        }
        for s in [&mut self.x, &mut self.w, &mut self.h, &mut self.r, &mut self.drop, &mut self.presence] {
            s.step(dt);
        }
        self.fade = (self.fade + dt / 0.16).min(1.0);
    }

    pub fn moving(&self) -> bool {
        self.fade < 1.0 || [&self.x, &self.w, &self.h, &self.r, &self.drop, &self.presence].iter().any(|s| !s.settled())
    }

    pub fn gone(&self) -> bool {
        self.closing && self.presence.value < 0.02
    }

    pub fn finished_hiding(&mut self) {
        self.presence.snap(0.0);
        self.closing = false;
        self.mode = Mode::Hidden;
        self.hover = Hit::None;
        self.hits.clear();
    }

    /// When a still panel next needs drawing: the caret, the working symbol, or Allow becoming ready.
    pub fn next_change(&self) -> Option<Instant> {
        let now = Instant::now();
        let every = |from: Instant, d: Duration| {
            let n = now.duration_since(from).as_micros() / d.as_micros() + 1;
            from + d * n as u32
        };
        let mut due = Vec::new();
        match self.mode() {
            Mode::Ask if !self.armed() => due.push(self.asked_at + ARM),
            Mode::Prompt if !self.listening() => due.push(every(self.typed_at, BLINK)),
            _ => {}
        }
        if self.working && self.ask.is_none() && self.animate {
            due.push(every(self.started, ARM_STEP));
        }
        due.into_iter().min()
    }

    // --- input ---

    pub fn hit(&self, x: f32, y: f32) -> Hit {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map_or(Hit::None, |h| h.1)
    }

    pub fn wheel(&mut self, dy: f32) -> bool {
        let to = (self.scroll + dy).clamp(0.0, self.scroll_max);
        std::mem::replace(&mut self.scroll, to) != to
    }

    pub fn click_entry(&mut self, x: f32, y: f32, extend: bool, word: bool) {
        if let Some(l) = self.entry.clone() {
            let (px, py) = (x - self.entry_at.0, y - self.entry_at.1);
            if word {
                self.field.select_word_at(&l, px, py);
            } else {
                self.field.click(&l, px, py, extend);
            }
            self.typed();
        }
    }

    pub fn entry_layout(&self) -> Option<Rc<TextLayout>> {
        self.entry.clone()
    }

    /// The glass, in logical window coordinates, for mouse input.
    pub fn solid(&self) -> Vec<Rect> {
        let mut v = vec![Rect::new(self.x.target - self.w.target / 2.0, TOP, self.w.target, self.h.target)];
        if self.drop.target > 0.0 {
            v.push(self.drop_rect(self.x.target, self.w.target, 1.0));
        }
        v
    }

    pub fn caret_area(&self) -> Rect {
        let (x, li) = self.entry.as_ref().map_or((0.0, 0), |l| l.x_of(self.field.cursor));
        Rect::new(self.entry_at.0 + x, self.entry_at.1 + li as f32 * PROMPT.line_height, 1.0, PROMPT.line_height)
    }

    // --- drawing ---

    fn drop_rect(&self, cx: f32, w: f32, out: f32) -> Rect {
        let d = self.drop_size;
        let size = d * (0.6 + 0.4 * out);
        let from = cx + w / 2.0 - d / 2.0;
        let to = cx + w / 2.0 + GAP + d / 2.0;
        let x = from + (to - from) * out;
        Rect::new(x - size / 2.0, TOP + (d - size) / 2.0, size, size)
    }

    /// Lays out the current mode, moves the glass towards it and draws it.
    pub fn draw(&mut self, g: &mut Renderer, origin: (f32, f32)) {
        let mode = match self.mode() {
            Mode::Hidden => self.mode, // keep the last look while fading out
            m => m,
        };
        let appearing = self.mode == Mode::Hidden;
        if mode != self.mode {
            self.fade = 0.0;
            self.scroll = 0.0;
            self.mode = mode;
        }
        let p = if self.dark { &DARK } else { &LIGHT };

        // Measure.
        // Stop while working, and otherwise Close.
        let beside = self.working && matches!(mode, Mode::Prompt | Mode::Pill) || self.open && matches!(mode, Mode::Pill | Mode::Reply);
        let (mut w, h, r);
        let mut entry = None;
        let (mut body, mut title, mut detail, mut reason, mut note) = (None, None, None, None, None);
        let mut bar = BAR_H;
        let side = if self.mic == Mic::None { 0.0 } else { 32.0 };
        let ear = if self.listening() { 32.0 } else { 0.0 };
        match mode {
            Mode::Prompt => {
                w = if beside { PROMPT_W - BAR_H - GAP } else { PROMPT_W };
                let l = self.te.layout(&self.field.display_text(), PROMPT, Some(w - 76.0 - side));
                bar = BAR_H + (l.height - PROMPT.line_height).clamp(0.0, 130.0);
                let mut total = bar;
                let shown = if self.working { &self.step } else { &self.reply };
                if !shown.is_empty() {
                    let l = self.te.layout(shown, BODY, Some(w - 74.0));
                    total += l.height.min(REPLY_MAX) + 27.0;
                    body = Some(l);
                }
                if !self.note.is_empty() {
                    let l = self.te.layout(&self.note, SMALL, Some(w - 74.0));
                    total += l.height + 12.0;
                    note = Some(l);
                }
                entry = Some(l);
                h = total;
                r = BAR_H / 2.0;
            }
            Mode::Pill => {
                let step = if !self.working { self.resting().into() } else if self.waiting > 0 { format!("{} · {} more", self.step, self.waiting) } else { self.step.clone() };
                let l = self.te.ellipsized(&step, STEP, 330.0);
                w = (l.width + 46.0 + 20.0 + ear).max(130.0);
                body = Some(l);
                h = PILL_H;
                r = PILL_H / 2.0;
            }
            Mode::Reply => {
                let l = self.te.layout(if self.heard.is_empty() { &self.reply } else { &self.heard }, BODY, Some(CARD_W - 68.0));
                w = (l.width + 68.0 + ear).max(150.0);
                h = l.height.min(REPLY_MAX) + 28.0;
                r = (h / 2.0).min(26.0);
                body = Some(l);
            }
            Mode::Ask => {
                w = CARD_W;
                let a = self.ask.as_ref().expect("asking");
                let inner = w - 40.0;
                let t = self.te.layout(&a.title, TITLE, Some(inner - 38.0));
                let why = self.te.layout(&a.reason, SMALL, Some(inner - 38.0));
                let mut total = 18.0 + t.height + 3.0 + why.height + 14.0;
                if !a.detail.is_empty() {
                    let d = self.te.layout(&a.detail, MONO, Some(inner - 24.0));
                    total += d.height.min(DETAIL_MAX) + 18.0 + 14.0;
                    detail = Some(d);
                }
                h = total + 34.0 + 18.0;
                r = 28.0;
                title = Some(t);
                reason = Some(why);
            }
            Mode::Hidden => return,
        }
        w = w.round();
        self.drop_size = if mode == Mode::Prompt { BAR_H } else { PILL_H };
        let shift = if beside { (GAP + self.drop_size) / 2.0 } else { 0.0 };
        self.x.target = WINDOW_W / 2.0 - shift;
        (self.w.target, self.h.target, self.r.target) = (w, h.round(), r);
        self.drop.target = if beside { 1.0 } else { 0.0 };
        if appearing {
            for s in [&mut self.x, &mut self.w, &mut self.h, &mut self.r, &mut self.drop] {
                s.snap(s.target);
            }
            if mode == Mode::Pill {
                self.drop.snap(0.0);
                self.drop.target = 1.0;
            }
        }

        // The glass. It grows into place as it appears.
        let (cx, gw, gh) = (self.x.value, self.w.value, self.h.value);
        let main = Rect::new(cx - gw / 2.0, TOP, gw, gh);
        let out = self.drop.value;
        let mut shapes = vec![Shape { rect: main, radius: self.r.value }];
        let stop = self.drop_rect(cx, gw, out);
        if out > 0.02 {
            shapes.push(Shape { rect: stop, radius: stop.w / 2.0 });
        }
        let presence = self.presence.value.clamp(0.0, 1.0);
        g.xform = [0.94 + 0.06 * self.presence.value, WINDOW_W / 2.0, TOP + gh / 2.0];
        g.opacity = presence;
        // Two drops cling together until they are clear of each other.
        let merge = 26.0 * (1.0 - out).clamp(0.0, 1.0);
        g.draw_glass(&GlassParams { shapes: &shapes, merge, dark: self.dark, origin });

        // The content, placed for the final shape and revealed by the glass as it gets there.
        self.hits.clear();
        g.set_clip_rrect(main, self.r.value);
        g.opacity = presence * self.fade;
        let (x, dark) = (main.x, self.dark);
        let arm = (self.working && self.ask.is_none() && self.animate)
            .then(|| (self.started.elapsed().as_millis() / ARM_STEP.as_millis() % 6) as u32);
        let icon = if self.failed && !self.working && mode != Mode::Ask { p.danger } else { p.primary };
        match mode {
            Mode::Prompt => {
                let l = entry.expect("measured");
                g.snowflake(Rect::new(x + 18.0, TOP + 16.0, 24.0, 24.0), icon, arm);
                let (ex, mut ey) = (x + 54.0, TOP + 15.0);
                self.hits.push((Rect::new(x + 46.0, TOP, w - 46.0, bar), Hit::Entry));
                let (cx, li) = l.x_of(self.field.cursor + self.field.preedit.len());
                let view = Rect::new(x + 46.0, TOP + 8.0, w - 50.0 - side, bar - 16.0);
                // A long request scrolls to keep the caret in view.
                let caret_y = li as f32 * PROMPT.line_height;
                ey -= (caret_y + PROMPT.line_height - (bar - 30.0)).max(0.0);
                g.push_scissor(view);
                if let Some((a, b)) = self.field.selection() {
                    for line in &l.lines {
                        let (s, e) = (a.max(line.start), b.min(line.end));
                        if s < e {
                            let (x0, x1) = (line.x_at(s), line.x_at(e));
                            g.rect(Rect::new(ex + x0, ey + line.y + 1.0, x1 - x0, line.height - 2.0), p.selection, 4.0);
                        }
                    }
                }
                if self.field.text.is_empty() && self.field.preedit.is_empty() {
                    let hint = match self.mic {
                        Mic::On if self.remote => "Listening to your phone…",
                        Mic::On => "Listening…",
                        _ if self.working => "What next?",
                        _ => "Ask Snowy",
                    };
                    let l = self.te.layout(hint, PROMPT, None);
                    g.text(&mut self.te, &l, ex, ey, p.hint, dark);
                } else {
                    g.text(&mut self.te, &l, ex, ey, p.primary, dark);
                }
                let blink = self.typed_at.elapsed().as_millis() / BLINK.as_millis() % 2 == 0;
                if self.expanded && !self.listening() && (blink || !self.animate) {
                    g.rect(Rect::new(ex + cx - 2.0, ey + caret_y + 2.0, 2.0, 22.0), p.caret, 1.0);
                }
                g.pop_scissor();
                if self.mic != Mic::None {
                    let b = Rect::new(x + w - 48.0, TOP + (BAR_H - 36.0) / 2.0, 36.0, 36.0);
                    if self.hover == Hit::Mic {
                        g.rect(b, p.fill, 18.0);
                    }
                    if self.listening() {
                        self.bars(g, b);
                    } else {
                        g.microphone(Rect::new(b.x + 7.0, b.y + 7.0, 22.0, 22.0), p.secondary);
                    }
                    self.hits.push((b, Hit::Mic));
                }
                self.entry_at = (ex, ey);
                self.entry = Some(l);
                let mut y = TOP + bar;
                if let Some(l) = body {
                    g.rect(Rect::new(x + 18.0, y, w - 36.0, 1.0), p.hairline, 0.0);
                    let area = Rect::new(x + 54.0, y + 12.0, w - 74.0, l.height.min(REPLY_MAX));
                    let c = if self.failed && !self.working { p.danger } else { p.primary };
                    self.scrolled(g, &l, area, c);
                    y += area.h + 27.0;
                }
                if let Some(l) = note {
                    g.text(&mut self.te, &l, x + 54.0, y - 4.0, p.secondary, dark);
                }
            }
            Mode::Pill => {
                g.snowflake(Rect::new(x + 14.0, TOP + 12.0, 20.0, 20.0), icon, arm);
                self.hits.push((Rect::new(x, TOP, w, h), Hit::Entry));
                if let Some(l) = body {
                    g.text(&mut self.te, &l, x + 44.0, TOP + 13.0, p.primary, dark);
                }
                if ear > 0.0 {
                    self.bars(g, Rect::new(x + w - 44.0, TOP + 4.0, 36.0, 36.0));
                }
            }
            Mode::Reply => {
                self.hits.push((Rect::new(x, TOP, w, h), Hit::Entry));
                let l = body.expect("measured");
                g.snowflake(Rect::new(x + 15.0, TOP + 14.0, 20.0, 20.0), icon, None);
                if ear > 0.0 {
                    self.bars(g, Rect::new(x + w - 44.0, TOP + 6.0, 36.0, 36.0));
                }
                let area = Rect::new(x + 46.0, TOP + 14.0, w - 60.0 - ear, l.height.min(REPLY_MAX));
                self.scrolled(g, &l, area, p.primary);
            }
            Mode::Ask => {
                let (t, why) = (title.expect("measured"), reason.expect("measured"));
                g.snowflake(Rect::new(x + 20.0, TOP + 19.0, 26.0, 26.0), p.caution, None);
                let mut y = TOP + 18.0;
                g.text(&mut self.te, &t, x + 58.0, y, p.primary, dark);
                y += t.height + 3.0;
                g.text(&mut self.te, &why, x + 58.0, y, p.secondary, dark);
                y += why.height + 14.0;
                if let Some(l) = detail {
                    let well = Rect::new(x + 20.0, y, w - 40.0, l.height.min(DETAIL_MAX) + 18.0);
                    g.rect(well, p.well, 12.0);
                    self.scrolled(g, &l, Rect::new(x + 32.0, y + 9.0, w - 64.0, well.h - 18.0), p.primary);
                    y += well.h + 14.0;
                }
                // Permissions stand out on Allow. For anything riskier the safe choice does. Return and Esc never allow.
                let plain = self.ask.as_ref().is_some_and(|a| a.plain);
                let half = (w - 40.0 - 8.0) / 2.0;
                let armed = self.armed();
                for (i, (label, hit)) in [("Don’t Allow", Hit::Deny), ("Allow", Hit::Allow)].into_iter().enumerate() {
                    let b = Rect::new(x + 20.0 + i as f32 * (half + 8.0), y, half, 34.0);
                    let over = self.hover == hit;
                    let ready = armed || hit == Hit::Deny;
                    let main = (hit == Hit::Allow) == plain;
                    let (fill, ink) = match main {
                        true if ready => (if over { p.accent_hover } else { p.accent }, rgba(255, 255, 255, 1.0)),
                        _ => (if over && ready { p.fill_hover } else { p.fill }, if ready { p.primary } else { p.hint }),
                    };
                    g.rect(b, fill, 17.0);
                    let l = self.te.layout(label, BUTTON, None);
                    g.text(&mut self.te, &l, b.x + (b.w - l.width) / 2.0, b.y + 8.0, ink, dark || main && ready);
                    self.hits.push((b, hit));
                }
            }
            Mode::Hidden => {}
        }
        g.set_clip_rrect(Rect::new(-1e5, -1e5, 2e5, 2e5), 0.0);

        // The Stop or Close button sits on its own drop of glass.
        if out > 0.3 {
            g.opacity = presence * ((out - 0.3) / 0.7).clamp(0.0, 1.0);
            let hit = if self.working { Hit::Stop } else { Hit::Close };
            if self.hover == hit {
                g.rect(stop, p.fill, stop.w / 2.0);
            }
            if self.working {
                let s = stop.w * 0.29;
                g.rect(Rect::new(stop.x + (stop.w - s) / 2.0, stop.y + (stop.h - s) / 2.0, s, s), p.primary, 3.5);
            } else {
                g.cross(Rect::new(stop.x + stop.w / 2.0 - 11.0, stop.y + stop.h / 2.0 - 11.0, 22.0, 22.0), p.secondary);
            }
            if beside {
                self.hits.push((stop, hit));
            }
        }
        g.flush();
    }

    /// How loud it has just been: the sign that the microphone is open.
    fn bars(&self, g: &mut Renderer, b: Rect) {
        let p = if self.dark { &DARK } else { &LIGHT };
        let c = if self.mic == Mic::On { p.accent_hover } else { p.hint };
        for (i, level) in self.levels.iter().enumerate() {
            let tall = 4.0 + 18.0 * level;
            g.rect(Rect::new(b.x + 6.5 + i as f32 * 5.0, b.y + 18.0 - tall / 2.0, 3.0, tall), c, 1.5);
        }
    }

    /// Text in a box, with a scroll bar when it does not fit.
    fn scrolled(&mut self, g: &mut Renderer, l: &TextLayout, area: Rect, color: Color) {
        self.scroll_max = (l.height - area.h).max(0.0);
        self.scroll = self.scroll.min(self.scroll_max);
        g.push_scissor(area);
        g.text(&mut self.te, l, area.x, area.y - self.scroll, color, self.dark);
        g.pop_scissor();
        if self.scroll_max > 0.0 {
            self.hits.push((area, Hit::Scroll));
            let len = (area.h * area.h / l.height).max(24.0);
            let y = area.y + (area.h - len) * self.scroll / self.scroll_max;
            let p = if self.dark { &DARK } else { &LIGHT };
            g.rect(Rect::new(area.x + area.w + 5.0, y, 4.0, len), p.fill_hover, 2.0);
        }
    }
}
