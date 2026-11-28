#![allow(dead_code)]

use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::anim::Spring;
use crate::apps::{AppRegistry, DesktopApp};
use crate::ipc::{GlassRegion, WayfireIpc};
use crate::render::{DrawList, FontWeight, RenderContext};
use crate::wayland::{SurfaceRole, WaylandAppState};

pub const LAUNCHER_APP_ID: &str = "wayfire-glass-launcher";
pub const LAUNCHER_SURFACE_WIDTH: u32 = 660;
pub const LAUNCHER_SURFACE_HEIGHT: u32 = 472;

const CARD_MARGIN: f32 = 16.0;
const CARD_RADIUS: f32 = 22.0;
const SEARCH_BAR_HEIGHT: f32 = 56.0;
const ROW_HEIGHT: f32 = 50.0;
const FOOTER_HEIGHT: f32 = 28.0;
const MAX_VISIBLE_ROWS: usize = 7;

#[derive(Debug, Clone)]
pub enum LauncherAction {
    LaunchAndClose(DesktopApp),
    Close,
}

pub struct Launcher {
    pub open: bool,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub dirty: bool,
    query: String,
    results: Vec<usize>, // indices into AppRegistry::apps
    selected_idx: usize,
    scroll_offset: usize,
    hovered_row: Option<usize>,
    reveal_spring: Spring,
}

impl Launcher {
    pub fn new() -> Self {
        Self {
            open: false,
            width: LAUNCHER_SURFACE_WIDTH,
            height: LAUNCHER_SURFACE_HEIGHT,
            scale: 1,
            dirty: false,
            query: String::new(),
            results: Vec::new(),
            selected_idx: 0,
            scroll_offset: 0,
            hovered_row: None,
            reveal_spring: Spring::snappy(0.0),
        }
    }

    pub fn retune_springs(&mut self, stiffness: f32, damping: f32) {
        self.reveal_spring.retune(stiffness, damping);
    }

    pub fn toggle(&mut self, wayland: &mut WaylandAppState, renderer: &mut RenderContext, apps: &AppRegistry) {
        if self.open {
            self.close(wayland, renderer);
        } else {
            self.open(wayland, apps);
        }
    }

