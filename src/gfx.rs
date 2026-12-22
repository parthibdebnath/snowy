//! OpenGL renderer: the frosted backdrop chain, the glass pass, and a batched
//! quad pipeline for rectangles, glyphs, icons and images.

use crate::shaders::*;
use crate::text::{is_mask, TextEngine, TextLayout};
use cosmic_text::CacheKey;
use glow::HasContext;
use std::collections::HashMap;

pub type Color = [f32; 4];

/// Straight-alpha sRGB colour from hex and alpha, stored premultiplied.
pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    [rf * a, gf * a, bf * a, a]
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Instance {
    rect: [f32; 4],
    uv: [f32; 4],
    color: [f32; 4],
    params: [f32; 4],
    border: [f32; 4],
}

const STRIDE: i32 = std::mem::size_of::<Instance>() as i32;

#[derive(Clone, Copy)]
struct Slot {
    uv: [f32; 4],
    left: f32,
    top: f32,
    w: f32,
    h: f32,
    color: bool,
}

/// Simple shelf allocator. When full it is cleared and refilled on demand.
struct Atlas {
    tex: glow::Texture,
    size: i32,
    x: i32,
    y: i32,
    row: i32,
    bpp: i32,
}

impl Atlas {
    unsafe fn new(gl: &glow::Context, size: i32, bpp: i32) -> Self {
        let tex = gl.create_texture().unwrap();
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        let (internal, fmt) =
            if bpp == 1 { (glow::R8, glow::RED) } else { (glow::RGBA8, glow::RGBA) };
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal as i32,
            size,
            size,
            0,
            fmt,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        set_filter(gl, glow::LINEAR);
        Self { tex, size, x: 1, y: 1, row: 0, bpp }
    }

    unsafe fn add(&mut self, gl: &glow::Context, w: i32, h: i32, data: &[u8]) -> Option<[f32; 4]> {
        if w > self.size - 2 || h > self.size - 2 {
            return None;
        }
        if self.x + w + 1 > self.size {
            self.x = 1;
            self.y += self.row + 1;
            self.row = 0;
        }
        if self.y + h + 1 > self.size {
            return None;
        }
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        let fmt = if self.bpp == 1 { glow::RED } else { glow::RGBA };
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            self.x,
            self.y,
            w,
            h,
            fmt,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(data)),
        );
        let s = self.size as f32;
        let uv = [self.x as f32 / s, self.y as f32 / s, w as f32 / s, h as f32 / s];
        self.x += w + 1;
        self.row = self.row.max(h);
        Some(uv)
    }

    fn reset(&mut self) {
        self.x = 1;
        self.y = 1;
        self.row = 0;
    }
}

unsafe fn set_filter(gl: &glow::Context, f: u32) {
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, f as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, f as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
}

unsafe fn program(gl: &glow::Context, vs: &str, fs: &str) -> glow::Program {
    let p = gl.create_program().unwrap();
    let mut shaders = Vec::new();
    for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
        let s = gl.create_shader(kind).unwrap();
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            panic!("shader compile error: {}", gl.get_shader_info_log(s));
        }
        gl.attach_shader(p, s);
        shaders.push(s);
    }
    gl.link_program(p);
    if !gl.get_program_link_status(p) {
        panic!("program link error: {}", gl.get_program_info_log(p));
    }
    for s in shaders {
        gl.detach_shader(p, s);
        gl.delete_shader(s);
    }
    p
}

struct Target {
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    w: i32,
    h: i32,
}

unsafe fn make_target(gl: &glow::Context, w: i32, h: i32) -> Target {
    let tex = gl.create_texture().unwrap();
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_image_2d(
        glow::TEXTURE_2D,
        0,
        glow::RGBA16F as i32,
        w,
        h,
        0,
        glow::RGBA,
        glow::HALF_FLOAT,
        glow::PixelUnpackData::Slice(None),
    );
    set_filter(gl, glow::LINEAR);
    let fbo = gl.create_framebuffer().unwrap();
    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
    gl.framebuffer_texture_2d(
        glow::FRAMEBUFFER,
        glow::COLOR_ATTACHMENT0,
        glow::TEXTURE_2D,
        Some(tex),
        0,
    );
    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    Target { fbo, tex, w, h }
}

