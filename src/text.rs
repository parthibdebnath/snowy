//! Text shaping and layout, with cached results so idle frames do no text work.

use cosmic_text::{
    fontdb, Attrs, Buffer, CacheKeyFlags, Family, FontSystem, LayoutGlyph, Metrics, Shaping,
    SwashCache, SwashContent, SwashImage, Weight, Wrap,
};
use std::collections::HashMap;
use std::rc::Rc;


#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Face {
    /// Body sizes: result rows, chips, captions.
    Text,
    /// Large sizes: the search field.
    Display,
    Mono,
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub size: f32,
    pub weight: u16,
    pub face: Face,
    pub line_height: f32,
    /// Tracking in em. Inter runs wider than the San Francisco design it stands in for.
    pub tracking: f32,
}

impl Style {
    pub const fn new(size: f32, weight: u16, face: Face, line_height: f32, tracking: f32) -> Self {
        Self { size, weight, face, line_height, tracking }
    }
}

/// One visual line, with caret stops for mapping between bytes and x positions.
#[derive(Clone, Debug)]
pub struct Line {
    pub y: f32,
    pub height: f32,
    pub start: usize,
    pub end: usize,
    /// (byte offset, x), sorted by byte offset.
    pub stops: Vec<(usize, f32)>,
}

pub struct TextLayout {
    pub width: f32,
    pub height: f32,
    pub lines: Vec<Line>,
    /// Glyph and the baseline it sits on.
    pub glyphs: Vec<(LayoutGlyph, f32)>,
}

impl Line {
    /// The x position of a byte offset on this line.
    pub fn x_at(&self, byte: usize) -> f32 {
        let mut x = self.stops.first().map_or(0.0, |s| s.1);
        for &(b, sx) in &self.stops {
            if b <= byte {
                x = sx;
            } else {
                break;
            }
        }
        x
    }
}

impl TextLayout {
    /// The line containing a byte offset. At a soft wrap the caret goes on the next line.
    pub fn line_of(&self, byte: usize) -> usize {
        let mut found = 0;
        for (i, l) in self.lines.iter().enumerate() {
            if byte >= l.start {
                found = i;
            }
            if byte < l.end {
                break;
            }
        }
        found
    }

    pub fn x_of(&self, byte: usize) -> (f32, usize) {
        if self.lines.is_empty() {
            return (0.0, 0);
        }
        let li = self.line_of(byte);
        let line = &self.lines[li];
        let mut x = 0.0;
        for &(b, sx) in &line.stops {
            if b <= byte {
                x = sx;
            } else {
                break;
            }
        }
        (x, li)
    }

    /// The byte offset closest to a point.
    pub fn hit(&self, x: f32, y: f32) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let mut li = self.lines.len() - 1;
        for (i, l) in self.lines.iter().enumerate() {
            if y < l.y + l.height {
                li = i;
                break;
            }
        }
        self.hit_line(li, x)
    }

    pub fn hit_line(&self, li: usize, x: f32) -> usize {
        let line = &self.lines[li];
        let mut best = line.start;
        let mut best_d = f32::MAX;
        for &(b, sx) in &line.stops {
            let d = (sx - x).abs();
            if d < best_d {
                best_d = d;
                best = b;
            }
        }
        best
    }
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    text: String,
    size: u32,
    weight: u16,
    face: Face,
    line_height: u32,
    tracking: u32,
    max_width: u32,
}

pub struct TextEngine {
    pub fonts: FontSystem,
    pub swash: SwashCache,
    text_family: String,
    display_family: String,
    mono_family: String,
    cache: HashMap<Key, Rc<TextLayout>>,
    /// Every installed font, needed only for scripts and emoji the San Francisco files lack.
    all_fonts: bool,
}

const SF: [&str; 6] = [
    "SF-Pro-Text-Regular.otf",
    "SF-Pro-Text-Medium.otf",
    "SF-Pro-Text-Semibold.otf",
    "SF-Pro-Display-Regular.otf",
    "SF-Mono-Regular.otf",
    "SF-Pro-Text-Bold.otf",
];