    pub fn open(&mut self, wayland: &mut WaylandAppState, apps: &AppRegistry) {
        if self.open {
            return;
        }
        self.open = true;
        self.width = LAUNCHER_SURFACE_WIDTH;
        self.height = LAUNCHER_SURFACE_HEIGHT;
        self.query.clear();
        self.selected_idx = 0;
        self.scroll_offset = 0;
        self.hovered_row = None;
        self.reveal_spring.snap(0.0);
        self.reveal_spring.set_target(1.0);
        self.update_filter(apps);
        self.dirty = true;

        wayland.create_layer_surface(
            SurfaceRole::Launcher,
            Layer::Overlay,
            LAUNCHER_APP_ID,
            Anchor::empty(), // Centered automatically in output workarea per wlr-layer-shell
            (LAUNCHER_SURFACE_WIDTH, LAUNCHER_SURFACE_HEIGHT),
            -1,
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
        renderer.destroy_surface(SurfaceRole::Launcher);
        wayland.destroy_layer_surface(SurfaceRole::Launcher);
    }

    pub fn on_configured(&mut self, width: u32, height: u32, scale: i32, ipc: &mut WayfireIpc) {
        if !self.open {
            return;
        }
        self.width = width.max(360);
        self.height = height.max(240);
        self.scale = scale.max(1);
        self.dirty = true;

        let card_x = CARD_MARGIN as f64;
        let card_y = CARD_MARGIN as f64;
        let card_w = (self.width as f64 - CARD_MARGIN as f64 * 2.0).max(100.0);
        let card_h = (self.height as f64 - CARD_MARGIN as f64 * 2.0).max(100.0);
        ipc.set_glass_region(
            LAUNCHER_APP_ID,
            GlassRegion {
                x: card_x,
                y: card_y,
                width: card_w,
                height: card_h,
                corner_radius: CARD_RADIUS as f64,
            },
        );
    }

    pub fn on_key_press(
        &mut self,
        keysym: Keysym,
        utf8: Option<&str>,
        modifiers: Modifiers,
        apps: &AppRegistry,
    ) -> Option<LauncherAction> {
        if !self.open {
            return None;
        }

        match keysym {
            Keysym::Escape => return Some(LauncherAction::Close),
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(&app_idx) = self.results.get(self.selected_idx) {
                    if let Some(app) = apps.apps.get(app_idx) {
                        return Some(LauncherAction::LaunchAndClose(app.clone()));
                    }
                }
                return Some(LauncherAction::Close);
            }
            Keysym::Up => {
                self.move_selection(-1);
                return None;
            }
            Keysym::Down => {
                self.move_selection(1);
                return None;
            }
            Keysym::Tab => {
                self.move_selection(if modifiers.shift { -1 } else { 1 });
                return None;
            }
            Keysym::ISO_Left_Tab => {
                self.move_selection(-1);
                return None;
            }
            Keysym::Page_Up => {
                self.move_selection(-(MAX_VISIBLE_ROWS as isize));
                return None;
            }
            Keysym::Page_Down => {
                self.move_selection(MAX_VISIBLE_ROWS as isize);
                return None;
            }
            Keysym::BackSpace => {
                if modifiers.ctrl {
                    if !self.query.is_empty() {
                        self.query.clear();
                        self.update_filter(apps);
                    }
                } else if self.query.pop().is_some() {
                    self.update_filter(apps);
                }
                return None;
            }
            _ => {}
        }

        if modifiers.ctrl || modifiers.alt || modifiers.logo {
            return None;
        }

        if let Some(text) = utf8 {
            let mut changed = false;
            for ch in text.chars() {
                if !ch.is_control() {
                    self.query.push(ch);
                    changed = true;
                }
            }
            if changed {
                self.update_filter(apps);
            }
        }

        None
    }

    pub fn on_pointer_motion(&mut self, x: f64, y: f64) {
        if !self.open {
            return;
        }
        let px = x as f32;
        let py = y as f32;
        let row = self.row_at(px, py);
        if row != self.hovered_row {
            self.hovered_row = row;
            if let Some(r) = row {
                let target_idx = self.scroll_offset + r;
                if target_idx < self.results.len() {
                    self.selected_idx = target_idx;
                }
            }
            self.dirty = true;
        }
    }

    pub fn on_pointer_leave(&mut self) {
        if self.hovered_row.is_some() {
            self.hovered_row = None;
            self.dirty = true;
        }
    }

    pub fn on_pointer_button(
        &mut self,
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
        apps: &AppRegistry,
    ) -> Option<LauncherAction> {
        if !self.open || !pressed || button != 0x110 {
            return None;
        }
        let row = self.row_at(x as f32, y as f32)?;
        let idx = self.scroll_offset + row;
        let &app_idx = self.results.get(idx)?;
        let app = apps.apps.get(app_idx)?.clone();
        Some(LauncherAction::LaunchAndClose(app))
    }

    fn row_at(&self, px: f32, py: f32) -> Option<usize> {
        let card_x = CARD_MARGIN;
        let card_y = CARD_MARGIN;
        let card_w = self.width as f32 - CARD_MARGIN * 2.0;
        let list_top = card_y + SEARCH_BAR_HEIGHT + 8.0;
        if px < card_x + 10.0 || px > card_x + card_w - 10.0 || py < list_top {
            return None;
        }
        let row = ((py - list_top) / ROW_HEIGHT).floor() as usize;
        if row < MAX_VISIBLE_ROWS && self.scroll_offset + row < self.results.len() {
            Some(row)
        } else {
            None
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            self.selected_idx = 0;
            self.scroll_offset = 0;
            return;
        }
        let len = self.results.len() as isize;
        let next = (self.selected_idx as isize + delta).clamp(0, len - 1) as usize;
        self.selected_idx = next;
        if self.selected_idx < self.scroll_offset {
            self.scroll_offset = self.selected_idx;
        } else if self.selected_idx >= self.scroll_offset + MAX_VISIBLE_ROWS {
            self.scroll_offset = self.selected_idx + 1 - MAX_VISIBLE_ROWS;
        }
        self.dirty = true;
    }

