#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::ops::Deref;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use bytemuck::{Pod, Zeroable};
use memmap2::Mmap;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, RawDisplayHandle, RawWindowHandle};
use tiny_skia::{FillRule, Mask, PathBuilder, Transform};
use ttf_parser::{Face, OutlineBuilder};
use wgpu::util::DeviceExt;

use crate::apps::AppRegistry;
use crate::wayland::SurfaceRole;

/// Neutral achromatic Liquid Glass palette (macOS Tahoe / visionOS aesthetic).
pub const GLASS_FILL: [f32; 4] = [1.0, 1.0, 1.0, 0.06];
pub const GLASS_PANEL_FILL: [f32; 4] = [1.0, 1.0, 1.0, 0.06];
pub const GLASS_BORDER: [f32; 4] = [1.0, 1.0, 1.0, 0.22];
pub const GLASS_ACTIVE_CAPSULE: [f32; 4] = [1.0, 1.0, 1.0, 0.16];
pub const GLASS_HOVER_CAPSULE: [f32; 4] = [1.0, 1.0, 1.0, 0.12];
pub const GLASS_SPECULAR_LINE: [f32; 4] = [1.0, 1.0, 1.0, 0.24];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontWeight {
    Regular,
    Semibold,
    Mono,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TextMetrics {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalsUniform {
    screen_size: [f32; 2],
    scale: f32,
    _pad: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct QuadVertex {
    pos: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShapeInstance {
    rect: [f32; 4],         // logical x, y, w, h
    fill_color: [f32; 4],   // non-premul RGBA
    border_color: [f32; 4], // non-premul RGBA
    params: [f32; 4],       // corner_radius, border_width, feather_px, 0.0
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TexInstance {
    rect: [f32; 4],    // dst x, y, w, h (logical px)
    uv_rect: [f32; 4], // u0, v0, u1, v1
    color: [f32; 4],   // tint/alpha non-premul
    params: [f32; 4],  // mode (1=R8 glyph mask, 0=premul RGBA), corner_radius, w, h
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    weight: FontWeight,
    ch: char,
    size_px: u16,
}

#[derive(Debug, Clone, Copy)]
struct CachedGlyph {
    uv: [f32; 4],
    width: u32,
    height: u32,
    xmin: i32,
    top_y: i32, // top of bitmap relative to baseline (+Y down in physical px)
    advance_px: f32,
}

pub struct IconTexture {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct TexBatchItem {
    tex_id: u64,
    instance: TexInstance,
}

#[derive(Default)]
pub struct DrawList {
    shapes: Vec<ShapeInstance>,
    tex_items: Vec<TexBatchItem>,
}

impl DrawList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.shapes.clear();
        self.tex_items.clear();
    }

    pub fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, fill_color: [f32; 4]) {
        self.push_rounded_rect(x, y, w, h, 0.0, fill_color);
    }

    pub fn push_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        fill_color: [f32; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || fill_color[3] <= 0.0 {
            return;
        }
        self.shapes.push(ShapeInstance {
            rect: [x, y, w, h],
            fill_color,
            border_color: [0.0; 4],
            params: [radius.max(0.0), 0.0, 0.0, 0.0],
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_rounded_rect_bordered(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        fill_color: [f32; 4],
        border_color: [f32; 4],
        border_width: f32,
    ) {
        self.push_rounded_rect_glass(
            x,
            y,
            w,
            h,
            radius,
            fill_color,
            border_color,
            border_width,
            0.0,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_rounded_rect_glass(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        fill_color: [f32; 4],
        border_color: [f32; 4],
        border_width: f32,
        sheen_alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        if fill_color[3] <= 0.0 && (border_color[3] <= 0.0 || border_width <= 0.0) {
            return;
        }
        self.shapes.push(ShapeInstance {
            rect: [x, y, w, h],
            fill_color,
            border_color,
            params: [radius.max(0.0), border_width.max(0.0), 0.0, sheen_alpha.max(0.0)],
        });
    }

    pub fn push_circle(&mut self, cx: f32, cy: f32, radius: f32, fill_color: [f32; 4]) {
        if radius <= 0.0 || fill_color[3] <= 0.0 {
            return;
        }
        self.push_rounded_rect(
            cx - radius,
            cy - radius,
            radius * 2.0,
            radius * 2.0,
            radius,
            fill_color,
        );
    }

    pub fn push_soft_shadow(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        feather_px: f32,
        color: [f32; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || color[3] <= 0.0 {
            return;
        }
        self.shapes.push(ShapeInstance {
            rect: [x, y, w, h],
            fill_color: color,
            border_color: [0.0; 4],
            params: [radius.max(0.0), 0.0, feather_px.max(2.0), 0.0],
        });
    }

    pub fn push_icon(
        &mut self,
        icon: &IconTexture,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
        corner_radius: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.001 {
            return;
        }
        self.tex_items.push(TexBatchItem {
            tex_id: icon.id,
            instance: TexInstance {
                rect: [x, y, w, h],
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                color: [1.0, 1.0, 1.0, alpha.clamp(0.0, 1.0)],
                params: [0.0, corner_radius.max(0.0), w, h],
            },
        });
    }

    pub fn push_text(
        &mut self,
        ctx: &mut RenderContext,
        text: &str,
        x: f32,
        y_baseline: f32,
        weight: FontWeight,
        size_pt: f32,
        scale: f32,
        color: [f32; 4],
    ) -> f32 {
        if text.is_empty() || color[3] <= 0.001 {
            return 0.0;
        }
        let scale = scale.max(1.0);
        let size_px = (size_pt * scale).round().clamp(6.0, 128.0) as u16;
        let inv_scale = 1.0 / scale;

        let mut cursor_x = x;
        for ch in text.chars() {
            let glyph = ctx.rasterize_glyph(weight, ch, size_px);
            if glyph.width > 0 && glyph.height > 0 {
                let gw = glyph.width as f32 * inv_scale;
                let gh = glyph.height as f32 * inv_scale;
                let gx = (cursor_x + glyph.xmin as f32 * inv_scale).round_to_grid(inv_scale);
                let gy = (y_baseline + glyph.top_y as f32 * inv_scale).round_to_grid(inv_scale);

                self.tex_items.push(TexBatchItem {
                    tex_id: 0, // 0 reserved for glyph atlas
                    instance: TexInstance {
                        rect: [gx, gy, gw, gh],
                        uv_rect: glyph.uv,
                        color,
                        params: [1.0, 0.0, gw, gh],
                    },
                });
            }
            cursor_x += glyph.advance_px * inv_scale;
        }
        cursor_x - x
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_glyph_char(
        &mut self,
        ctx: &mut RenderContext,
        ch: char,
        x: f32,
        y_baseline: f32,
        weight: FontWeight,
        size_px: u16,
        scale: f32,
        color: [f32; 4],
    ) {
        if color[3] <= 0.001 {
            return;
        }
        let inv_scale = 1.0 / scale.max(1.0);
        let glyph = ctx.rasterize_glyph(weight, ch, size_px);
        if glyph.width > 0 && glyph.height > 0 {
            let gw = glyph.width as f32 * inv_scale;
            let gh = glyph.height as f32 * inv_scale;
            let gx = (x + glyph.xmin as f32 * inv_scale).round_to_grid(inv_scale);
            let gy = (y_baseline + glyph.top_y as f32 * inv_scale).round_to_grid(inv_scale);
            self.tex_items.push(TexBatchItem {
                tex_id: 0,
                instance: TexInstance {
                    rect: [gx, gy, gw, gh],
                    uv_rect: glyph.uv,
                    color,
                    params: [1.0, 0.0, gw, gh],
                },
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_text_shadowed(
        &mut self,
        ctx: &mut RenderContext,
        text: &str,
        x: f32,
        y_baseline: f32,
        weight: FontWeight,
        size_pt: f32,
        scale: f32,
        color: [f32; 4],
    ) -> f32 {
        if color[3] > 0.05 {
            self.push_text(
                ctx,
                text,
                x,
                y_baseline + 0.9,
                weight,
                size_pt,
                scale,
                [0.0, 0.0, 0.0, (color[3] * 0.42).min(0.45)],
            );
        }
        self.push_text(ctx, text, x, y_baseline, weight, size_pt, scale, color)
    }
}

trait GridSnap {
    fn round_to_grid(self, step: f32) -> f32;
}

impl GridSnap for f32 {
    fn round_to_grid(self, step: f32) -> f32 {
        (self / step).round() * step
    }
}

struct ThreadWake(Thread);

impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => thread::park(),
        }
    }
}

#[derive(Debug)]
struct RawDisplayBox(RawDisplayHandle);
unsafe impl Send for RawDisplayBox {}
unsafe impl Sync for RawDisplayBox {}

impl HasDisplayHandle for RawDisplayBox {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: Wayland connection lives for the entire lifetime of the application.
        Ok(unsafe { DisplayHandle::borrow_raw(self.0) })
    }
}

const ATLAS_SIZE: u32 = 1024;

struct GlyphAtlas {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    glyphs: HashMap<GlyphKey, CachedGlyph>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
}

impl GlyphAtlas {
    fn new(
        device: &wgpu::Device,
        tex_bgl: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wayfire-glass-glyph-atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wayfire-glass-glyph-atlas-bg"),
            layout: tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        });
        Self {
            texture,
            bind_group,
            glyphs: HashMap::with_capacity(256),
            cursor_x: 1,
            cursor_y: 1,
            row_height: 0,
        }
    }

    fn reset_packing(&mut self) {
        self.glyphs.clear();
        self.cursor_x = 1;
        self.cursor_y = 1;
        self.row_height = 0;
    }

    fn alloc(&mut self, w: u32, h: u32) -> (u32, u32) {
        let padded_w = w + 2;
        let padded_h = h + 2;
        if self.cursor_x + padded_w >= ATLAS_SIZE {
            self.cursor_x = 1;
            self.cursor_y += self.row_height + 2;
            self.row_height = 0;
        }
        if self.cursor_y + padded_h >= ATLAS_SIZE {
            self.reset_packing();
        }
        let pos = (self.cursor_x, self.cursor_y);
        self.cursor_x += padded_w;
        self.row_height = self.row_height.max(padded_h);
        pos
    }
}

enum FontBacking {
    Mmap(Mmap),
    Owned(Vec<u8>),
}

impl Deref for FontBacking {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            FontBacking::Mmap(m) => m,
            FontBacking::Owned(v) => v,
        }
    }
}

struct LazyFont {
    data: Arc<FontBacking>,
    units_per_em: f32,
    ascender: f32,
    descender: f32,
    ascii_advances: [u16; 128],
    fallback_advance: u16,
    unicode_advances: RefCell<HashMap<char, u16>>,
}

impl Clone for LazyFont {
    fn clone(&self) -> Self {
        Self {
            data: Arc::clone(&self.data),
            units_per_em: self.units_per_em,
            ascender: self.ascender,
            descender: self.descender,
            ascii_advances: self.ascii_advances,
            fallback_advance: self.fallback_advance,
            unicode_advances: RefCell::new(self.unicode_advances.borrow().clone()),
        }
    }
}

impl LazyFont {
    fn from_path(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let backing = match unsafe { Mmap::map(&file) } {
            Ok(mmap) => FontBacking::Mmap(mmap),
            Err(_) => FontBacking::Owned(std::fs::read(path).ok()?),
        };
        let face = Face::parse(&backing, 0).ok()?;
        let units_per_em = (face.units_per_em() as f32).max(1.0);
        let ascender = face.ascender() as f32;
        let descender = face.descender() as f32;
        let fallback_advance = (units_per_em * 0.45) as u16;
        let mut ascii_advances = [fallback_advance; 128];
        for (i, slot) in ascii_advances.iter_mut().enumerate() {
            let ch = i as u8 as char;
            if let Some(adv) = face.glyph_index(ch).and_then(|gid| face.glyph_hor_advance(gid)) {
                *slot = adv;
            }
        }
        Some(Self {
            data: Arc::new(backing),
            units_per_em,
            ascender,
            descender,
            ascii_advances,
            fallback_advance,
            unicode_advances: RefCell::new(HashMap::with_capacity(128)),
        })
    }

    fn hor_advance_units(&self, ch: char) -> u16 {
        let code = ch as u32;
        if code < 128 {
            return self.ascii_advances[code as usize];
        }
        if let Some(&cached) = self.unicode_advances.borrow().get(&ch) {
            return cached;
        }
        let face = self.face();
        let adv = face
            .glyph_index(ch)
            .and_then(|gid| face.glyph_hor_advance(gid))
            .unwrap_or(self.fallback_advance);
        self.unicode_advances.borrow_mut().insert(ch, adv);
        adv
    }

    fn face(&self) -> Face<'_> {
        Face::parse(&self.data, 0).expect("Validated font face")
    }
}

struct SkiaOutline {
    builder: PathBuilder,
    scale: f32,
}

impl OutlineBuilder for SkiaOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.builder.move_to(x * self.scale, -y * self.scale);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(x * self.scale, -y * self.scale);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.builder.quad_to(
            x1 * self.scale,
            -y1 * self.scale,
            x * self.scale,
            -y * self.scale,
        );
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.builder.cubic_to(
            x1 * self.scale,
            -y1 * self.scale,
            x2 * self.scale,
            -y2 * self.scale,
            x * self.scale,
            -y * self.scale,
        );
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

struct FontBank {
    regular: LazyFont,
    semibold: LazyFont,
    mono: LazyFont,
}

impl FontBank {
    fn load() -> Self {
        let load_first = |paths: &[&str], fallback: Option<&LazyFont>| -> LazyFont {
            for p in paths {
                let path = Path::new(p);
                if path.exists() {
                    if let Some(font) = LazyFont::from_path(path) {
                        return font;
                    }
                }
            }
            if let Some(f) = fallback {
                return f.clone();
            }
            panic!("No SF Pro or fallback sans-serif font found on system");
        };

        let regular = load_first(
            &[
                "/usr/share/fonts/apple-sf-fonts/SF-Pro-Text-Regular.otf",
                "/usr/share/fonts/apple-sf-fonts/SF-Pro-Display-Regular.otf",
                "/usr/share/fonts/inter/InterVariable.ttf",
                "/usr/share/fonts/inter/Inter.ttc",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
            ],
            None,
        );

        let semibold = load_first(
            &[
                "/usr/share/fonts/apple-sf-fonts/SF-Pro-Text-Semibold.otf",
                "/usr/share/fonts/apple-sf-fonts/SF-Pro-Text-Medium.otf",
                "/usr/share/fonts/apple-sf-fonts/SF-Pro-Display-Semibold.otf",
            ],
            Some(&regular),
        );

        let mono = load_first(
            &[
                "/usr/share/fonts/apple-sf-fonts/SF-Mono-Regular.otf",
                "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
            ],
            Some(&regular),
        );

        Self {
            regular,
            semibold,
            mono,
        }
    }

    fn get(&self, weight: FontWeight) -> &LazyFont {
        match weight {
            FontWeight::Regular => &self.regular,
            FontWeight::Semibold => &self.semibold,
            FontWeight::Mono => &self.mono,
        }
    }
}

struct GpuBackend {
    _adapter: wgpu::Adapter,
    adapter_name: String,
    adapter_backend: String,
    is_igpu: bool,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    present_mode: wgpu::PresentMode,
    globals_bgl: wgpu::BindGroupLayout,
    tex_bgl: wgpu::BindGroupLayout,
    shape_pipeline: wgpu::RenderPipeline,
    tex_pipeline: wgpu::RenderPipeline,
    quad_vb: wgpu::Buffer,
    shape_ib: wgpu::Buffer,
    shape_cap: usize,
    tex_ib: wgpu::Buffer,
    tex_cap: usize,
    icon_sampler: wgpu::Sampler,
    glyph_sampler: wgpu::Sampler,
    atlas: GlyphAtlas,
    tex_scratch: Vec<TexInstance>,
    runs_scratch: Vec<(u64, u32, u32)>,
}

pub struct RenderSurface {
    pub role: SurfaceRole,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    globals_buf: wgpu::Buffer,
    globals_bg: wgpu::BindGroup,
    pub logical_width: u32,
    pub logical_height: u32,
    pub scale: i32,
    configured: bool,
}

pub struct RenderContext {
    instance: wgpu::Instance,
    raw_display_handle: RawDisplayHandle,
    gpu: Option<GpuBackend>,
    fonts: FontBank,
    icons: HashMap<(String, String, u32), Arc<IconTexture>>,
    icons_by_id: HashMap<u64, Arc<IconTexture>>,
    next_icon_id: u64,
    surfaces: Vec<RenderSurface>,
}

impl RenderContext {
    pub fn new(raw_display_handle: RawDisplayHandle) -> Self {
        let backends = std::env::var("WAYFIRE_GLASS_BACKEND")
            .ok()
            .and_then(|v| match v.to_lowercase().as_str() {
                "gl" | "gles" => Some(wgpu::Backends::GL),
                "vulkan" | "vk" => Some(wgpu::Backends::VULKAN),
                _ => None,
            })
            // Default to Vulkan only so wgpu does not eagerly dlopen both Vulkan and GL/NVIDIA EGL drivers (+55 MB).
            .unwrap_or(wgpu::Backends::VULKAN);

        let mut desc =
            wgpu::InstanceDescriptor::new_with_display_handle(Box::new(RawDisplayBox(
                raw_display_handle,
            )));
        desc.backends = backends;
        desc.flags = wgpu::InstanceFlags::empty();

        let instance = wgpu::Instance::new(desc);
        let fonts = FontBank::load();

        Self {
            instance,
            raw_display_handle,
            gpu: None,
            fonts,
            icons: HashMap::new(),
            icons_by_id: HashMap::new(),
            next_icon_id: 1,
            surfaces: Vec::new(),
        }
    }

    pub fn measure_text(&self, text: &str, weight: FontWeight, size_pt: f32, scale: f32) -> TextMetrics {
        if text.is_empty() {
            return TextMetrics::default();
        }
        let scale = scale.max(1.0);
        let size_px = (size_pt * scale).round().clamp(6.0, 128.0);
        let font = self.fonts.get(weight);
        let px_scale = size_px / font.units_per_em;
        let inv_scale = 1.0 / scale;

        let mut width_units = 0u32;
        for ch in text.chars() {
            width_units += font.hor_advance_units(ch) as u32;
        }
        let ascent = font.ascender * px_scale * inv_scale;
        let height = (font.ascender - font.descender) * px_scale * inv_scale;

        TextMetrics {
            width: (width_units as f32 * px_scale) * inv_scale,
            height,
            ascent,
        }
    }

    pub fn mono_cell_metrics(&self, size_pt: f32, scale: f32) -> (f32, f32, f32) {
        let scale = scale.max(1.0);
        let size_px = (size_pt * scale).round().clamp(6.0, 128.0);
        let font = self.fonts.get(FontWeight::Mono);
        let px_scale = size_px / font.units_per_em;
        let inv_scale = 1.0 / scale;
        let adv_units = font.hor_advance_units('M');
        let cell_w = (adv_units as f32 * px_scale * inv_scale).max(5.0);
        let ascent = (font.ascender * px_scale * inv_scale).max(4.0);
        let line_h = ((font.ascender - font.descender) * px_scale * inv_scale * 1.12).max(cell_w * 1.6);
        (cell_w, line_h, ascent)
    }

    pub fn gpu_info(&self) -> (&str, &str, bool) {
        match &self.gpu {
            Some(g) => (&g.adapter_name, &g.adapter_backend, g.is_igpu),
            None => ("Initializing", "Vulkan", true),
        }
    }

    pub fn truncate_text(
        &self,
        text: &str,
        max_width: f32,
        weight: FontWeight,
        size_pt: f32,
        scale: f32,
    ) -> String {
        if max_width <= 8.0 || text.is_empty() {
            return String::new();
        }
        if self.measure_text(text, weight, size_pt, scale).width <= max_width {
            return text.to_string();
        }
        let scale = scale.max(1.0);
        let size_px = (size_pt * scale).round().clamp(6.0, 128.0);
        let font = self.fonts.get(weight);
        let px_scale = size_px / font.units_per_em;
        let inv_scale = 1.0 / scale;
        let ellip_w = self.measure_text("...", weight, size_pt, scale).width;

        let mut acc = String::new();
        let mut width = 0.0f32;
        for ch in text.chars() {
            let adv = font.hor_advance_units(ch) as f32 * px_scale * inv_scale;
            if width + adv + ellip_w > max_width {
                break;
            }
            width += adv;
            acc.push(ch);
        }
        acc.push_str("...");
        acc
    }

    fn init_gpu_for_surface(&mut self, compatible_surface: &wgpu::Surface<'_>) {
        if self.gpu.is_some() {
            return;
        }

        let adapter = block_on(self.instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: Some(compatible_surface),
            apply_limit_buckets: false,
        }))
        .expect("No suitable wgpu LowPower GPU adapter found for Wayland surface");

        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("wayfire-glass-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .expect("Failed to create wgpu Device");

        let caps = compatible_surface.get_capabilities(&adapter);
        let surface_format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .unwrap_or(caps.formats[0]);

        let alpha_mode = if caps
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Inherit) {
            wgpu::CompositeAlphaMode::Inherit
        } else {
            caps.alpha_modes[0]
        };

        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else if caps.present_modes.contains(&wgpu::PresentMode::Immediate) {
            wgpu::PresentMode::Immediate
        } else {
            wgpu::PresentMode::Fifo
        };

        let globals_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tex-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let shape_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shape-shader"),
            source: wgpu::ShaderSource::Wgsl(SHAPE_WGSL.into()),
        });
        let tex_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tex-shader"),
            source: wgpu::ShaderSource::Wgsl(TEX_WGSL.into()),
        });

        let premul_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };

        let quad_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<QuadVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 0,
                shader_location: 0,
            }],
        };

        let shape_instance_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<ShapeInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 32,
                    shader_location: 3,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 48,
                    shader_location: 4,
                },
            ],
        };

        let tex_instance_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<TexInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 32,
                    shader_location: 3,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 48,
                    shader_location: 4,
                },
            ],
        };

        let shape_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shape-pl"),
            bind_group_layouts: &[Some(&globals_bgl)],
            immediate_size: 0,
        });

        let tex_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tex-pl"),
            bind_group_layouts: &[Some(&globals_bgl), Some(&tex_bgl)],
            immediate_size: 0,
        });

        let shape_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shape-pipeline"),
            layout: Some(&shape_layout),
            vertex: wgpu::VertexState {
                module: &shape_shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(quad_layout.clone()), Some(shape_instance_layout)],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shape_shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(premul_blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let tex_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tex-pipeline"),
            layout: Some(&tex_layout),
            vertex: wgpu::VertexState {
                module: &tex_shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(quad_layout), Some(tex_instance_layout)],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &tex_shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(premul_blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let quad_vertices = [
            QuadVertex { pos: [0.0, 0.0] },
            QuadVertex { pos: [1.0, 0.0] },
            QuadVertex { pos: [0.0, 1.0] },
            QuadVertex { pos: [1.0, 1.0] },
        ];
        let quad_vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quad-vb"),
            contents: bytemuck::cast_slice(&quad_vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });

        let shape_cap = 128;
        let shape_ib = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shape-ib"),
            size: (shape_cap * std::mem::size_of::<ShapeInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let tex_cap = 512;
        let tex_ib = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tex-ib"),
            size: (tex_cap * std::mem::size_of::<TexInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let icon_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("icon-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let glyph_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("glyph-sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let atlas = GlyphAtlas::new(&device, &tex_bgl, &glyph_sampler);
        let info = adapter.get_info();
        let is_igpu = matches!(info.device_type, wgpu::DeviceType::IntegratedGpu)
            || info.name.to_lowercase().contains("radeon")
            || info.name.to_lowercase().contains("vega")
            || info.name.to_lowercase().contains("intel");
        let adapter_backend = format!("{:?}", info.backend);

        self.gpu = Some(GpuBackend {
            _adapter: adapter,
            adapter_name: info.name,
            adapter_backend,
            is_igpu,
            device,
            queue,
            surface_format,
            alpha_mode,
            present_mode,
            globals_bgl,
            tex_bgl,
            shape_pipeline,
            tex_pipeline,
            quad_vb,
            shape_ib,
            shape_cap,
            tex_ib,
            tex_cap,
            icon_sampler,
            glyph_sampler,
            atlas,
            tex_scratch: Vec::with_capacity(512),
            runs_scratch: Vec::with_capacity(32),
        });
    }

    /// Create or reconfigure a Wayland surface target for `role`.
    /// Safety: caller must drop via `destroy_surface(role)` BEFORE destroying the underlying `wl_surface`.
    pub unsafe fn configure_surface(
        &mut self,
        role: SurfaceRole,
        raw_window_handle: RawWindowHandle,
        logical_width: u32,
        logical_height: u32,
        scale: i32,
    ) {
        let scale = scale.max(1);
        let phys_w = (logical_width * scale as u32).max(1);
        let phys_h = (logical_height * scale as u32).max(1);

        if let Some(pos) = self.surfaces.iter().position(|s| s.role == role) {
            let gpu = self.gpu.as_ref().expect("GPU initialized");
            let surf = &mut self.surfaces[pos];
            let needs_reconfig = !surf.configured
                || surf.config.width != phys_w
                || surf.config.height != phys_h;
            surf.logical_width = logical_width;
            surf.logical_height = logical_height;
            surf.scale = scale;
            if needs_reconfig {
                surf.config.width = phys_w;
                surf.config.height = phys_h;
                surf.surface.configure(&gpu.device, &surf.config);
                surf.configured = true;
            }
            return;
        }

        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(self.raw_display_handle),
            raw_window_handle,
        };
        let surface = unsafe {
            self.instance
                .create_surface_unsafe(target)
                .expect("Failed to create wgpu Surface")
        };

        self.init_gpu_for_surface(&surface);
        let gpu = self.gpu.as_ref().unwrap();

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: gpu.surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: phys_w,
            height: phys_h,
            present_mode: gpu.present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: gpu.alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&gpu.device, &config);

        let globals = GlobalsUniform {
            screen_size: [logical_width as f32, logical_height as f32],
            scale: scale as f32,
            _pad: 0.0,
        };
        let globals_buf = gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("surface-globals"),
            contents: bytemuck::bytes_of(&globals),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let globals_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("surface-globals-bg"),
            layout: &gpu.globals_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals_buf.as_entire_binding(),
            }],
        });

        self.surfaces.push(RenderSurface {
            role,
            surface,
            config,
            globals_buf,
            globals_bg,
            logical_width,
            logical_height,
            scale,
            configured: true,
        });
    }

    pub fn destroy_surface(&mut self, role: SurfaceRole) {
        self.surfaces.retain(|s| s.role != role);
    }

    pub fn create_icon_texture(
        &mut self,
        width: u32,
        height: u32,
        premul_rgba: &[u8],
    ) -> Option<Arc<IconTexture>> {
        let gpu = self.gpu.as_ref()?;
        let w = width.max(1);
        let h = height.max(1);
        if premul_rgba.len() < (w * h * 4) as usize {
            return None;
        }

        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("app-icon-tex"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &premul_rgba[..(w * h * 4) as usize],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("app-icon-bg"),
            layout: &gpu.tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&gpu.icon_sampler),
                },
            ],
        });

        let id = self.next_icon_id;
        self.next_icon_id += 1;

        let icon = Arc::new(IconTexture {
            id,
            width: w,
            height: h,
            _texture: texture,
            bind_group,
        });
        self.icons_by_id.insert(id, Arc::clone(&icon));
        Some(icon)
    }

    pub fn get_or_upload_icon(
        &mut self,
        apps: &mut AppRegistry,
        icon_name: &str,
        app_label: &str,
        target_px: u32,
    ) -> Option<Arc<IconTexture>> {
        self.gpu.as_ref()?;
        let key = (
            icon_name.to_string(),
            app_label.to_string(),
            target_px.max(16),
        );
        if let Some(existing) = self.icons.get(&key) {
            return Some(Arc::clone(existing));
        }

        let bitmap = apps.get_icon_bitmap(icon_name, app_label, target_px.max(16));
        let icon = self.create_icon_texture(bitmap.width, bitmap.height, &bitmap.rgba)?;
        self.icons.insert(key, Arc::clone(&icon));
        Some(icon)
    }

    pub fn get_raw_icon(&self, key: &str, target_px: u32) -> Option<Arc<IconTexture>> {
        let k = (key.to_string(), String::new(), target_px.max(16));
        self.icons.get(&k).cloned()
    }

    pub fn replace_raw_icon(
        &mut self,
        key: &str,
        target_px: u32,
        width: u32,
        height: u32,
        premul_rgba: &[u8],
    ) -> Option<Arc<IconTexture>> {
        self.gpu.as_ref()?;
        let k = (key.to_string(), String::new(), target_px.max(16));
        if let Some(old) = self.icons.remove(&k) {
            self.icons_by_id.remove(&old.id);
        }
        let icon = self.create_icon_texture(width, height, premul_rgba)?;
        self.icons.insert(k, Arc::clone(&icon));
        Some(icon)
    }

    pub fn remove_raw_icon(&mut self, key: &str, target_px: u32) {
        let k = (key.to_string(), String::new(), target_px.max(16));
        if let Some(old) = self.icons.remove(&k) {
            self.icons_by_id.remove(&old.id);
        }
    }

    pub fn remove_texture_id(&mut self, id: u64) {
        self.icons_by_id.remove(&id);
    }

    /// Free transient launcher/settings icon textures when modals close so idle VRAM stays minimal.
    pub fn evict_icons_of_size(&mut self, target_px: u32) {
        let mut drop_ids = Vec::new();
        self.icons.retain(|(name, _, px), tex| {
            if !name.starts_with("tray:") && *px == target_px {
                drop_ids.push(tex.id);
                false
            } else {
                true
            }
        });
        for id in drop_ids {
            self.icons_by_id.remove(&id);
        }
    }

    fn rasterize_glyph(&mut self, weight: FontWeight, ch: char, size_px: u16) -> CachedGlyph {
        let key = GlyphKey {
            weight,
            ch,
            size_px,
        };
        if let Some(gpu) = self.gpu.as_ref() {
            if let Some(cached) = gpu.atlas.glyphs.get(&key) {
                return *cached;
            }
        } else {
            return CachedGlyph {
                uv: [0.0; 4],
                width: 0,
                height: 0,
                xmin: 0,
                top_y: 0,
                advance_px: size_px as f32 * 0.5,
            };
        }

        let font = self.fonts.get(weight);
        let face = font.face();
        let px_scale = size_px as f32 / font.units_per_em;
        let gid = face.glyph_index(ch);
        let advance_px = gid
            .and_then(|id| face.glyph_hor_advance(id))
            .map(|a| a as f32 * px_scale)
            .unwrap_or(size_px as f32 * 0.45);

        let mut out_bitmap: Option<(u32, u32, i32, i32, Vec<u8>)> = None;
        if let Some(gid) = gid {
            let mut outline = SkiaOutline {
                builder: PathBuilder::new(),
                scale: px_scale,
            };
            if face.outline_glyph(gid, &mut outline).is_some() {
                if let Some(path) = outline.builder.finish() {
                    let b = path.bounds();
                    if b.width() > 0.01 && b.height() > 0.01 {
                        let x0 = b.left().floor() as i32 - 1;
                        let y0 = b.top().floor() as i32 - 1;
                        let x1 = b.right().ceil() as i32 + 1;
                        let y1 = b.bottom().ceil() as i32 + 1;
                        let w = (x1 - x0).max(1) as u32;
                        let h = (y1 - y0).max(1) as u32;
                        if w < ATLAS_SIZE - 4 && h < ATLAS_SIZE - 4 {
                            if let Some(mut mask) = Mask::new(w, h) {
                                mask.fill_path(
                                    &path,
                                    FillRule::Winding,
                                    true,
                                    Transform::from_translate(-x0 as f32, -y0 as f32),
                                );
                                out_bitmap = Some((w, h, x0, y0, mask.data().to_vec()));
                            }
                        }
                    }
                }
            }
        }

        let gpu = self.gpu.as_mut().unwrap();
        let cached = if let Some((w, h, x0, y0, bitmap)) = out_bitmap {
            let (ax, ay) = gpu.atlas.alloc(w, h);
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &gpu.atlas.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: ax, y: ay, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &bitmap,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
            let inv = 1.0 / ATLAS_SIZE as f32;
            CachedGlyph {
                uv: [
                    ax as f32 * inv,
                    ay as f32 * inv,
                    (ax + w) as f32 * inv,
                    (ay + h) as f32 * inv,
                ],
                width: w,
                height: h,
                xmin: x0,
                top_y: y0,
                advance_px,
            }
        } else {
            CachedGlyph {
                uv: [0.0; 4],
                width: 0,
                height: 0,
                xmin: 0,
                top_y: 0,
                advance_px,
            }
        };

        gpu.atlas.glyphs.insert(key, cached);
        cached
    }

    pub fn render_surface(&mut self, role: SurfaceRole, draw: &DrawList) -> bool {
        let Some(surf_idx) = self.surfaces.iter().position(|s| s.role == role) else {
            return false;
        };
        if !self.surfaces[surf_idx].configured {
            return false;
        }
        let Some(gpu) = self.gpu.as_mut() else {
            return false;
        };

        // Ensure instance buffers fit
        if draw.shapes.len() > gpu.shape_cap {
            gpu.shape_cap = draw.shapes.len().next_power_of_two();
            gpu.shape_ib = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("shape-ib"),
                size: (gpu.shape_cap * std::mem::size_of::<ShapeInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }

        if draw.tex_items.len() > gpu.tex_cap {
            gpu.tex_cap = draw.tex_items.len().next_power_of_two();
            gpu.tex_ib = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("tex-ib"),
                size: (gpu.tex_cap * std::mem::size_of::<TexInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }

        let surf = &mut self.surfaces[surf_idx];
        let frame = match surf.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) => f,
            wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                surf.surface.configure(&gpu.device, &surf.config);
                match surf.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(f)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                    _ => return false,
                }
            }
            _ => return false,
        };

        let globals = GlobalsUniform {
            screen_size: [surf.logical_width as f32, surf.logical_height as f32],
            scale: surf.scale as f32,
            _pad: 0.0,
        };
        gpu.queue
            .write_buffer(&surf.globals_buf, 0, bytemuck::bytes_of(&globals));

        if !draw.shapes.is_empty() {
            gpu.queue
                .write_buffer(&gpu.shape_ib, 0, bytemuck::cast_slice(&draw.shapes));
        }

        // Batch contiguous same-tex runs using zero-alloc scratch buffers.
        gpu.tex_scratch.clear();
        gpu.runs_scratch.clear();
        for item in &draw.tex_items {
            let idx = gpu.tex_scratch.len() as u32;
            gpu.tex_scratch.push(item.instance);
            if let Some(last) = gpu.runs_scratch.last_mut() {
                if last.0 == item.tex_id && last.1 + last.2 == idx {
                    last.2 += 1;
                    continue;
                }
            }
            gpu.runs_scratch.push((item.tex_id, idx, 1));
        }
        if !gpu.tex_scratch.is_empty() {
            gpu.queue
                .write_buffer(&gpu.tex_ib, 0, bytemuck::cast_slice(&gpu.tex_scratch));
        }

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("wayfire-glass-encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wayfire-glass-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });

            if !draw.shapes.is_empty() {
                pass.set_pipeline(&gpu.shape_pipeline);
                pass.set_bind_group(0, &surf.globals_bg, &[]);
                pass.set_vertex_buffer(0, gpu.quad_vb.slice(..));
                pass.set_vertex_buffer(1, gpu.shape_ib.slice(..));
                pass.draw(0..4, 0..draw.shapes.len() as u32);
            }

            if !gpu.runs_scratch.is_empty() {
                pass.set_pipeline(&gpu.tex_pipeline);
                pass.set_bind_group(0, &surf.globals_bg, &[]);
                pass.set_vertex_buffer(0, gpu.quad_vb.slice(..));
                pass.set_vertex_buffer(1, gpu.tex_ib.slice(..));

                for &(tex_id, start, count) in &gpu.runs_scratch {
                    if tex_id == 0 {
                        pass.set_bind_group(1, &gpu.atlas.bind_group, &[]);
                        pass.draw(0..4, start..start + count);
                    } else if let Some(icon) = self.icons_by_id.get(&tex_id) {
                        pass.set_bind_group(1, &icon.bind_group, &[]);
                        pass.draw(0..4, start..start + count);
                    }
                }
            }
        }

        gpu.queue.submit(Some(encoder.finish()));
        gpu.queue.present(frame);
        true
    }
}

