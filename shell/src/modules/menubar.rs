#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use chrono::Local;

use crate::anim::Spring;
use crate::apps::AppRegistry;
use crate::ipc::{GlassRegion, WayfireIpc, WayfireStateSnapshot};
use crate::render::{
    DrawList, FontWeight, RenderContext, GLASS_ACTIVE_CAPSULE, GLASS_BORDER, GLASS_FILL,
    GLASS_HOVER_CAPSULE,
};
use crate::tray::TrayItemSnapshot;
use crate::wayland::{SurfaceRole, WaylandAppState};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

pub const MENUBAR_APP_ID: &str = "wayfire-glass-menubar";
pub const MENUBAR_HEIGHT: u32 = 32;
pub const MENUBAR_MARGIN_TOP: i32 = 8;
pub const MENUBAR_MARGIN_H: i32 = 14;
pub const MENUBAR_RADIUS: f32 = 16.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    ToggleLauncher,
    ToggleSettings,
    ExitWidgetEditMode,
    SwitchWorkspace(i32, i32),
    ToggleExpo,
    ToggleGlass,
    TrayActivate { key: String, x: i32, y: i32 },
    TraySecondaryActivate { key: String, x: i32, y: i32 },
    TrayContextMenu {
        key: String,
        anchor_right_px: i32,
        x: i32,
        y: i32,
    },
}

#[derive(Debug, Clone)]
struct MenuHitbox {
    id: HitTarget,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    action: MenuAction,
    tray_key: Option<(String, i32)>, // (key, anchor_right_px)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitTarget {
    Launcher,
    Settings,
    WidgetEditDone,
    Workspace(i32, i32),
    Expo,
    GlassToggle,
    TrayItem(usize),
}

#[derive(Debug, Clone)]
pub struct BatteryStatus {
    pub percent: u8,
    pub charging: bool,
}

pub struct MenuBar {
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub dirty: bool,
    pub widget_edit_mode: bool,
    pointer_inside: bool,
    pointer_x: f32,
    pointer_y: f32,
    hovered: Option<HitTarget>,
    hover_anim: Spring,
    hitboxes: Vec<MenuHitbox>,
    uploaded_tray_revs: HashMap<String, (u64, u32)>,
    battery: Option<BatteryStatus>,
    clock_text: String,
    active_app_label: String,
    active_window_title: String,
}

impl MenuBar {
    pub fn new() -> Self {
        let mut bar = Self {
            width: 0,
            height: MENUBAR_HEIGHT,
            scale: 1,
            dirty: true,
            widget_edit_mode: false,
            pointer_inside: false,
            pointer_x: 0.0,
            pointer_y: 0.0,
            hovered: None,
            hover_anim: Spring::snappy(0.0),
            hitboxes: Vec::with_capacity(20),
            uploaded_tray_revs: HashMap::new(),
            battery: None,
            clock_text: String::new(),
            active_app_label: "Desktop".to_string(),
            active_window_title: String::new(),
        };
        bar.refresh_clock_and_battery();
        bar
    }

    pub fn create_surface(&self, wayland: &mut WaylandAppState) {
        wayland.create_layer_surface(
            SurfaceRole::MenuBar,
            Layer::Top,
            MENUBAR_APP_ID,
            Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
            (0, MENUBAR_HEIGHT),
            (MENUBAR_HEIGHT as i32) + MENUBAR_MARGIN_TOP + 4,
            (MENUBAR_MARGIN_TOP, MENUBAR_MARGIN_H, 0, MENUBAR_MARGIN_H),
            KeyboardInteractivity::None,
        );
    }

    pub fn on_configured(
        &mut self,
        width: u32,
        height: u32,
        scale: i32,
        ipc: &mut WayfireIpc,
    ) {
        self.width = width.max(320);
        self.height = height.max(24);
        self.scale = scale.max(1);
        self.dirty = true;

        ipc.set_glass_region(
            MENUBAR_APP_ID,
            GlassRegion {
                x: 0.0,
                y: 0.0,
                width: self.width as f64,
                height: self.height as f64,
                corner_radius: MENUBAR_RADIUS as f64,
            },
        );
    }