    fn update_filter(&mut self, apps: &AppRegistry) {
        let q = self.query.trim().to_lowercase();
        let mut scored: Vec<(i32, usize)> = Vec::new();

        for (idx, app) in apps.apps.iter().enumerate() {
            if q.is_empty() {
                scored.push((0, idx));
                continue;
            }
            let name_l = app.name.to_lowercase();
            let id_l = app.desktop_id.to_lowercase();
            let gen_l = app.generic_name.to_lowercase();
            let cat_l = app.categories.to_lowercase();

            let score = if name_l.starts_with(&q) {
                0
            } else if name_l.split_whitespace().any(|w| w.starts_with(&q)) {
                1
            } else if name_l.contains(&q) {
                2
            } else if id_l.contains(&q) || gen_l.contains(&q) {
                3
            } else if cat_l.contains(&q) || fuzzy_subseq(&q, &name_l) {
                4
            } else {
                continue;
            };
            scored.push((score, idx));
        }

        scored.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| apps.apps[a.1].name.cmp(&apps.apps[b.1].name))
        });

        self.results = scored.into_iter().map(|(_, idx)| idx).collect();
        self.selected_idx = 0;
        self.scroll_offset = 0;
        self.dirty = true;
    }

    pub fn tick(&mut self, dt_secs: f32) -> bool {
        if !self.open {
            return false;
        }
        if !self.reveal_spring.is_settled() {
            if self.reveal_spring.step(dt_secs) {
                self.dirty = true;
            }
        }
        self.dirty || !self.reveal_spring.is_settled()
    }

    pub fn needs_animation(&self) -> bool {
        self.open && !self.reveal_spring.is_settled()
    }

    pub fn build_draw_list(
        &mut self,
        ctx: &mut RenderContext,
        apps: &mut AppRegistry,
        draw: &mut DrawList,
    ) {
        draw.clear();
        if !self.open || self.width == 0 || self.height == 0 {
            return;
        }

        let scale = self.scale as f32;
        let t = self.reveal_spring.value.clamp(0.0, 1.08);
        let alpha = self.reveal_spring.value.clamp(0.0, 1.0);
        let zoom = 0.94 + 0.06 * t;

        let base_w = self.width as f32 - CARD_MARGIN * 2.0;
        let base_h = self.height as f32 - CARD_MARGIN * 2.0;
        let card_w = base_w * zoom;
        let card_h = base_h * zoom;
        let card_x = (self.width as f32 - card_w) * 0.5;
        let card_y = (self.height as f32 - card_h) * 0.5;

        // Deep soft Apple-style spotlight drop shadow
        draw.push_soft_shadow(
            card_x + 4.0,
            card_y + 8.0,
            card_w - 8.0,
            card_h - 4.0,
            CARD_RADIUS,
            16.0,
            [0.0, 0.0, 0.0, 0.42 * alpha],
        );

        // Neutral transparent Liquid Glass card (refraction underneath from libliquid-glass.so)
        draw.push_rounded_rect_bordered(
            card_x,
            card_y,
            card_w,
            card_h,
            CARD_RADIUS,
            [1.0, 1.0, 1.0, 0.06 * alpha],
            [1.0, 1.0, 1.0, 0.22 * alpha],
            1.1,
        );

        // Top specular rim accent
        draw.push_rounded_rect(
            card_x + CARD_RADIUS * 0.7,
            card_y + 1.5,
            (card_w - CARD_RADIUS * 1.4).max(1.0),
            1.0,
            0.5,
            [1.0, 1.0, 1.0, 0.28 * alpha],
        );

        // Search icon ring inside search bar
        let sb_y = card_y + 10.0;
        let search_cx = card_x + 28.0;
        let search_cy = card_y + SEARCH_BAR_HEIGHT * 0.5 + 2.0;
        draw.push_rounded_rect_bordered(
            search_cx - 8.0,
            search_cy - 8.0,
            16.0,
            16.0,
            8.0,
            [0.0, 0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0, 0.72 * alpha],
            2.0,
        );
        draw.push_rounded_rect(
            search_cx + 6.0,
            search_cy + 5.0,
            5.0,
            2.4,
            1.2,
            [1.0, 1.0, 1.0, 0.72 * alpha],
        );

        let text_x = card_x + 52.0;
        let baseline_search = sb_y + 30.0;
        if self.query.is_empty() {
            draw.push_text_shadowed(
                ctx,
                "Spotlight Search",
                text_x,
                baseline_search,
                FontWeight::Regular,
                19.0,
                scale,
                [1.0, 1.0, 1.0, 0.55 * alpha],
            );
            draw.push_rounded_rect(
                text_x - 2.0,
                sb_y + 12.0,
                2.0,
                22.0,
                1.0,
                [1.0, 1.0, 1.0, 0.88 * alpha],
            );
        } else {
            let max_q_w = (card_w - 135.0).max(80.0);
            let shown_q = ctx.truncate_text(&self.query, max_q_w, FontWeight::Regular, 19.0, scale);
            let q_w = draw.push_text_shadowed(
                ctx,
                &shown_q,
                text_x,
                baseline_search,
                FontWeight::Regular,
                19.0,
                scale,
                [1.0, 1.0, 1.0, 0.98 * alpha],
            );
            draw.push_rounded_rect(
                text_x + q_w + 2.0,
                sb_y + 12.0,
                2.0,
                22.0,
                1.0,
                [1.0, 1.0, 1.0, 0.92 * alpha],
            );
        }

        // Right-aligned Esc shortcut pill in search bar
        let esc_w = 42.0;
        let esc_h = 22.0;
        let esc_x = card_x + card_w - esc_w - 16.0;
        let esc_y = card_y + (SEARCH_BAR_HEIGHT - esc_h) * 0.5 + 2.0;
        draw.push_rounded_rect_bordered(
            esc_x,
            esc_y,
            esc_w,
            esc_h,
            7.0,
            [1.0, 1.0, 1.0, 0.08 * alpha],
            [1.0, 1.0, 1.0, 0.18 * alpha],
            1.0,
        );
        let esc_m = ctx.measure_text("Esc", FontWeight::Semibold, 11.0, scale);
        draw.push_text(
            ctx,
            "Esc",
            esc_x + (esc_w - esc_m.width) * 0.5,
            esc_y + 15.0,
            FontWeight::Semibold,
            11.0,
            scale,
            [1.0, 1.0, 1.0, 0.68 * alpha],
        );

        // Crisp hairline divider beneath search bar
        let div_y = card_y + SEARCH_BAR_HEIGHT + 4.0;
        draw.push_rounded_rect(
            card_x + 14.0,
            div_y,
            card_w - 28.0,
            1.0,
            0.5,
            [1.0, 1.0, 1.0, 0.14 * alpha],
        );

        // App results list
        let list_x = card_x + 10.0;
        let list_w = card_w - 20.0;
        let list_y = div_y + 4.0;
        let icon_px = (34.0 * scale).round() as u32;

        if self.results.is_empty() {
            let msg = "No matching applications";
            let mm = ctx.measure_text(msg, FontWeight::Regular, 14.0, scale);
            draw.push_text(
                ctx,
                msg,
                card_x + (card_w - mm.width) * 0.5,
                list_y + 120.0,
                FontWeight::Regular,
                14.0,
                scale,
                [1.0, 1.0, 1.0, 0.52 * alpha],
            );
        } else {
            let visible_end = (self.scroll_offset + MAX_VISIBLE_ROWS).min(self.results.len());
            for row_i in 0..(visible_end - self.scroll_offset) {
                let res_idx = self.scroll_offset + row_i;
                let app_idx = self.results[res_idx];
                let app = apps.apps[app_idx].clone();
                let ry = list_y + row_i as f32 * ROW_HEIGHT;
                let selected = res_idx == self.selected_idx;

                if selected {
                    draw.push_rounded_rect_bordered(
                        list_x,
                        ry + 2.0,
                        list_w,
                        ROW_HEIGHT - 4.0,
                        12.0,
                        [1.0, 1.0, 1.0, 0.16 * alpha],
                        [1.0, 1.0, 1.0, 0.24 * alpha],
                        1.0,
                    );
                }

                if let Some(icon) =
                    ctx.get_or_upload_icon(apps, &app.icon_name, &app.name, icon_px)
                {
                    draw.push_icon(
                        &icon,
                        list_x + 10.0,
                        ry + (ROW_HEIGHT - 34.0) * 0.5,
                        34.0,
                        34.0,
                        alpha,
                        0.0,
                    );
                }

                let text_col_x = list_x + 56.0;
                let max_name_w = (list_w - 150.0).max(80.0);
                let name = ctx.truncate_text(&app.name, max_name_w, FontWeight::Semibold, 14.0, scale);
                draw.push_text_shadowed(
                    ctx,
                    &name,
                    text_col_x,
                    ry + 22.5,
                    FontWeight::Semibold,
                    14.0,
                    scale,
                    [1.0, 1.0, 1.0, if selected { 0.99 } else { 0.92 } * alpha],
                );

                let subtitle_raw = if !app.generic_name.is_empty() {
                    &app.generic_name
                } else if !app.desktop_id.is_empty() {
                    &app.desktop_id
                } else {
                    &app.exec
                };
                if !subtitle_raw.is_empty() {
                    let sub = ctx.truncate_text(
                        subtitle_raw,
                        max_name_w,
                        FontWeight::Regular,
                        11.5,
                        scale,
                    );
                    draw.push_text_shadowed(
                        ctx,
                        &sub,
                        text_col_x,
                        ry + 39.0,
                        FontWeight::Regular,
                        11.5,
                        scale,
                        [1.0, 1.0, 1.0, if selected { 0.80 } else { 0.60 } * alpha],
                    );
                }

                if selected {
                    let badge = "Return";
                    let bm = ctx.measure_text(badge, FontWeight::Semibold, 11.5, scale);
                    let bw = bm.width + 16.0;
                    let bx = list_x + list_w - bw - 12.0;
                    let by = ry + (ROW_HEIGHT - 24.0) * 0.5;
                    draw.push_rounded_rect(bx, by, bw, 24.0, 7.0, [1.0, 1.0, 1.0, 0.16 * alpha]);
                    draw.push_text_shadowed(
                        ctx,
                        badge,
                        bx + 8.0,
                        by + 16.0,
                        FontWeight::Semibold,
                        11.5,
                        scale,
                        [1.0, 1.0, 1.0, 0.96 * alpha],
                    );
                }
            }
        }

        // Minimalist bottom footer hints (application count removed)
        let foot_y = card_y + card_h - FOOTER_HEIGHT;
        draw.push_rounded_rect(
            card_x + 14.0,
            foot_y,
            card_w - 28.0,
            1.0,
            0.5,
            [1.0, 1.0, 1.0, 0.12 * alpha],
        );
        let hints = "Up/Down Navigate  ·  Enter Launch  ·  Esc Dismiss";
        let hm = ctx.measure_text(hints, FontWeight::Regular, 11.0, scale);
        draw.push_text_shadowed(
            ctx,
            hints,
            card_x + (card_w - hm.width) * 0.5,
            foot_y + 18.5,
            FontWeight::Regular,
            11.0,
            scale,
            [1.0, 1.0, 1.0, 0.64 * alpha],
        );
    }
}

fn fuzzy_subseq(needle: &str, haystack: &str) -> bool {
    let mut n_chars = needle.chars();
    let Some(mut cur) = n_chars.next() else {
        return true;
    };
    for h in haystack.chars() {
        if h == cur {
            match n_chars.next() {
                Some(next) => cur = next,
                None => return true,
            }
        }
    }
    false
}