const SHAPE_WGSL: &str = r#"
struct Globals {
    screen_size: vec2<f32>,
    scale: f32,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> u_globals: Globals;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) fill_color: vec4<f32>,
    @location(3) border_color: vec4<f32>,
    @location(4) params: vec4<f32>,
};

@vertex
fn vs_main(
    @location(0) unit_pos: vec2<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) fill_color: vec4<f32>,
    @location(3) border_color: vec4<f32>,
    @location(4) params: vec4<f32>,
) -> VsOut {
    let pad = max(params.z, 1.5);
    let expanded_origin = rect.xy - vec2<f32>(pad);
    let expanded_size = rect.zw + vec2<f32>(pad * 2.0);
    let px = expanded_origin + unit_pos * expanded_size;

    let ndc_x = (px.x / max(u_globals.screen_size.x, 1.0)) * 2.0 - 1.0;
    let ndc_y = 1.0 - (px.y / max(u_globals.screen_size.y, 1.0)) * 2.0;

    var out: VsOut;
    out.pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.local_pos = px - rect.xy;
    out.size = rect.zw;
    out.fill_color = fill_color;
    out.border_color = border_color;
    out.params = params;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let half = in.size * 0.5;
    let p = in.local_pos - half;
    let r = min(in.params.x, min(half.x, half.y));
    let q = abs(p) - (half - vec2<f32>(r));
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;

    let feather = in.params.z;
    if (feather > 1.5) {
        let a = in.fill_color.a * (1.0 - smoothstep(-feather * 0.35, feather, d));
        return vec4<f32>(in.fill_color.rgb * a, a);
    }

    let aa = 0.75 / max(u_globals.scale, 1.0);
    let outer_mask = 1.0 - smoothstep(-aa, aa, d);
    let top_t = clamp(1.0 - in.local_pos.y / max(in.size.y, 1.0), 0.0, 1.0);
    let sheen_a = in.params.w * pow(top_t, 2.0);
    let eff_a = clamp(in.fill_color.a + sheen_a, 0.0, 1.0);
    let fc = vec4<f32>(in.fill_color.rgb * eff_a + vec3<f32>(sheen_a * 0.65), eff_a);

    let bw = in.params.y;
    var combined = fc;
    if (bw > 0.0 && in.border_color.a > 0.0) {
        let border_mask = smoothstep(-bw - aa, -bw + aa, d);
        let ba = in.border_color.a * border_mask;
        let bc = vec4<f32>(in.border_color.rgb * ba, ba);
        combined = bc + fc * (1.0 - bc.a);
    }

    return combined * outer_mask;
}
"#;

