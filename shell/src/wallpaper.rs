#![allow(dead_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use image::imageops::FilterType;
use image::GenericImageView;
use smithay_client_toolkit::reexports::calloop::channel as calloop_channel;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::anim::Spring;
use crate::config::{home_dir, WallpaperConfig};
use crate::ipc::{GlassRegion, WayfireIpc};
use crate::render::{
    DrawList, FontWeight, IconTexture, RenderContext, GLASS_ACTIVE_CAPSULE, GLASS_BORDER,
    GLASS_FILL, GLASS_HOVER_CAPSULE, GLASS_PANEL_FILL,
};
use crate::wayland::{SurfaceRole, WaylandAppState};

pub const WALLPAPER_APP_ID: &str = "wayfire-glass-wallpapers";
pub const WALLPAPER_WIDTH: u32 = 900;
pub const WALLPAPER_HEIGHT: u32 = 570;

const MARGIN: f32 = 14.0;
const CARD_RADIUS: f32 = 22.0;
const THUMB_W: u32 = 236;
const THUMB_H: u32 = 136;
const PREVIEW_W: u32 = 540;
const PREVIEW_H: u32 = 310;

#[derive(Debug, Clone)]
pub enum WallpaperWorkerEvent {
    ThumbnailReady {
        path: PathBuf,
        orig_w: u32,
        orig_h: u32,
        thumb_w: u32,
        thumb_h: u32,
        premul_rgba: Vec<u8>,
        is_large_preview: bool,
    },
    FilePicked(PathBuf),
}

#[derive(Clone)]
pub struct WallpaperEntry {
    pub path: PathBuf,
    pub name: String,
    pub orig_w: u32,
    pub orig_h: u32,
    pub thumb_tex: Option<std::sync::Arc<IconTexture>>,
    pub thumb_requested: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WallHit {
    Close,
    SelectCard(usize),
    ApplySelected,
    OpenFolder,
    PickCustomFile,
}

#[derive(Debug)]
struct HitZone {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    action: WallHit,
}

pub struct WallpaperApplier {
    daemon_child: Option<Child>,
    last_swaybg_pid: Option<u32>,
    last_applied: Option<PathBuf>,
}

impl WallpaperApplier {
    pub fn new() -> Self {
        Self {
            daemon_child: None,
            last_swaybg_pid: None,
            last_applied: None,
        }
    }

    pub fn restore_or_default(&mut self, cfg: &WallpaperConfig) {
        if let Some(p) = &cfg.current_path {
            let path = PathBuf::from(p);
            if path.is_file() {
                self.apply(&path, false);
                return;
            }
        }
        let default_wall = home_dir().join("wayfire-glass-shell/assets/wallpaper.png");
        if default_wall.is_file() {
            self.apply(&default_wall, false);
        }
    }

    pub fn apply(&mut self, image_path: &Path, with_fade: bool) {
        if !image_path.is_file() {
            return;
        }
        let abs = fs::canonicalize(image_path).unwrap_or_else(|_| image_path.to_path_buf());
        self.last_applied = Some(abs.clone());

        let tool = if command_exists("awww") {
            Some(("awww", "awww-daemon"))
        } else if command_exists("swww") {
            Some(("swww", "swww-daemon"))
        } else {
            None
        };

        if let Some((cli, daemon)) = tool {
            let daemon_alive = Command::new(cli)
                .arg("query")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !daemon_alive {
                if let Ok(child) = Command::new(daemon)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    self.daemon_child = Some(child);
                }
            }

            let cli_bin = cli.to_string();
            let target = abs.clone();
            let old_swaybg = self.last_swaybg_pid.take();
            thread::spawn(move || {
                for attempt in 0..8 {
                    let mut cmd = Command::new(&cli_bin);
                    cmd.arg("img").arg(&target).arg("--resize").arg("crop");
                    if with_fade {
                        cmd.arg("--transition-type")
                            .arg("fade")
                            .arg("--transition-fps")
                            .arg("60")
                            .arg("--transition-duration")
                            .arg("0.85");
                    } else {
                        cmd.arg("--transition-type").arg("none");
                    }
                    let status = cmd
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    if status.as_ref().is_ok_and(|s| s.success()) {
                        thread::sleep(Duration::from_millis(320));
                        cleanup_swaybg(old_swaybg);
                        return;
                    }
                    if attempt < 7 {
                        thread::sleep(Duration::from_millis(80));
                    }
                }
            });
            return;
        }