/// One glass surface: an axis-aligned rounded box in logical pixels.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shape {
    pub rect: Rect,
    pub radius: f32,
}

pub struct GlassParams<'a> {
    pub shapes: &'a [Shape],
    pub merge: f32,
    pub dark: bool,
    /// Window origin in the backdrop image, in physical pixels.
    pub origin: (f32, f32),
}

pub struct Renderer {
    pub gl: glow::Context,
    quad: glow::Program,
    glass: glow::Program,
    copy: glow::Program,
    down: glow::Program,
    up: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    alpha: Atlas,
    color: Atlas,
    glyphs: HashMap<CacheKey, Option<Slot>>,
    glass_at: [Option<glow::UniformLocation>; 11],
    quad_at: [Option<glow::UniformLocation>; 7],
    batch: Vec<Instance>,
    pub scale: f32,
    pub res: (f32, f32),
    pub opacity: f32,
    pub xform: [f32; 3],
    clip_rr: ([f32; 4], f32),
    scissor: Option<[i32; 4]>,
    scissor_stack: Vec<Rect>,
    source: Option<(glow::Texture, i32, i32)>,
    chain: Vec<Target>,
    frosted: Option<glow::Texture>,
    backdrop_size: (f32, f32),
}

impl Renderer {
    pub fn new(gl: glow::Context) -> Self {
        unsafe {
            let quad = program(&gl, QUAD_VS, QUAD_FS);
            let glass = program(&gl, FULLSCREEN_VS, GLASS_FS);
            let copy = program(&gl, FULLSCREEN_VS, COPY_BGRA_FS);
            let down = program(&gl, FULLSCREEN_VS, BLUR_DOWN_FS);
            let up = program(&gl, FULLSCREEN_VS, BLUR_UP_FS);
            // In the order draw_glass and flush use them. Looked up once: they never change.
            let glass_at = ["uBlur", "uRes", "uBackdrop", "uShapes", "uRadii", "uCount", "uK", "uScale", "uOpacity", "uDark", "uXform"].map(|n| gl.get_uniform_location(glass, n));
            let quad_at = ["uRes", "uXform", "uOpacity", "uClip", "uClipR", "uAlpha", "uColor"].map(|n| gl.get_uniform_location(quad, n));
            let vao = gl.create_vertex_array().unwrap();
            let vbo = gl.create_buffer().unwrap();
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            for i in 0..5u32 {
                gl.enable_vertex_attrib_array(i);
                gl.vertex_attrib_pointer_f32(i, 4, glow::FLOAT, false, STRIDE, (i as i32) * 16);
                gl.vertex_attrib_divisor(i, 1);
            }
            // Sizes that comfortably hold a screenful at 1x. Larger displays grow them.
            let alpha = Atlas::new(&gl, 512, 1);
            let color = Atlas::new(&gl, 256, 4);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            Self {
                gl,
                quad,
                glass,
                copy,
                down,
                up,
                vao,
                vbo,
                alpha,
                color,
                glyphs: HashMap::new(),
                glass_at,
                quad_at,
                batch: Vec::with_capacity(256),
                scale: 1.0,
                res: (1.0, 1.0),
                opacity: 1.0,
                xform: [1.0, 0.0, 0.0],
                clip_rr: ([0.0, 0.0, 1e6, 1e6], 0.0),
                scissor: None,
                scissor_stack: Vec::new(),
                source: None,
                chain: Vec::new(),
                frosted: None,
                backdrop_size: (1.0, 1.0),
            }
        }
    }