const TEX_WGSL: &str = r#"
struct Globals {
    screen_size: vec2<f32>,
    scale: f32,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> u_globals: Globals;
@group(1) @binding(0) var t_tex: texture_2d<f32>;
@group(1) @binding(1) var s_tex: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local_pos: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) params: vec4<f32>,
};

@vertex
fn vs_main(
    @location(0) unit_pos: vec2<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) uv_rect: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) params: vec4<f32>,
) -> VsOut {
    let px = rect.xy + unit_pos * rect.zw;
    let ndc_x = (px.x / max(u_globals.screen_size.x, 1.0)) * 2.0 - 1.0;
    let ndc_y = 1.0 - (px.y / max(u_globals.screen_size.y, 1.0)) * 2.0;

    var out: VsOut;
    out.pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.uv = mix(uv_rect.xy, uv_rect.zw, unit_pos);
    out.local_pos = unit_pos * rect.zw;
    out.color = color;
    out.params = params;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let texel = textureSample(t_tex, s_tex, in.uv);

    var mask = 1.0;
    let r_corner = in.params.y;
    if (r_corner > 0.5) {
        let size = in.params.zw;
        let half = size * 0.5;
        let p = in.local_pos - half;
        let r = min(r_corner, min(half.x, half.y));
        let q = abs(p) - (half - vec2<f32>(r));
        let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
        let aa = 0.75 / max(u_globals.scale, 1.0);
        mask = 1.0 - smoothstep(-aa, aa, d);
    }

    // mode == 1.0: R8 glyph coverage mask; mode == 0.0: premultiplied RGBA bitmap
    if (in.params.x > 0.5) {
        let a = in.color.a * texel.r * mask;
        return vec4<f32>(in.color.rgb * a, a);
    } else {
        let a = in.color.a * mask;
        return vec4<f32>(texel.rgb * in.color.rgb * a, texel.a * a);
    }
}
"#;