impl TextEngine {
    /// Reads just the San Francisco files. Scanning every installed font would take longer
    /// than everything else the panel does before it appears.
    pub fn new() -> Self {
        let mut db = fontdb::Database::new();
        let home = std::env::var("HOME").unwrap_or_default();
        let dirs = [
            format!("{home}/.local/share/fonts/apple/Library/Fonts"),
            format!("{home}/.local/share/fonts"),
            format!("{home}/.fonts"),
            "/usr/local/share/fonts/goldengate".into(),
            "/usr/local/share/fonts".into(),
            "/usr/share/fonts".into(),
        ];
        for name in SF {
            if let Some(p) = dirs.iter().map(|d| format!("{d}/{name}")).find(|p| std::path::Path::new(p).exists()) {
                let _ = db.load_font_file(p);
            }
        }
        let has = |db: &fontdb::Database, n: &str| db.faces().any(|f| f.families.iter().any(|(m, _)| m == n));
        let all_fonts = !(has(&db, "SF Pro Text") && has(&db, "SF Pro Display") && has(&db, "SF Mono"));
        if all_fonts {
            db.load_system_fonts();
        }
        let pick = |options: &[&str]| {
            options.iter().find(|n| has(&db, n)).map_or_else(|| "DejaVu Sans".to_string(), |s| s.to_string())
        };
        let text_family = pick(&["SF Pro Text", "Inter", "Ubuntu", "Noto Sans"]);
        let display_family = pick(&["SF Pro Display", "Inter", "Ubuntu", "Noto Sans"]);
        let mono_family = pick(&["SF Mono", "JetBrains Mono", "Ubuntu Mono", "DejaVu Sans Mono"]);
        Self {
            fonts: FontSystem::new_with_locale_and_db("en-US".into(), db),
            swash: SwashCache::new(),
            text_family,
            display_family,
            mono_family,
            cache: HashMap::new(),
            all_fonts,
        }
    }

    pub fn family(&self, face: Face) -> &str {
        match face {
            Face::Text => &self.text_family,
            Face::Display => &self.display_family,
            Face::Mono => &self.mono_family,
        }
    }

    /// Lays out text, wrapping when `max_width` is set.
    pub fn layout(&mut self, text: &str, style: Style, max_width: Option<f32>) -> Rc<TextLayout> {
        let key = Key {
            text: text.to_string(),
            size: style.size.to_bits(),
            weight: style.weight,
            face: style.face,
            line_height: style.line_height.to_bits(),
            tracking: style.tracking.to_bits(),
            max_width: max_width.unwrap_or(-1.0).to_bits(),
        };
        if let Some(l) = self.cache.get(&key) {
            return l.clone();
        }
        // Latin, punctuation and arrows are in the San Francisco files. Anything else may not be.
        if !self.all_fonts && text.chars().any(|c| c as u32 > 0x24f && !(0x2000..0x2300).contains(&(c as u32))) {
            self.all_fonts = true;
            self.fonts.db_mut().load_system_fonts();
        }
        if self.cache.len() > 300 {
            self.cache.clear();
        }
        let layout = Rc::new(self.shape(text, style, max_width));
        self.cache.insert(key, layout.clone());
        layout
    }

    fn shape(&mut self, text: &str, style: Style, max_width: Option<f32>) -> TextLayout {
        let family = self.family(style.face).to_string();
        let tracking = if self.text_family.starts_with("SF") { 0.0 } else { style.tracking };
        let attrs = Attrs::new()
            .family(Family::Name(&family))
            .weight(Weight(style.weight))
            .letter_spacing(tracking)
            .cache_key_flags(CacheKeyFlags::DISABLE_HINTING);
        let mut buf = Buffer::new(&mut self.fonts, Metrics::new(style.size, style.line_height));
        buf.set_wrap(if max_width.is_some() { Wrap::WordOrGlyph } else { Wrap::None });
        buf.set_size(max_width, None);
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.fonts, false);