        // Smooth dual-instance swaybg fallback (spawn new first, terminate previous after map)
        if let Ok(child) = Command::new("swaybg")
            .arg("-i")
            .arg(&abs)
            .arg("-m")
            .arg("fill")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let new_pid = child.id();
            let prev_pid = self.last_swaybg_pid.replace(new_pid);
            std::mem::forget(child);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(420));
                if let Some(p) = prev_pid {
                    unsafe {
                        libc::kill(p as i32, libc::SIGTERM);
                    }
                }
                cleanup_other_swaybg(new_pid);
            });
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(mut c) = self.daemon_child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub enum WallpaperAction {
    Close,
    Applied(PathBuf),
}

pub struct WallpaperPicker {
    pub open: bool,
    pub dirty: bool,
    surface_w: u32,
    surface_h: u32,
    scale: i32,
    appear_spring: Spring,
    pub entries: Vec<WallpaperEntry>,
    pub selected: usize,
    scroll_px: f32,
    hovered_pos: Option<(f64, f64)>,
    hovered_hit_idx: Option<usize>,
    hits: Vec<HitZone>,
    preview_path: Option<PathBuf>,
    preview_tex: Option<std::sync::Arc<IconTexture>>,
    preview_dim: (u32, u32),
    current_folder: PathBuf,
    status_hint: String,
    job_tx: Sender<ThumbJob>,
    event_rx: Option<calloop_channel::Channel<WallpaperWorkerEvent>>,
    event_tx: calloop_channel::Sender<WallpaperWorkerEvent>,
}

enum ThumbJob {
    Thumb { path: PathBuf, w: u32, h: u32, is_large: bool },
}

impl WallpaperPicker {
    pub fn new(initial_folder: &str) -> Self {
        let (job_tx, job_rx) = mpsc::channel::<ThumbJob>();
        let (event_tx, event_rx) = calloop_channel::channel::<WallpaperWorkerEvent>();

        let worker_tx = event_tx.clone();
        thread::spawn(move || thumb_worker_loop(job_rx, worker_tx));

        Self {
            open: false,
            dirty: false,
            surface_w: WALLPAPER_WIDTH,
            surface_h: WALLPAPER_HEIGHT,
            scale: 1,
            appear_spring: Spring::modal(0.0),
            entries: Vec::new(),
            selected: 0,
            scroll_px: 0.0,
            hovered_pos: None,
            hovered_hit_idx: None,
            hits: Vec::new(),
            preview_path: None,
            preview_tex: None,
            preview_dim: (0, 0),
            current_folder: PathBuf::from(initial_folder),
            status_hint: String::new(),
            job_tx,
            event_rx: Some(event_rx),
            event_tx,
        }
    }

    pub fn take_event_rx(&mut self) -> Option<calloop_channel::Channel<WallpaperWorkerEvent>> {
        self.event_rx.take()
    }

    pub fn retune_springs(&mut self, stiffness: f32, damping: f32) {
        self.appear_spring.retune(stiffness, damping);
    }

    pub fn toggle(&mut self, wayland: &mut WaylandAppState, renderer: &mut RenderContext, folder: &str, active_path: Option<&str>) {
        if self.open {
            self.close(wayland, renderer);
        } else {
            self.open_window(wayland, folder, active_path);
        }
    }

    pub fn open_window(&mut self, wayland: &mut WaylandAppState, folder: &str, active_path: Option<&str>) {
        if self.open {
            return;
        }
        self.open = true;
        self.dirty = true;
        self.scroll_px = 0.0;
        self.status_hint.clear();
        self.appear_spring.snap(0.0);
        self.appear_spring.set_target(1.0);
        self.scan_folder(Path::new(folder), active_path);

        wayland.create_layer_surface(
            SurfaceRole::Wallpaper,
            Layer::Overlay,
            WALLPAPER_APP_ID,
            Anchor::empty(),
            (WALLPAPER_WIDTH, WALLPAPER_HEIGHT),
            0,
            (0, 0, 0, 0),
            KeyboardInteractivity::Exclusive,
        );
    }