    pub fn set_bar_height(
        &mut self,
        height: u32,
        wayland: &mut WaylandAppState,
        ipc: &mut WayfireIpc,
    ) {
        let h = height.clamp(24, 44);
        if self.height == h {
            return;
        }
        self.height = h;
        wayland.update_layer_surface(
            SurfaceRole::MenuBar,
            Some((0, h)),
            Some((h as i32) + MENUBAR_MARGIN_TOP + 4),
            Some((MENUBAR_MARGIN_TOP, MENUBAR_MARGIN_H, 0, MENUBAR_MARGIN_H)),
            None,
        );
        if self.width > 0 {
            ipc.set_glass_region(
                MENUBAR_APP_ID,
                GlassRegion {
                    x: 0.0,
                    y: 0.0,
                    width: self.width as f64,
                    height: h as f64,
                    corner_radius: MENUBAR_RADIUS as f64,
                },
            );
        }
        self.dirty = true;
    }

    pub fn retune_springs(&mut self, stiffness: f32, damping: f32) {
        self.hover_anim.retune(stiffness, damping);
    }

    pub fn sync_wayfire_state(&mut self, state: &WayfireStateSnapshot, apps: &AppRegistry) {
        let next_label = if state.active_app_id.is_empty() {
            "Finder / Desktop".to_string()
        } else if let Some(app) = apps.find_by_app_id(&state.active_app_id) {
            app.name.clone()
        } else {
            prettify_app_id(&state.active_app_id)
        };

        let next_title = if state.active_title == next_label {
            String::new()
        } else {
            state.active_title.clone()
        };

        if self.active_app_label != next_label || self.active_window_title != next_title {
            self.active_app_label = next_label;
            self.active_window_title = next_title;
        }
        self.dirty = true;
    }

    pub fn refresh_clock_and_battery(&mut self) -> bool {
        let now = Local::now();
        let next_clock = now.format("%a %d %b  %H:%M").to_string();
        let next_battery = read_system_battery();

        let changed = self.clock_text != next_clock
            || self.battery.as_ref().map(|b| (b.percent, b.charging))
                != next_battery.as_ref().map(|b| (b.percent, b.charging));

        self.clock_text = next_clock;
        self.battery = next_battery;
        if changed {
            self.dirty = true;
        }
        changed
    }

    pub fn on_pointer_motion(&mut self, x: f64, y: f64) {
        self.pointer_inside = true;
        self.pointer_x = x as f32;
        self.pointer_y = y as f32;

        let new_hover = self
            .hitboxes
            .iter()
            .find(|hb| {
                self.pointer_x >= hb.x
                    && self.pointer_x <= hb.x + hb.w
                    && self.pointer_y >= hb.y
                    && self.pointer_y <= hb.y + hb.h
            })
            .map(|hb| hb.id);

        if new_hover != self.hovered {
            self.hovered = new_hover;
            self.hover_anim.set_target(if new_hover.is_some() { 1.0 } else { 0.0 });
            self.dirty = true;
        }
    }

    pub fn on_pointer_leave(&mut self) {
        self.pointer_inside = false;
        if self.hovered.is_some() {
            self.hovered = None;
            self.hover_anim.set_target(0.0);
            self.dirty = true;
        }
    }

    pub fn on_pointer_button(&mut self, x: f64, y: f64, button: u32, pressed: bool) -> Option<MenuAction> {
        if !pressed {
            return None;
        }
        let px = x as f32;
        let py = y as f32;
        let hb = self
            .hitboxes
            .iter()
            .find(|hb| px >= hb.x && px <= hb.x + hb.w && py >= hb.y && py <= hb.y + hb.h)?;

        if let Some((ref key, anchor_right_px)) = hb.tray_key {
            let ix = x.round() as i32;
            let iy = y.round() as i32;
            return match button {
                0x110 => Some(MenuAction::TrayActivate {
                    key: key.clone(),
                    x: ix,
                    y: iy,
                }),
                0x111 => Some(MenuAction::TrayContextMenu {
                    key: key.clone(),
                    anchor_right_px,
                    x: ix,
                    y: iy,
                }),
                0x112 => Some(MenuAction::TraySecondaryActivate {
                    key: key.clone(),
                    x: ix,
                    y: iy,
                }),
                _ => None,
            };
        }

        if button == 0x110 {
            Some(hb.action.clone())
        } else {
            None
        }
    }