        // Byte offset where each logical line begins.
        let mut line_starts = vec![0usize];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }

        let mut lines: Vec<Line> = Vec::new();
        let mut glyphs = Vec::new();
        let mut width = 0f32;
        let mut height = 0f32;
        for run in buf.layout_runs() {
            let off = line_starts.get(run.line_i).copied().unwrap_or(0);
            let mut stops: Vec<(usize, f32)> = Vec::with_capacity(run.glyphs.len() + 1);
            let mut start = usize::MAX;
            let mut end = off;
            for g in run.glyphs.iter() {
                let (s, e) = (off + g.start, off + g.end);
                start = start.min(s);
                end = end.max(e);
                stops.push((s, g.x));
                stops.push((e, g.x + g.w));
                glyphs.push((g.clone(), run.line_y));
            }
            if start == usize::MAX {
                start = off;
                end = off;
                stops.push((off, 0.0));
            }
            stops.sort_by_key(|a| a.0);
            stops.dedup_by_key(|s| s.0);
            width = width.max(run.line_w);
            height = height.max(run.line_top + run.line_height);
            lines.push(Line {
                y: run.line_top,
                height: run.line_height,
                start,
                end,
                stops,
            });
        }
        if lines.is_empty() {
            height = style.line_height;
            lines.push(Line {
                y: 0.0,
                height,
                start: 0,
                end: 0,
                stops: vec![(0, 0.0)],
            });
        }
        TextLayout { width, height, lines, glyphs }
    }

    /// Lays out one line, cutting it with an ellipsis if it would overflow.
    pub fn ellipsized(&mut self, text: &str, style: Style, max_width: f32) -> Rc<TextLayout> {
        let full = self.layout(text, style, None);
        if full.width <= max_width {
            return full;
        }
        let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        let (mut lo, mut hi) = (0usize, bounds.len());
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            let candidate = format!("{}…", text[..bounds[mid]].trim_end());
            if self.layout(&candidate, style, None).width <= max_width {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let cut = bounds.get(lo).copied().unwrap_or(0);
        self.layout(&format!("{}…", text[..cut].trim_end()), style, None)
    }

    pub fn raster(&mut self, key: cosmic_text::CacheKey) -> Option<SwashImage> {
        let img = self.swash.get_image_uncached(&mut self.fonts, key)?;
        if is_mask(&img) || img.placement.width == 0 {
            return Some(img);
        }
        // Colour glyphs such as emoji are large bitmaps, which come out jagged when
        // scaled by the rasterizer. They are read at full size and reduced properly here.
        let size = f32::from_bits(key.font_size_bits);
        let mut big = key;
        big.font_size_bits = COLOR_GLYPH_SIZE.to_bits();
        Some(reduce_color_glyph(self.swash.get_image_uncached(&mut self.fonts, big)?, size))
    }
}

/// The size at which common colour fonts hold their largest bitmap.
const COLOR_GLYPH_SIZE: f32 = 109.0;

fn reduce_color_glyph(mut img: SwashImage, size: f32) -> SwashImage {
    let (w, h) = (img.placement.width, img.placement.height);
    let Some(full) = image::RgbaImage::from_raw(w, h, std::mem::take(&mut img.data)) else {
        return img;
    };
    let k = size / COLOR_GLYPH_SIZE;
    let (nw, nh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    let mut small = image::imageops::resize(&full, nw, nh, image::imageops::FilterType::Lanczos3);
    for p in small.pixels_mut() {
        let a = p.0[3] as u32;
        for c in &mut p.0[..3] {
            *c = (*c as u32 * a / 255) as u8;
        }
    }
    img.data = small.into_raw();
    img.placement.left = (img.placement.left as f32 * k).round() as i32;
    img.placement.top = (img.placement.top as f32 * k).round() as i32;
    img.placement.width = nw;
    img.placement.height = nh;
    img
}

pub fn is_mask(img: &SwashImage) -> bool {
    matches!(img.content, SwashContent::Mask)
}