    pub fn close(&mut self, wayland: &mut WaylandAppState, renderer: &mut RenderContext) {
        if !self.open {
            return;
        }
        self.open = false;
        self.dirty = false;
        self.hits.clear();
        // Release GPU thumbnail textures cleanly so idle memory remains minimal
        for entry in &mut self.entries {
            if let Some(tex) = entry.thumb_tex.take() {
                renderer.remove_texture_id(tex.id);
            }
            entry.thumb_requested = false;
        }
        if let Some(tex) = self.preview_tex.take() {
            renderer.remove_texture_id(tex.id);
        }
        self.preview_path = None;
        renderer.destroy_surface(SurfaceRole::Wallpaper);
        wayland.destroy_layer_surface(SurfaceRole::Wallpaper);
    }

    pub fn on_configured(&mut self, width: u32, height: u32, scale: i32, ipc: &mut WayfireIpc) {
        self.surface_w = width.max(640);
        self.surface_h = height.max(420);
        self.scale = scale.max(1);
        self.dirty = true;
        let card_w = (self.surface_w as f32 - MARGIN * 2.0).max(200.0);
        let card_h = (self.surface_h as f32 - MARGIN * 2.0).max(200.0);
        ipc.set_glass_region(
            WALLPAPER_APP_ID,
            GlassRegion {
                x: MARGIN as f64,
                y: MARGIN as f64,
                width: card_w as f64,
                height: card_h as f64,
                corner_radius: CARD_RADIUS as f64,
            },
        );
    }