    pub fn tick(&mut self, dt_secs: f32) -> bool {
        let animating = !self.hover_anim.is_settled();
        if animating {
            if self.hover_anim.step(dt_secs) {
                self.dirty = true;
            }
        }
        self.dirty || !self.hover_anim.is_settled()
    }

    pub fn needs_animation(&self) -> bool {
        !self.hover_anim.is_settled()
    }

    pub fn build_draw_list(
        &mut self,
        ctx: &mut RenderContext,
        apps: &mut AppRegistry,
        state: &WayfireStateSnapshot,
        tray_items: &[&TrayItemSnapshot],
        draw: &mut DrawList,
    ) {
        draw.clear();
        self.hitboxes.clear();

        if self.width == 0 || self.height == 0 {
            return;
        }

        let w = self.width as f32;
        let h = self.height as f32;
        let scale = self.scale as f32;
        let baseline_main = (h * 0.67).round();

        // Neutral transparent glass pill (libliquid-glass.so refracts background below)
        draw.push_soft_shadow(
            1.0,
            2.0,
            w - 2.0,
            h - 1.0,
            MENUBAR_RADIUS,
            6.0,
            [0.0, 0.0, 0.0, 0.22],
        );
        draw.push_rounded_rect_bordered(
            0.0,
            0.0,
            w,
            h,
            MENUBAR_RADIUS,
            GLASS_FILL,
            GLASS_BORDER,
            1.0,
        );
        // Crisp 1px top specular glaze rim
        draw.push_rounded_rect(
            MENUBAR_RADIUS * 0.5,
            1.0,
            (w - MENUBAR_RADIUS).max(1.0),
            1.0,
            0.5,
            [1.0, 1.0, 1.0, 0.26],
        );

        // 1. Left: Launcher crystal emblem pill + active app name + truncated title
        let launcher_x = 10.0;
        let launcher_y = 3.0;
        let launcher_w = 32.0;
        let launcher_h = h - 6.0;
        let launcher_hovered = self.hovered == Some(HitTarget::Launcher);
        let launcher_fill = if launcher_hovered {
            [1.0, 1.0, 1.0, 0.16 * self.hover_anim.value.max(0.5)]
        } else {
            GLASS_FILL
        };
        draw.push_rounded_rect_bordered(
            launcher_x,
            launcher_y,
            launcher_w,
            launcher_h,
            8.0,
            launcher_fill,
            GLASS_BORDER,
            1.0,
        );
        // Minimalist neutral glass prism icon inside emblem pill
        let cx = launcher_x + launcher_w * 0.5;
        let cy = launcher_y + launcher_h * 0.5;
        draw.push_rounded_rect(cx - 5.5, cy - 5.5, 6.5, 6.5, 2.0, [1.0, 1.0, 1.0, 0.94]);
        draw.push_rounded_rect(cx - 1.0, cy - 1.0, 6.5, 6.5, 2.0, [1.0, 1.0, 1.0, 0.62]);
        self.hitboxes.push(MenuHitbox {
            id: HitTarget::Launcher,
            x: launcher_x,
            y: 0.0,
            w: launcher_w + 4.0,
            h,
            action: MenuAction::ToggleLauncher,
            tray_key: None,
        });

        let mut left_cursor = launcher_x + launcher_w + 12.0;
        let app_adv = draw.push_text_shadowed(
            ctx,
            &self.active_app_label,
            left_cursor,
            baseline_main,
            FontWeight::Semibold,
            13.5,
            scale,
            [1.0, 1.0, 1.0, 0.98],
        );
        left_cursor += app_adv + 12.0;

        // Reserve center + right zones cleanly
        let center_reserve_left = (w * 0.5) - 125.0;
        let max_title_w = (center_reserve_left - left_cursor - 14.0).max(0.0);
        if !self.active_window_title.is_empty() && max_title_w > 48.0 {
            let title = ctx.truncate_text(
                &self.active_window_title,
                max_title_w,
                FontWeight::Regular,
                12.5,
                scale,
            );
            if !title.is_empty() {
                draw.push_text_shadowed(
                    ctx,
                    &title,
                    left_cursor,
                    baseline_main,
                    FontWeight::Regular,
                    12.5,
                    scale,
                    [1.0, 1.0, 1.0, 0.74],
                );
            }
        }

        // 2. Center: Workspace Spaces capsule (1..N) + Mission Control (Expo) button
        let ws = state
            .focused_output
            .as_ref()
            .map(|o| o.workspace)
            .unwrap_or(crate::ipc::WorkspaceInfo {
                x: 0,
                y: 0,
                grid_width: 4,
                grid_height: 1,
            });
        let cols = ws.grid_width.clamp(1, 8);
        let rows = ws.grid_height.clamp(1, 4);
        let total_ws = (cols * rows).min(8);

        let pill_w = 24.0;
        let pill_gap = 3.0;
        let expo_w = 26.0;
        let pad_x = 5.0;
        let group_w = pad_x * 2.0 + total_ws as f32 * pill_w + total_ws as f32 * pill_gap + expo_w;
        let group_x = ((w - group_w) * 0.5).round();
        let group_y = 3.0;
        let group_h = h - 6.0;

        draw.push_rounded_rect_bordered(
            group_x,
            group_y,
            group_w,
            group_h,
            group_h * 0.5,
            GLASS_FILL,
            GLASS_BORDER,
            1.0,
        );

        let mut ws_x = group_x + pad_x;
        let pill_y = group_y + 2.5;
        let pill_h = group_h - 5.0;

        for idx in 0..total_ws {
            let wx = idx % cols;
            let wy = idx / cols;
            let active = wx == ws.x && wy == ws.y;
            let hovered = self.hovered == Some(HitTarget::Workspace(wx, wy));

            let bg = if active {
                GLASS_ACTIVE_CAPSULE
            } else if hovered {
                GLASS_HOVER_CAPSULE
            } else {
                [0.0, 0.0, 0.0, 0.0]
            };
            let border = if active {
                [1.0, 1.0, 1.0, 0.28]
            } else {
                [0.0, 0.0, 0.0, 0.0]
            };
            draw.push_rounded_rect_bordered(
                ws_x,
                pill_y,
                pill_w,
                pill_h,
                pill_h * 0.5,
                bg,
                border,
                1.0,
            );

            let label = format!("{}", idx + 1);
            let m = ctx.measure_text(&label, FontWeight::Semibold, 11.5, scale);
            let tx = ws_x + (pill_w - m.width) * 0.5;
            let text_col = if active {
                [1.0, 1.0, 1.0, 0.99]
            } else {
                [1.0, 1.0, 1.0, 0.74]
            };
            draw.push_text_shadowed(
                ctx,
                &label,
                tx,
                baseline_main - 0.5,
                FontWeight::Semibold,
                11.5,
                scale,
                text_col,
            );

            self.hitboxes.push(MenuHitbox {
                id: HitTarget::Workspace(wx, wy),
                x: ws_x,
                y: 0.0,
                w: pill_w,
                h,
                action: MenuAction::SwitchWorkspace(wx, wy),
                tray_key: None,
            });

            ws_x += pill_w + pill_gap;
        }

        // Mission Control (Expo) button on right side of center capsule
        let expo_hovered = self.hovered == Some(HitTarget::Expo);
        if expo_hovered {
            draw.push_rounded_rect(
                ws_x,
                pill_y,
                expo_w,
                pill_h,
                pill_h * 0.5,
                GLASS_ACTIVE_CAPSULE,
            );
        }
        // 3 miniature window rectangles representing Mission Control
        let ex = ws_x + expo_w * 0.5;
        let ey = pill_y + pill_h * 0.5;
        draw.push_rounded_rect(ex - 6.0, ey - 4.5, 5.0, 4.0, 1.0, [1.0, 1.0, 1.0, 0.88]);
        draw.push_rounded_rect(ex + 1.0, ey - 4.5, 5.0, 4.0, 1.0, [1.0, 1.0, 1.0, 0.72]);
        draw.push_rounded_rect(ex - 3.0, ey + 1.0, 6.0, 3.8, 1.0, [1.0, 1.0, 1.0, 0.80]);
        self.hitboxes.push(MenuHitbox {
            id: HitTarget::Expo,
            x: ws_x,
            y: 0.0,
            w: expo_w + 4.0,
            h,
            action: MenuAction::ToggleExpo,
            tray_key: None,
        });

        if self.widget_edit_mode {
            let done_label = "Готово (виджеты)";
            let dm = ctx.measure_text(done_label, FontWeight::Semibold, 11.0, scale);
            let dw = dm.width + 20.0;
            let dx = ws_x + expo_w + 18.0;
            let dh = (h - 8.0).max(18.0);
            let dy = (h - dh) * 0.5;
            let hov = self.hovered == Some(HitTarget::WidgetEditDone);
            draw.push_rounded_rect_bordered(
                dx,
                dy,
                dw,
                dh,
                dh * 0.5,
                [1.0, 1.0, 1.0, if hov { 0.28 } else { 0.20 }],
                [1.0, 1.0, 1.0, 0.45],
                1.0,
            );
            draw.push_text_shadowed(
                ctx,
                done_label,
                dx + 10.0,
                baseline_main - 0.5,
                FontWeight::Semibold,
                11.0,
                scale,
                [0.98, 0.99, 1.0, 0.98],
            );
            self.hitboxes.push(MenuHitbox {
                id: HitTarget::WidgetEditDone,
                x: dx,
                y: 0.0,
                w: dw,
                h,
                action: MenuAction::ExitWidgetEditMode,
                tray_key: None,
            });
        }

        // 3. Right: Clock -> Battery -> Liquid Glass / Game Mode status
        let mut right_cursor = w - 14.0;

        let clock_m = ctx.measure_text(&self.clock_text, FontWeight::Semibold, 13.0, scale);
        right_cursor -= clock_m.width;
        draw.push_text_shadowed(
            ctx,
            &self.clock_text,
            right_cursor,
            baseline_main,
            FontWeight::Semibold,
            13.0,
            scale,
            [1.0, 1.0, 1.0, 0.96],
        );
        right_cursor -= 16.0;

        if let Some(bat) = &self.battery {
            let pct_str = format!("{}%", bat.percent);
            let pct_m = ctx.measure_text(&pct_str, FontWeight::Semibold, 12.0, scale);
            right_cursor -= pct_m.width;
            draw.push_text_shadowed(
                ctx,
                &pct_str,
                right_cursor,
                baseline_main - 0.5,
                FontWeight::Semibold,
                12.0,
                scale,
                [1.0, 1.0, 1.0, 0.92],
            );

            // Vector macOS battery outline + fill + positive cap
            let bat_w = 22.0;
            let bat_h = 11.0;
            let bat_x = right_cursor - bat_w - 7.0;
            let bat_y = (h - bat_h) * 0.5;
            draw.push_rounded_rect_bordered(
                bat_x,
                bat_y,
                bat_w,
                bat_h,
                3.0,
                [1.0, 1.0, 1.0, 0.08],
                [1.0, 1.0, 1.0, 0.72],
                1.2,
            );
            draw.push_rounded_rect(
                bat_x + bat_w + 0.5,
                bat_y + 3.5,
                2.0,
                4.0,
                1.0,
                [1.0, 1.0, 1.0, 0.72],
            );
            let fill_frac = (bat.percent as f32 / 100.0).clamp(0.08, 1.0);
            let fill_col = if bat.charging {
                [0.32, 0.92, 0.55, 0.95]
            } else if bat.percent <= 20 {
                [1.0, 0.34, 0.32, 0.95]
            } else {
                [1.0, 1.0, 1.0, 0.92]
            };
            draw.push_rounded_rect(
                bat_x + 2.2,
                bat_y + 2.2,
                (bat_w - 4.4) * fill_frac,
                bat_h - 4.4,
                1.5,
                fill_col,
            );

            right_cursor = bat_x - 12.0;
        }

        // Settings sliders pill button
        {
            let sw_btn = 26.0;
            let sx = right_cursor - sw_btn;
            let sy = 4.5;
            let sh_btn = h - 9.0;
            let hovered = self.hovered == Some(HitTarget::Settings);
            draw.push_rounded_rect_bordered(
                sx,
                sy,
                sw_btn,
                sh_btn,
                sh_btn * 0.5,
                if hovered {
                    GLASS_ACTIVE_CAPSULE
                } else {
                    GLASS_FILL
                },
                GLASS_BORDER,
                1.0,
            );
            // Minimalist macOS Control Center style 2-row sliders glyph
            let cx = sx + sw_btn * 0.5;
            let cy = h * 0.5;
            draw.push_rounded_rect(cx - 5.5, cy - 3.2, 11.0, 1.4, 0.7, [1.0, 1.0, 1.0, 0.78]);
            draw.push_circle(cx + 2.2, cy - 2.5, 2.0, [1.0, 1.0, 1.0, 0.96]);
            draw.push_rounded_rect(cx - 5.5, cy + 1.8, 11.0, 1.4, 0.7, [1.0, 1.0, 1.0, 0.78]);
            draw.push_circle(cx - 2.2, cy + 2.5, 2.0, [1.0, 1.0, 1.0, 0.96]);
            self.hitboxes.push(MenuHitbox {
                id: HitTarget::Settings,
                x: sx,
                y: 0.0,
                w: sw_btn,
                h,
                action: MenuAction::ToggleSettings,
                tray_key: None,
            });
            right_cursor = sx - 8.0;
        }

        // Liquid Glass / Game bypass indicator pill
        if state.fullscreen_active {
            let badge_label = "GAME";
            let bm = ctx.measure_text(badge_label, FontWeight::Semibold, 11.0, scale);
            let bw = bm.width + 20.0;
            let bx = right_cursor - bw;
            let by = 5.0;
            let bh = h - 10.0;
            draw.push_rounded_rect_bordered(
                bx,
                by,
                bw,
                bh,
                bh * 0.5,
                [0.18, 0.82, 0.45, 0.25],
                [0.45, 0.98, 0.65, 0.60],
                1.0,
            );
            draw.push_circle(bx + 8.0, h * 0.5, 3.0, [0.38, 0.96, 0.56, 1.0]);
            draw.push_text_shadowed(
                ctx,
                badge_label,
                bx + 14.0,
                baseline_main - 0.5,
                FontWeight::Semibold,
                11.0,
                scale,
                [0.92, 1.0, 0.94, 0.98],
            );
            right_cursor = bx - 10.0;
        } else if state.liquid_glass_available {
            let label = if state.liquid_glass_enabled {
                "Glass"
            } else {
                "Flat"
            };
            let lm = ctx.measure_text(label, FontWeight::Semibold, 11.5, scale);
            let bw = lm.width + 22.0;
            let bx = right_cursor - bw;
            let by = 4.5;
            let bh = h - 9.0;
            let hovered = self.hovered == Some(HitTarget::GlassToggle);
            draw.push_rounded_rect_bordered(
                bx,
                by,
                bw,
                bh,
                bh * 0.5,
                if hovered {
                    GLASS_ACTIVE_CAPSULE
                } else {
                    GLASS_FILL
                },
                GLASS_BORDER,
                1.0,
            );
            let dot_col = if state.liquid_glass_enabled {
                [1.0, 1.0, 1.0, 0.96]
            } else {
                [1.0, 1.0, 1.0, 0.40]
            };
            draw.push_circle(bx + 9.0, h * 0.5, 3.2, dot_col);
            draw.push_text_shadowed(
                ctx,
                label,
                bx + 15.5,
                baseline_main - 0.5,
                FontWeight::Semibold,
                11.5,
                scale,
                [1.0, 1.0, 1.0, 0.94],
            );
            self.hitboxes.push(MenuHitbox {
                id: HitTarget::GlassToggle,
                x: bx,
                y: 0.0,
                w: bw,
                h,
                action: MenuAction::ToggleGlass,
                tray_key: None,
            });
            right_cursor = bx - 10.0;
        }

        // 4. StatusNotifierItem System Tray icons strictly left of the Glass pill
        let tray_px = (18.0 * scale).round() as u32;
        let active_keys: HashSet<&str> = tray_items.iter().map(|it| it.key.as_str()).collect();
        self.uploaded_tray_revs.retain(|k, (_, old_px)| {
            if active_keys.contains(k.as_str()) && *old_px == tray_px {
                true
            } else {
                ctx.remove_raw_icon(&format!("tray:{k}"), *old_px);
                false
            }
        });

        let center_limit = group_x + group_w + 14.0;
        let slot_size = 24.0;
        let icon_draw_size = 18.0;
        let mut tray_x = right_cursor;

        for (idx, item) in tray_items.iter().rev().enumerate() {
            if tray_x - slot_size < center_limit {
                break;
            }
            tray_x -= slot_size;
            let raw_key = format!("tray:{}", item.key);
            let needs_upload = self
                .uploaded_tray_revs
                .get(&item.key)
                .is_none_or(|&(rev, px)| rev != item.revision || px != tray_px);

            let tex = if needs_upload {
                let uploaded = if let Some(ref pix) = item.pixmap {
                    ctx.replace_raw_icon(
                        &raw_key,
                        tray_px,
                        pix.width,
                        pix.height,
                        &pix.premul_rgba,
                    )
                } else {
                    let bmp = apps.get_tray_icon_bitmap(
                        &item.icon_name,
                        item.icon_theme_path.as_deref(),
                        item.display_title(),
                        tray_px,
                    );
                    ctx.replace_raw_icon(&raw_key, tray_px, bmp.width, bmp.height, &bmp.rgba)
                };
                if uploaded.is_some() {
                    self.uploaded_tray_revs
                        .insert(item.key.clone(), (item.revision, tray_px));
                }
                uploaded
            } else {
                ctx.get_raw_icon(&raw_key, tray_px)
            };

            let hovered = self.hovered == Some(HitTarget::TrayItem(idx));
            if hovered {
                draw.push_rounded_rect_bordered(
                    tray_x,
                    (h - slot_size) * 0.5,
                    slot_size,
                    slot_size,
                    7.0,
                    GLASS_ACTIVE_CAPSULE,
                    GLASS_BORDER,
                    1.0,
                );
            }
            if let Some(icon) = tex {
                let ix = tray_x + (slot_size - icon_draw_size) * 0.5;
                let iy = (h - icon_draw_size) * 0.5;
                draw.push_icon(&icon, ix, iy, icon_draw_size, icon_draw_size, 1.0, 2.0);
            }

            let anchor_right_px = (w - (tray_x + slot_size * 0.5)).max(8.0) as i32;
            self.hitboxes.push(MenuHitbox {
                id: HitTarget::TrayItem(idx),
                x: tray_x,
                y: 0.0,
                w: slot_size,
                h,
                action: MenuAction::TrayActivate {
                    key: item.key.clone(),
                    x: (tray_x + slot_size * 0.5) as i32,
                    y: h as i32,
                },
                tray_key: Some((item.key.clone(), anchor_right_px)),
            });
            tray_x -= 4.0;
        }
    }
}

fn prettify_app_id(raw: &str) -> String {
    let base = raw.rsplit('.').next().unwrap_or(raw);
    let mut chars = base.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => "Desktop".to_string(),
    }
}

fn read_system_battery() -> Option<BatteryStatus> {
    let dir = fs::read_dir(Path::new("/sys/class/power_supply")).ok()?;
    for entry in dir.flatten() {
        let p = entry.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        if !kind.trim().eq_ignore_ascii_case("Battery") {
            continue;
        }
        let cap_raw = fs::read_to_string(p.join("capacity")).ok()?;
        let percent = cap_raw.trim().parse::<u8>().ok()?.min(100);
        let status_raw = fs::read_to_string(p.join("status")).unwrap_or_default();
        let status = status_raw.trim();
        let charging = status.eq_ignore_ascii_case("Charging") || status.eq_ignore_ascii_case("Full");
        return Some(BatteryStatus { percent, charging });
    }
    None
}