    /// Uploads a captured frame and rebuilds the frosted copy of it.
    pub fn set_backdrop(&mut self, data: &[u8], w: i32, h: i32) {
        unsafe {
            let gl = &self.gl;
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_vertex_array(Some(self.vao));
            let reuse = matches!(self.source, Some((_, sw, sh)) if sw == w && sh == h);
            if !reuse {
                if let Some((t, _, _)) = self.source.take() {
                    gl.delete_texture(t);
                }
                for t in self.chain.drain(..) {
                    gl.delete_framebuffer(t.fbo);
                    gl.delete_texture(t.tex);
                }
                let tex = gl.create_texture().unwrap();
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    w,
                    h,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                set_filter(gl, glow::LINEAR);
                self.source = Some((tex, w, h));
                // Levels are 1/2, 1/4, 1/8 and 1/16 of the source.
                let mut cw = (w / 2).max(1);
                let mut ch = (h / 2).max(1);
                self.chain.push(make_target(gl, cw, ch));
                for _ in 0..3 {
                    cw = (cw / 2).max(1);
                    ch = (ch / 2).max(1);
                    self.chain.push(make_target(gl, cw, ch));
                }
            }
            let (src, _, _) = self.source.unwrap();
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(src));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                w,
                h,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );

            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        self.backdrop_size = (w as f32, h as f32);
        self.frost();
    }

    /// Replaces part of the backdrop and frosts it again.
    pub fn patch_backdrop(&mut self, data: &[u8], x: i32, y: i32, w: i32, h: i32) {
        let Some((tex, tw, th)) = self.source else { return };
        if x < 0 || y < 0 || x + w > tw || y + h > th || data.len() < (w * h * 4) as usize {
            return;
        }
        unsafe {
            let gl = &self.gl;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            let px = glow::PixelUnpackData::Slice(Some(data));
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, x, y, w, h, glow::RGBA, glow::UNSIGNED_BYTE, px);
        }
        self.frost();
    }

    fn frost(&mut self) {
        let Some((src, _, _)) = self.source else { return };
        unsafe {
            let gl = &self.gl;
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(src));

            // Copy with swizzle into level 0.
            gl.use_program(Some(self.copy));
            gl.uniform_1_i32(gl.get_uniform_location(self.copy, "uTex").as_ref(), 0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.chain[0].fbo));
            gl.viewport(0, 0, self.chain[0].w, self.chain[0].h);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            // Down the chain, then back up: a wide, smooth, band-free blur.
            let offset = 1.15f32;
            gl.use_program(Some(self.down));
            gl.uniform_1_i32(gl.get_uniform_location(self.down, "uTex").as_ref(), 0);
            let uh = gl.get_uniform_location(self.down, "uHalf");
            gl.uniform_1_f32(gl.get_uniform_location(self.down, "uOffset").as_ref(), offset);
            for i in 1..self.chain.len() {
                let (dst_fbo, dw, dh) = (self.chain[i].fbo, self.chain[i].w, self.chain[i].h);
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(dst_fbo));
                gl.viewport(0, 0, dw, dh);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.chain[i - 1].tex));
                gl.uniform_2_f32(uh.as_ref(), 0.5 / dw as f32, 0.5 / dh as f32);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
            gl.use_program(Some(self.up));
            gl.uniform_1_i32(gl.get_uniform_location(self.up, "uTex").as_ref(), 0);
            let uh = gl.get_uniform_location(self.up, "uHalf");
            gl.uniform_1_f32(gl.get_uniform_location(self.up, "uOffset").as_ref(), offset);
            let last = self.chain.len() - 1;
            for i in (1..last).rev() {
                let (dst_fbo, dw, dh) = (self.chain[i].fbo, self.chain[i].w, self.chain[i].h);
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(dst_fbo));
                gl.viewport(0, 0, dw, dh);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.chain[i + 1].tex));
                gl.uniform_2_f32(uh.as_ref(), 0.5 / dw as f32, 0.5 / dh as f32);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
            self.frosted = Some(self.chain[1].tex);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.enable(glow::BLEND);
        }
    }

    /// Replaces the atlases with larger ones the first time a HiDPI display is used.
    fn fit_atlases(&mut self, scale: f32) {
        let want = if scale > 1.25 { 1024 } else { 512 };
        if self.alpha.size >= want {
            return;
        }
        unsafe {
            self.gl.delete_texture(self.alpha.tex);
            self.gl.delete_texture(self.color.tex);
            self.alpha = Atlas::new(&self.gl, want, 1);
            self.color = Atlas::new(&self.gl, want / 2, 4);
        }
        self.glyphs.clear();
    }

    /// Frees textures that only matter while the panel is open.
    pub fn release_backdrop(&mut self) {
        unsafe {
            if let Some((t, _, _)) = self.source.take() {
                self.gl.delete_texture(t);
            }
            for t in self.chain.drain(..) {
                self.gl.delete_framebuffer(t.fbo);
                self.gl.delete_texture(t.tex);
            }
        }
        self.frosted = None;
    }

    pub fn begin(&mut self, phys_w: u32, phys_h: u32, scale: f32) {
        self.fit_atlases(scale);
        self.scale = scale;
        self.res = (phys_w as f32, phys_h as f32);
        self.scissor = None;
        self.scissor_stack.clear();
        self.clip_rr = ([0.0, 0.0, 1e6, 1e6], 0.0);
        self.batch.clear();
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, phys_w as i32, phys_h as i32);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    pub fn draw_glass(&mut self, p: &GlassParams) {
        let Some(frosted) = self.frosted else { return };
        unsafe {
            let gl = &self.gl;
            let s = self.scale;
            let prog = self.glass;
            gl.use_program(Some(prog));
            gl.bind_vertex_array(Some(self.vao));
            let u = &self.glass_at;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(frosted));
            gl.uniform_1_i32(u[0].as_ref(), 0);
            gl.uniform_2_f32(u[1].as_ref(), self.res.0, self.res.1);
            gl.uniform_4_f32(
                u[2].as_ref(),
                p.origin.0,
                p.origin.1,
                self.backdrop_size.0,
                self.backdrop_size.1,
            );
            let mut shapes = [0f32; 20];
            let mut radii = [0f32; 5];
            let n = p.shapes.len().min(5);
            for (i, sh) in p.shapes.iter().take(5).enumerate() {
                shapes[i * 4] = (sh.rect.x + sh.rect.w * 0.5) * s;
                shapes[i * 4 + 1] = (sh.rect.y + sh.rect.h * 0.5) * s;
                shapes[i * 4 + 2] = sh.rect.w * 0.5 * s;
                shapes[i * 4 + 3] = sh.rect.h * 0.5 * s;
                radii[i] = sh.radius * s;
            }
            gl.uniform_4_f32_slice(u[3].as_ref(), &shapes);
            gl.uniform_1_f32_slice(u[4].as_ref(), &radii);
            gl.uniform_1_i32(u[5].as_ref(), n as i32);
            gl.uniform_1_f32(u[6].as_ref(), p.merge * s);
            gl.uniform_1_f32(u[7].as_ref(), s);
            gl.uniform_1_f32(u[8].as_ref(), self.opacity);
            gl.uniform_1_f32(u[9].as_ref(), if p.dark { 1.0 } else { 0.0 });
            gl.uniform_3_f32(
                u[10].as_ref(),
                self.xform[0],
                self.xform[1] * s,
                self.xform[2] * s,
            );
            // Only the glass and its shadow need shading, not the whole window.
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, 0f32, 0f32);
            for sh in p.shapes.iter().filter(|s| s.rect.w > 0.0) {
                x0 = x0.min(sh.rect.x - 48.0);
                y0 = y0.min(sh.rect.y - 40.0);
                x1 = x1.max(sh.rect.x + sh.rect.w + 48.0);
                y1 = y1.max(sh.rect.y + sh.rect.h + 60.0);
            }
            let b = self.scissor_px(Rect::new(x0.max(0.0), y0.max(0.0), x1 - x0.max(0.0), y1 - y0.max(0.0)), s);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(b[0], b[1], b[2], b[3]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.disable(glow::SCISSOR_TEST);
        }
    }

    /// Clips everything drawn afterwards to a rounded box (the visible panel).
    pub fn set_clip_rrect(&mut self, r: Rect, radius: f32) {
        self.flush();
        let s = self.scale;
        self.clip_rr = (
            [(r.x + r.w * 0.5) * s, (r.y + r.h * 0.5) * s, r.w * 0.5 * s, r.h * 0.5 * s],
            radius * s,
        );
    }

    pub fn push_scissor(&mut self, r: Rect) {
        self.flush();
        let s = self.scale;
        let mut cur = r;
        if let Some(top) = self.scissor_stack.last() {
            let x0 = cur.x.max(top.x);
            let y0 = cur.y.max(top.y);
            let x1 = (cur.x + cur.w).min(top.x + top.w);
            let y1 = (cur.y + cur.h).min(top.y + top.h);
            cur = Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0));
        }
        self.scissor_stack.push(cur);
        self.scissor = Some(self.scissor_px(cur, s));
    }

    pub fn pop_scissor(&mut self) {
        self.flush();
        self.scissor_stack.pop();
        let s = self.scale;
        self.scissor = self.scissor_stack.last().copied().map(|r| self.scissor_px(r, s));
    }

    fn scissor_px(&self, r: Rect, s: f32) -> [i32; 4] {
        let x = (r.x * s).floor() as i32;
        let w = (r.w * s).ceil() as i32;
        let h = (r.h * s).ceil() as i32;
        let y = self.res.1 as i32 - ((r.y * s).floor() as i32) - h;
        [x, y, w, h]
    }

    pub fn rect(&mut self, r: Rect, color: Color, radius: f32) {
        let s = self.scale;
        self.batch.push(Instance {
            rect: [r.x * s, r.y * s, r.w * s, r.h * s],
            uv: [0.0; 4],
            color,
            params: [radius * s, 0.0, 0.0, 1.0],
            border: [0.0; 4],
        });
    }

    /// Snowy's symbol. `arm` is the one lit most brightly while working.
    pub fn snowflake(&mut self, r: Rect, color: Color, arm: Option<u32>) {
        let s = self.scale;
        self.batch.push(Instance {
            rect: [r.x * s, r.y * s, r.w * s, r.h * s],
            uv: [0.0; 4],
            color,
            params: [arm.map_or(-1.0, |a| a as f32), 0.0, 5.0, 1.0],
            border: [0.0; 4],
        });
    }

    pub fn cross(&mut self, r: Rect, color: Color) {
        let s = self.scale;
        let rect = [r.x * s, r.y * s, r.w * s, r.h * s];
        self.batch.push(Instance { rect, uv: [0.0; 4], color, params: [0.0, 0.0, 7.0, 1.0], border: [0.0; 4] });
    }

    pub fn microphone(&mut self, r: Rect, color: Color) {
        let s = self.scale;
        let rect = [r.x * s, r.y * s, r.w * s, r.h * s];
        self.batch.push(Instance { rect, uv: [0.0; 4], color, params: [0.0, 0.0, 6.0, 1.0], border: [0.0; 4] });
    }

    /// Draws a layout with its top-left at (x, y). `dark_bg` picks the glyph contrast curve.
    pub fn text(
        &mut self,
        te: &mut TextEngine,
        l: &TextLayout,
        x: f32,
        y: f32,
        color: Color,
        dark_bg: bool,
    ) {
        // Text scrolled out of view is not worth sending to the GPU.
        if let Some(view) = self.scissor_stack.last() {
            if y + l.height + 8.0 < view.y || y - 8.0 > view.y + view.h {
                return;
            }
        }
        let s = self.scale;
        // Light-on-dark text is thickened and dark-on-light left nearly linear,
        // which matches how macOS weights its text at these sizes.
        let gamma = if dark_bg { 0.74 } else { 0.86 };
        for (g, baseline) in l.glyphs.iter() {
            let phys = g.physical((x * s, (y + baseline) * s), s);
            let key = phys.cache_key;
            let slot = match self.glyphs.get(&key) {
                Some(v) => *v,
                None => {
                    let v = self.raster_glyph(te, key);
                    self.glyphs.insert(key, v);
                    v
                }
            };
            let Some(sl) = slot else { continue };
            let px = phys.x as f32 + sl.left;
            let py = phys.y as f32 - sl.top;
            let (kind, c) = if sl.color {
                (2.0, [color[3], color[3], color[3], color[3]])
            } else if let Some(run) = g.color_opt {
                // A run with its own colour, such as inline code.
                let a = color[3];
                (
                    1.0,
                    [
                        run.r() as f32 / 255.0 * a,
                        run.g() as f32 / 255.0 * a,
                        run.b() as f32 / 255.0 * a,
                        a,
                    ],
                )
            } else {
                (1.0, color)
            };
            self.batch.push(Instance {
                rect: [px, py, sl.w, sl.h],
                uv: sl.uv,
                color: c,
                params: [0.0, 0.0, kind, gamma],
                border: [0.0; 4],
            });
        }
    }

    fn raster_glyph(&mut self, te: &mut TextEngine, key: CacheKey) -> Option<Slot> {
        let img = te.raster(key)?;
        let (w, h) = (img.placement.width as i32, img.placement.height as i32);
        if w == 0 || h == 0 {
            return None;
        }
        let mask = is_mask(&img);
        unsafe {
            let atlas = if mask { &mut self.alpha } else { &mut self.color };
            let mut uv = atlas.add(&self.gl, w, h, &img.data);
            if uv.is_none() {
                // Atlas full: start over. Glyphs and icons re-rasterize on demand.
                self.flush();
                self.alpha.reset();
                self.color.reset();
                self.glyphs.clear();
                let atlas = if mask { &mut self.alpha } else { &mut self.color };
                uv = atlas.add(&self.gl, w, h, &img.data);
            }
            Some(Slot {
                uv: uv?,
                left: img.placement.left as f32,
                top: img.placement.top as f32,
                w: w as f32,
                h: h as f32,
                color: !mask,
            })
        }
    }

    pub fn flush(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        unsafe {
            let gl = &self.gl;
            let prog = self.quad;
            gl.use_program(Some(prog));
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            let bytes = std::slice::from_raw_parts(
                self.batch.as_ptr() as *const u8,
                self.batch.len() * std::mem::size_of::<Instance>(),
            );
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            let u = &self.quad_at;
            gl.uniform_2_f32(u[0].as_ref(), self.res.0, self.res.1);
            gl.uniform_3_f32(
                u[1].as_ref(),
                self.xform[0],
                self.xform[1] * self.scale,
                self.xform[2] * self.scale,
            );
            gl.uniform_1_f32(u[2].as_ref(), self.opacity);
            let c = self.clip_rr.0;
            gl.uniform_4_f32(u[3].as_ref(), c[0], c[1], c[2], c[3]);
            gl.uniform_1_f32(u[4].as_ref(), self.clip_rr.1);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.alpha.tex));
            gl.uniform_1_i32(u[5].as_ref(), 0);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color.tex));
            gl.uniform_1_i32(u[6].as_ref(), 1);
            gl.active_texture(glow::TEXTURE0);
            if let Some(sc) = self.scissor {
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(sc[0], sc[1], sc[2], sc[3]);
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
            gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.batch.len() as i32);
            gl.disable(glow::SCISSOR_TEST);
        }
        self.batch.clear();
    }
}