    pub fn scan_folder(&mut self, folder: &Path, active_path: Option<&str>) {
        self.current_folder = expand_folder_path(folder);
        ensure_wallpapers_seeded(&self.current_folder);

        let mut files = collect_image_files(&self.current_folder);
        files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

        self.entries.clear();
        let mut selected = 0usize;
        let active_canon = active_path
            .map(PathBuf::from)
            .and_then(|p| fs::canonicalize(&p).ok().or(Some(p)));

        for (idx, path) in files.into_iter().enumerate() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Wallpaper".to_string());
            let (orig_w, orig_h) = image::image_dimensions(&path).unwrap_or((0, 0));
            if let Some(ref ac) = active_canon {
                if fs::canonicalize(&path).ok().as_ref() == Some(ac) || path == *ac {
                    selected = idx;
                }
            }
            self.entries.push(WallpaperEntry {
                path,
                name,
                orig_w,
                orig_h,
                thumb_tex: None,
                thumb_requested: false,
            });
        }
        self.selected = selected.min(self.entries.len().saturating_sub(1));
        self.request_large_preview();
        self.dirty = true;
    }

    fn request_large_preview(&mut self) {
        let Some(entry) = self.entries.get(self.selected) else {
            return;
        };
        if self.preview_path.as_ref() == Some(&entry.path) {
            return;
        }
        self.preview_path = Some(entry.path.clone());
        let _ = self.job_tx.send(ThumbJob::Thumb {
            path: entry.path.clone(),
            w: PREVIEW_W,
            h: PREVIEW_H,
            is_large: true,
        });
    }

    pub fn handle_worker_event(
        &mut self,
        ev: WallpaperWorkerEvent,
        renderer: &mut RenderContext,
    ) -> Option<PathBuf> {
        match ev {
            WallpaperWorkerEvent::ThumbnailReady {
                path,
                orig_w,
                orig_h,
                thumb_w,
                thumb_h,
                premul_rgba,
                is_large_preview,
            } => {
                if is_large_preview {
                    if self.preview_path.as_ref() == Some(&path) {
                        if let Some(old) = self.preview_tex.take() {
                            renderer.remove_texture_id(old.id);
                        }
                        self.preview_tex = renderer.create_icon_texture(thumb_w, thumb_h, &premul_rgba);
                        self.preview_dim = (orig_w, orig_h);
                        self.dirty = true;
                    }
                } else if let Some(entry) = self.entries.iter_mut().find(|e| e.path == path) {
                    if orig_w > 0 && orig_h > 0 {
                        entry.orig_w = orig_w;
                        entry.orig_h = orig_h;
                    }
                    if let Some(old) = entry.thumb_tex.take() {
                        renderer.remove_texture_id(old.id);
                    }
                    entry.thumb_tex = renderer.create_icon_texture(thumb_w, thumb_h, &premul_rgba);
                    self.dirty = true;
                }
                None
            }
            WallpaperWorkerEvent::FilePicked(picked) => {
                if picked.is_file() {
                    let target_dir = self.current_folder.clone();
                    let _ = fs::create_dir_all(&target_dir);
                    let dest = if picked.parent() == Some(target_dir.as_path()) {
                        picked.clone()
                    } else if let Some(fname) = picked.file_name() {
                        let d = target_dir.join(fname);
                        if fs::copy(&picked, &d).is_ok() {
                            d
                        } else {
                            picked.clone()
                        }
                    } else {
                        picked.clone()
                    };
                    let dest_str = dest.to_string_lossy().into_owned();
                    self.scan_folder(&target_dir, Some(&dest_str));
                    self.status_hint = "Выбран свой файл".to_string();
                    self.dirty = true;
                    return Some(dest);
                }
                None
            }
        }
    }

    pub fn tick(&mut self, dt_secs: f32) -> bool {
        if !self.open {
            return false;
        }
        if self.appear_spring.step(dt_secs) {
            self.dirty = true;
        }
        self.dirty || self.needs_animation()
    }

    pub fn needs_animation(&self) -> bool {
        self.open && !self.appear_spring.is_settled()
    }

    pub fn on_pointer_motion(&mut self, x: f64, y: f64) {
        self.hovered_pos = Some((x, y));
        let px = x as f32;
        let py = y as f32;
        let next_hit = self
            .hits
            .iter()
            .rposition(|h| px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h);
        if next_hit != self.hovered_hit_idx {
            self.hovered_hit_idx = next_hit;
            self.dirty = true;
        }
    }

    pub fn on_pointer_leave(&mut self) {
        self.hovered_pos = None;
        if self.hovered_hit_idx.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn on_pointer_axis(&mut self, delta_y: f64) {
        let rows = (self.entries.len() + 1) / 2;
        let max_scroll = ((rows as f32) * 184.0 - 440.0).max(0.0);
        self.scroll_px = (self.scroll_px + delta_y as f32).clamp(0.0, max_scroll);
        self.dirty = true;
    }

    pub fn on_pointer_button(&mut self, x: f64, y: f64, button: u32, pressed: bool) -> Option<WallpaperAction> {
        if !pressed || button != 0x110 {
            return None;
        }
        let px = x as f32;
        let py = y as f32;
        if let Some(hit) = self
            .hits
            .iter()
            .rev()
            .find(|h| px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h)
            .map(|h| h.action)
        {
            return self.activate_hit(hit);
        }
        None
    }

    fn activate_hit(&mut self, hit: WallHit) -> Option<WallpaperAction> {
        match hit {
            WallHit::Close => Some(WallpaperAction::Close),
            WallHit::SelectCard(idx) => {
                if idx < self.entries.len() {
                    let already = self.selected == idx;
                    self.selected = idx;
                    self.request_large_preview();
                    self.dirty = true;
                    if already {
                        let p = self.entries[idx].path.clone();
                        self.status_hint = "Обои применены".to_string();
                        return Some(WallpaperAction::Applied(p));
                    }
                }
                None
            }
            WallHit::ApplySelected => {
                if let Some(e) = self.entries.get(self.selected) {
                    self.status_hint = "Обои применены".to_string();
                    self.dirty = true;
                    return Some(WallpaperAction::Applied(e.path.clone()));
                }
                None
            }
            WallHit::OpenFolder => {
                let dir = self.current_folder.clone();
                let _ = fs::create_dir_all(&dir);
                let _ = Command::new("xdg-open")
                    .arg(&dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                self.status_hint = "Папка открыта".to_string();
                self.dirty = true;
                None
            }
            WallHit::PickCustomFile => {
                let tx = self.event_tx.clone();
                let start_dir = self.current_folder.clone();
                thread::spawn(move || {
                    if let Some(chosen) = spawn_native_file_dialog(&start_dir) {
                        let _ = tx.send(WallpaperWorkerEvent::FilePicked(chosen));
                    }
                });
                self.status_hint = "Ожидание выбора файла...".to_string();
                self.dirty = true;
                None
            }
        }
    }

    pub fn on_key_press(&mut self, keysym: Keysym) -> Option<WallpaperAction> {
        match keysym {
            Keysym::Escape => Some(WallpaperAction::Close),
            Keysym::Return | Keysym::KP_Enter => {
                self.entries.get(self.selected).map(|e| {
                    self.status_hint = "Обои применены".to_string();
                    self.dirty = true;
                    WallpaperAction::Applied(e.path.clone())
                })
            }
            Keysym::Right => {
                if !self.entries.is_empty() && self.selected + 1 < self.entries.len() {
                    self.selected += 1;
                    self.ensure_selected_visible();
                    self.request_large_preview();
                    self.dirty = true;
                }
                None
            }
            Keysym::Left => {
                if self.selected > 0 {
                    self.selected -= 1;
                    self.ensure_selected_visible();
                    self.request_large_preview();
                    self.dirty = true;
                }
                None
            }
            Keysym::Down => {
                if self.selected + 2 < self.entries.len() {
                    self.selected += 2;
                    self.ensure_selected_visible();
                    self.request_large_preview();
                    self.dirty = true;
                }
                None
            }
            Keysym::Up => {
                if self.selected >= 2 {
                    self.selected -= 2;
                    self.ensure_selected_visible();
                    self.request_large_preview();
                    self.dirty = true;
                }
                None
            }
            _ => None,
        }
    }

    fn ensure_selected_visible(&mut self) {
        let row = self.selected / 2;
        let card_top = row as f32 * 184.0;
        let card_bot = card_top + 174.0;
        if card_top < self.scroll_px {
            self.scroll_px = card_top;
        } else if card_bot > self.scroll_px + 440.0 {
            self.scroll_px = card_bot - 440.0;
        }
    }

    pub fn build_draw_list(&mut self, ctx: &mut RenderContext, draw: &mut DrawList) {
        draw.clear();
        self.hits.clear();
        if !self.open {
            return;
        }

        let p = self.appear_spring.value.clamp(0.0, 1.05);
        let alpha = p.clamp(0.0, 1.0);
        let ui_scale = 0.95 + 0.05 * p;
        let scale = self.scale.max(1) as f32;

        let base_w = self.surface_w as f32 - MARGIN * 2.0;
        let base_h = self.surface_h as f32 - MARGIN * 2.0;
        let w = base_w * ui_scale;
        let h = base_h * ui_scale;
        let x = MARGIN + (base_w - w) * 0.5;
        let y = MARGIN + (base_h - h) * 0.5;

        draw.push_soft_shadow(x + 2.0, y + 6.0, w - 4.0, h - 2.0, CARD_RADIUS, 14.0, [0.0, 0.0, 0.0, 0.28 * alpha]);
        draw.push_rounded_rect_glass(
            x,
            y,
            w,
            h,
            CARD_RADIUS,
            [GLASS_PANEL_FILL[0], GLASS_PANEL_FILL[1], GLASS_PANEL_FILL[2], GLASS_PANEL_FILL[3] * alpha],
            [GLASS_BORDER[0], GLASS_BORDER[1], GLASS_BORDER[2], GLASS_BORDER[3] * alpha],
            1.1,
            0.055 * alpha,
        );

        // Header bar
        draw.push_text_shadowed(
            ctx,
            "Обои рабочего стола",
            x + 20.0,
            y + 30.0,
            FontWeight::Semibold,
            15.0,
            scale,
            [0.97, 0.98, 1.0, 0.96 * alpha],
        );
        let count_s = format!("{} изображений", self.entries.len());
        let cm = ctx.measure_text(&count_s, FontWeight::Regular, 11.5, scale);
        draw.push_text_shadowed(
            ctx,
            &count_s,
            x + w - 96.0 - cm.width,
            y + 29.0,
            FontWeight::Regular,
            11.5,
            scale,
            [0.78, 0.80, 0.85, 0.82 * alpha],
        );
        self.push_btn(ctx, draw, x + w - 82.0, y + 12.0, 64.0, 26.0, "Esc", alpha, false, scale, WallHit::Close);
        draw.push_rect(x + 14.0, y + 48.0, w - 28.0, 1.0, [1.0, 1.0, 1.0, 0.14 * alpha]);

        let body_y = y + 58.0;
        let body_h = h - 72.0;
        let grid_w = (w * 0.56).round();
        let right_x = x + grid_w + 18.0;
        let right_w = x + w - 18.0 - right_x;

        // Left scrollable grid (2 columns)
        let card_gap = 12.0;
        let card_w = ((grid_w - 30.0 - card_gap) * 0.5).floor();
        let card_h = 172.0;
        let grid_left = x + 16.0;

        for idx in 0..self.entries.len() {
            let col = (idx % 2) as f32;
            let row = (idx / 2) as f32;
            let cx = grid_left + col * (card_w + card_gap);
            let cy = body_y + row * (card_h + 12.0) - self.scroll_px;
            if cy + card_h < body_y || cy > body_y + body_h {
                continue;
            }

            // Enqueue lazy background thumbnail generation for visible cards
            if !self.entries[idx].thumb_requested {
                self.entries[idx].thumb_requested = true;
                let _ = self.job_tx.send(ThumbJob::Thumb {
                    path: self.entries[idx].path.clone(),
                    w: THUMB_W,
                    h: THUMB_H,
                    is_large: false,
                });
            }

            let is_sel = idx == self.selected;
            let is_hov = self.is_hovered(cx, cy, card_w, card_h);
            let fill = if is_sel {
                [GLASS_ACTIVE_CAPSULE[0], GLASS_ACTIVE_CAPSULE[1], GLASS_ACTIVE_CAPSULE[2], GLASS_ACTIVE_CAPSULE[3] * alpha]
            } else if is_hov {
                [GLASS_HOVER_CAPSULE[0], GLASS_HOVER_CAPSULE[1], GLASS_HOVER_CAPSULE[2], GLASS_HOVER_CAPSULE[3] * alpha]
            } else {
                [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha]
            };
            let border = if is_sel {
                [1.0, 1.0, 1.0, 0.52 * alpha]
            } else {
                [GLASS_BORDER[0], GLASS_BORDER[1], GLASS_BORDER[2], 0.16 * alpha]
            };
            draw.push_rounded_rect_bordered(cx, cy, card_w, card_h, 14.0, fill, border, if is_sel { 1.3 } else { 1.0 });

            let img_pad = 7.0;
            let iw = card_w - img_pad * 2.0;
            let ih = 114.0;
            if let Some(tex) = &self.entries[idx].thumb_tex {
                draw.push_icon(tex, cx + img_pad, cy + img_pad, iw, ih, alpha, 10.0);
            } else {
                draw.push_rounded_rect(cx + img_pad, cy + img_pad, iw, ih, 10.0, [1.0, 1.0, 1.0, 0.05 * alpha]);
            }

            let title = ctx.truncate_text(&self.entries[idx].name, card_w - 16.0, FontWeight::Semibold, 11.5, scale);
            draw.push_text_shadowed(ctx, &title, cx + 9.0, cy + 139.0, FontWeight::Semibold, 11.5, scale, [0.97, 0.98, 1.0, 0.96 * alpha]);
            let dim_str = if self.entries[idx].orig_w > 0 {
                format!("{} × {}", self.entries[idx].orig_w, self.entries[idx].orig_h)
            } else {
                "Изображение".to_string()
            };
            draw.push_text_shadowed(ctx, &dim_str, cx + 9.0, cy + 157.0, FontWeight::Regular, 10.2, scale, [0.78, 0.80, 0.86, 0.84 * alpha]);

            self.hits.push(HitZone {
                x: cx,
                y: cy.max(body_y),
                w: card_w,
                h: (cy + card_h).min(body_y + body_h) - cy.max(body_y),
                action: WallHit::SelectCard(idx),
            });
        }

        // Right large live preview & action buttons
        draw.push_rounded_rect_bordered(
            right_x,
            body_y,
            right_w,
            body_h,
            16.0,
            [1.0, 1.0, 1.0, 0.04 * alpha],
            [1.0, 1.0, 1.0, 0.16 * alpha],
            1.0,
        );

        let pv_pad = 12.0;
        let pv_w = right_w - pv_pad * 2.0;
        let pv_h = 206.0;
        if let Some(tex) = &self.preview_tex {
            draw.push_icon(tex, right_x + pv_pad, body_y + pv_pad, pv_w, pv_h, alpha, 12.0);
        } else {
            draw.push_rounded_rect(right_x + pv_pad, body_y + pv_pad, pv_w, pv_h, 12.0, [1.0, 1.0, 1.0, 0.06 * alpha]);
        }

        if let Some(sel) = self.entries.get(self.selected) {
            let name = ctx.truncate_text(&sel.name, pv_w, FontWeight::Semibold, 14.0, scale);
            draw.push_text_shadowed(ctx, &name, right_x + pv_pad, body_y + pv_h + 36.0, FontWeight::Semibold, 14.0, scale, [0.98, 0.98, 1.0, 0.98 * alpha]);
            let meta = if sel.orig_w > 0 {
                format!("Разрешение: {} × {} px", sel.orig_w, sel.orig_h)
            } else {
                sel.path.to_string_lossy().into_owned()
            };
            draw.push_text_shadowed(ctx, &meta, right_x + pv_pad, body_y + pv_h + 57.0, FontWeight::Regular, 11.5, scale, [0.80, 0.82, 0.87, 0.86 * alpha]);
        }

        if !self.status_hint.is_empty() {
            draw.push_text_shadowed(ctx, &self.status_hint, right_x + pv_pad, body_y + pv_h + 82.0, FontWeight::Regular, 11.5, scale, [0.85, 0.94, 0.88, 0.90 * alpha]);
        }

        let btn_y1 = body_y + body_h - 94.0;
        let btn_y2 = body_y + body_h - 48.0;
        let half_bw = ((right_w - pv_pad * 2.0 - 10.0) * 0.5).floor();
        self.push_btn(ctx, draw, right_x + pv_pad, btn_y1, pv_w, 36.0, "Применить обои (Enter)", alpha, true, scale, WallHit::ApplySelected);
        self.push_btn(ctx, draw, right_x + pv_pad, btn_y2, half_bw, 34.0, "Открыть папку", alpha, false, scale, WallHit::OpenFolder);
        self.push_btn(ctx, draw, right_x + pv_pad + half_bw + 10.0, btn_y2, half_bw, 34.0, "Выбрать свой файл", alpha, false, scale, WallHit::PickCustomFile);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_btn(
        &mut self,
        ctx: &mut RenderContext,
        draw: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        alpha: f32,
        primary: bool,
        scale: f32,
        action: WallHit,
    ) {
        let hov = self.is_hovered(x, y, w, h);
        let fill_a = if primary {
            if hov { 0.24 } else { 0.16 }
        } else if hov {
            0.14
        } else {
            0.07
        };
        draw.push_rounded_rect_bordered(
            x,
            y,
            w,
            h,
            h * 0.38,
            [1.0, 1.0, 1.0, fill_a * alpha],
            [1.0, 1.0, 1.0, if primary { 0.36 } else { 0.20 } * alpha],
            1.0,
        );
        let tm = ctx.measure_text(label, FontWeight::Semibold, 12.0, scale);
        let tx = x + (w - tm.width) * 0.5;
        let ty = y + (h + tm.ascent) * 0.5 - 2.0;
        draw.push_text_shadowed(ctx, label, tx, ty, FontWeight::Semibold, 12.0, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        self.hits.push(HitZone { x, y, w, h, action });
    }

    fn is_hovered(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.hovered_pos
            .is_some_and(|(px, py)| px as f32 >= x && px as f32 <= x + w && py as f32 >= y && py as f32 <= y + h)
    }
}

pub fn expand_folder_path(folder: &Path) -> PathBuf {
    let raw = folder.to_string_lossy();
    if let Some(rest) = raw.strip_prefix("~/") {
        home_dir().join(rest)
    } else if raw == "~" {
        home_dir()
    } else {
        folder.to_path_buf()
    }
}

pub fn collect_image_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_supported_image(p))
        .collect()
}

fn is_supported_image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp"
    )
}

fn ensure_wallpapers_seeded(dest_dir: &Path) {
    let _ = fs::create_dir_all(dest_dir);
    if !collect_image_files(dest_dir).is_empty() {
        return;
    }

    let search_dirs = [
        PathBuf::from("/usr/share/backgrounds"),
        PathBuf::from("/usr/share/wallpapers/cachyos-wallpapers"),
        home_dir().join("wayfire-glass-shell/assets"),
    ];
    let mut copied = 0usize;
    let mut stack = search_dirs.to_vec();
    let mut seen = HashSet::new();
    while let Some(dir) = stack.pop() {
        if !seen.insert(dir.clone()) || !dir.is_dir() {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() && is_supported_image(&p) {
                if let Some(name) = p.file_name() {
                    let target = dest_dir.join(name);
                    if !target.exists() && fs::copy(&p, &target).is_ok() {
                        copied += 1;
                        if copied >= 12 {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn thumb_worker_loop(rx: Receiver<ThumbJob>, tx: calloop_channel::Sender<WallpaperWorkerEvent>) {
    let cache_dir = home_dir().join(".cache/glass-shell/wallpapers");
    let _ = fs::create_dir_all(&cache_dir);

    while let Ok(job) = rx.recv() {
        let ThumbJob::Thumb { path, w, h, is_large } = job;
        let cache_file = cache_path_for(&cache_dir, &path, w, h);
        if let Some((orig_w, orig_h, tw, th, rgba)) = read_cached_thumb(&cache_file) {
            let _ = tx.send(WallpaperWorkerEvent::ThumbnailReady {
                path,
                orig_w,
                orig_h,
                thumb_w: tw,
                thumb_h: th,
                premul_rgba: rgba,
                is_large_preview: is_large,
            });
            continue;
        }

        if let Ok(img) = image::open(&path) {
            let (orig_w, orig_h) = img.dimensions();
            let resized = img.resize_to_fill(w, h, FilterType::Triangle);
            let (tw, th) = resized.dimensions();
            let mut raw = resized.into_rgba8().into_raw();
            premultiply_rgba(&mut raw);
            let _ = write_cached_thumb(&cache_file, orig_w, orig_h, tw, th, &raw);
            let _ = tx.send(WallpaperWorkerEvent::ThumbnailReady {
                path,
                orig_w,
                orig_h,
                thumb_w: tw,
                thumb_h: th,
                premul_rgba: raw,
                is_large_preview: is_large,
            });
        }
    }
}

fn premultiply_rgba(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a < 255 {
            px[0] = ((px[0] as u16 * a) / 255) as u8;
            px[1] = ((px[1] as u16 * a) / 255) as u8;
            px[2] = ((px[2] as u16 * a) / 255) as u8;
        }
    }
}

fn cache_path_for(cache_dir: &Path, path: &Path, w: u32, h: u32) -> PathBuf {
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in path.to_string_lossy().as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^= mtime.wrapping_mul(0x9e3779b97f4a7c15);
    hash ^= ((w as u64) << 32) | (h as u64);
    cache_dir.join(format!("{hash:016x}_{w}x{h}.raw"))
}

fn read_cached_thumb(path: &Path) -> Option<(u32, u32, u32, u32, Vec<u8>)> {
    let data = fs::read(path).ok()?;
    if data.len() < 16 {
        return None;
    }
    let orig_w = u32::from_le_bytes(data[0..4].try_into().ok()?);
    let orig_h = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let tw = u32::from_le_bytes(data[8..12].try_into().ok()?);
    let th = u32::from_le_bytes(data[12..16].try_into().ok()?);
    let expected = (tw as usize).checked_mul(th as usize)?.checked_mul(4)?;
    if data.len() != 16 + expected {
        return None;
    }
    Some((orig_w, orig_h, tw, th, data[16..].to_vec()))
}

fn write_cached_thumb(path: &Path, ow: u32, oh: u32, tw: u32, th: u32, rgba: &[u8]) -> std::io::Result<()> {
    let mut out = Vec::with_capacity(16 + rgba.len());
    out.extend_from_slice(&ow.to_le_bytes());
    out.extend_from_slice(&oh.to_le_bytes());
    out.extend_from_slice(&tw.to_le_bytes());
    out.extend_from_slice(&th.to_le_bytes());
    out.extend_from_slice(rgba);
    fs::write(path, out)
}

fn spawn_native_file_dialog(start_dir: &Path) -> Option<PathBuf> {
    if command_exists("zenity") {
        let dir_arg = format!("{}/", start_dir.display());
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Выбрать изображение для обоев",
                "--filename",
                &dir_arg,
                "--file-filter=Images | *.png *.jpg *.jpeg *.webp *.bmp",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    } else if command_exists("kdialog") {
        let out = Command::new("kdialog")
            .args([
                "--getopenfilename",
                &start_dir.to_string_lossy(),
                "*.png *.jpg *.jpeg *.webp *.bmp | Images",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    None
}

pub fn spawn_native_folder_dialog(start_dir: &Path) -> Option<PathBuf> {
    if command_exists("zenity") {
        let dir_arg = format!("{}/", start_dir.display());
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title=Выбрать папку с обоями",
                "--filename",
                &dir_arg,
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    } else if command_exists("kdialog") {
        let out = Command::new("kdialog")
            .args(["--getexistingdirectory", &start_dir.to_string_lossy()])
            .output()
            .ok()?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    None
}

fn command_exists(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
}

fn cleanup_swaybg(known_pid: Option<u32>) {
    if let Some(p) = known_pid {
        unsafe {
            libc::kill(p as i32, libc::SIGTERM);
        }
    }
    let _ = Command::new("pkill")
        .args(["-x", "swaybg"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn cleanup_other_swaybg(keep_pid: u32) {
    if let Ok(out) = Command::new("pgrep").args(["-x", "swaybg"]).output() {
        for tok in String::from_utf8_lossy(&out.stdout).split_whitespace() {
            if let Ok(pid) = tok.parse::<u32>() {
                if pid != keep_pid {
                    unsafe {
                        libc::kill(pid as i32, libc::SIGTERM);
                    }
                }
            }
        }
    }
}
