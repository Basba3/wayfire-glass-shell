#![allow(dead_code)]

use std::f32::consts::PI;

use smithay_client_toolkit::compositor::Region;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::anim::Spring;
use crate::apps::{AppRegistry, DesktopApp};
use crate::ipc::{GlassRegion, WayfireIpc, WayfireStateSnapshot};
use crate::render::{
    DrawList, FontWeight, RenderContext, GLASS_BORDER, GLASS_FILL, GLASS_HOVER_CAPSULE,
};
use crate::wayland::{SurfaceRole, WaylandAppState};

pub const DOCK_APP_ID: &str = "wayfire-glass-dock";
pub const DOCK_SURFACE_WIDTH: u32 = 1160;
pub const DOCK_SURFACE_HEIGHT: u32 = 138;

const BASE_ICON_SIZE: f32 = 44.0;
const BASE_SLOT_GAP: f32 = 10.0;
const CAPSULE_PAD_X: f32 = 14.0;
const CAPSULE_HEIGHT: f32 = 66.0;
const CAPSULE_BOTTOM_OFFSET: f32 = 12.0;
const CAPSULE_RADIUS: f32 = 20.0;
const MAX_MAGNIFY_SCALE: f32 = 1.46;
const HOVER_INFLUENCE_RADIUS: f32 = 128.0;

#[derive(Debug, Clone)]
pub enum DockAction {
    FocusWindow(u64),
    RestoreAndFocusWindow(u64),
    MinimizeWindow(u64),
    CloseWindow(u64),
    LaunchApp(DesktopApp),
    ToggleLauncher,
    OpenSettings,
}

#[derive(Debug, Clone)]
pub struct ContextMenuItem {
    pub label: String,
    pub action: DockAction,
}

#[derive(Debug, Clone)]
pub struct DockContextMenu {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub items: Vec<ContextMenuItem>,
    pub hovered_idx: Option<usize>,
}

#[derive(Debug, Clone)]
struct DockSlot {
    app_id: String,
    label: String,
    icon_name: String,
    desktop_app: Option<DesktopApp>,
    is_pinned: bool,
    is_launcher_button: bool,
    window_ids: Vec<u64>,
    focused: bool,
    any_minimized: bool,
    scale_spring: Spring,
    bounce_spring: Spring,
    center_x: f32,
    width: f32,
    icon_y: f32,
    icon_size: f32,
}

pub struct Dock {
    pub surface_width: u32,
    pub surface_height: u32,
    pub scale: i32,
    pub dirty: bool,
    pinned_ids: Vec<String>,
    slots: Vec<DockSlot>,
    pointer_inside: bool,
    bottom_edge_hovered: bool,
    overlapped_by_window: bool,
    fullscreen_hidden: bool,
    pointer_x: f32,
    pointer_y: f32,
    hovered_idx: Option<usize>,
    hover_presence: Spring,
    hide_spring: Spring, // 0.0 = visible, 1.0 = auto-hidden downward
    capsule_rect: [f32; 4], // x, y, w, h in surface-local logical px
    last_input_rect: Option<(i32, i32, i32, i32)>,
    pub base_icon_size: f32,
    pub max_magnify_scale: f32,
    pub autohide_enabled: bool,
    pub manual_game_mode: bool,
    pub context_menu: Option<DockContextMenu>,
}

impl Dock {
    pub fn new(apps: &AppRegistry) -> Self {
        let pinned_ids = discover_default_pinned(apps);
        let mut dock = Self {
            surface_width: DOCK_SURFACE_WIDTH,
            surface_height: DOCK_SURFACE_HEIGHT,
            scale: 1,
            dirty: true,
            pinned_ids,
            slots: Vec::with_capacity(16),
            pointer_inside: false,
            bottom_edge_hovered: false,
            overlapped_by_window: false,
            fullscreen_hidden: false,
            pointer_x: 0.0,
            pointer_y: 0.0,
            hovered_idx: None,
            hover_presence: Spring::snappy(0.0),
            hide_spring: Spring::snappy(0.0),
            capsule_rect: [
                0.0,
                DOCK_SURFACE_HEIGHT as f32 - CAPSULE_HEIGHT - CAPSULE_BOTTOM_OFFSET,
                160.0,
                CAPSULE_HEIGHT,
            ],
            last_input_rect: None,
            base_icon_size: BASE_ICON_SIZE,
            max_magnify_scale: MAX_MAGNIFY_SCALE,
            autohide_enabled: false,
            manual_game_mode: false,
            context_menu: None,
        };
        dock.sync_windows(&WayfireStateSnapshot::default(), apps);
        dock
    }

    pub fn set_manual_game_mode(&mut self, active: bool, state: &WayfireStateSnapshot) {
        if self.manual_game_mode != active {
            self.manual_game_mode = active;
            self.update_overlap_and_hide_target(state);
        }
    }

    pub fn create_surface(&self, wayland: &mut WaylandAppState) {
        wayland.create_layer_surface(
            SurfaceRole::Dock,
            Layer::Top,
            DOCK_APP_ID,
            Anchor::BOTTOM,
            (DOCK_SURFACE_WIDTH, DOCK_SURFACE_HEIGHT),
            0, // Floating dock: does not reserve exclusive screen space
            (0, 0, 0, 0),
            KeyboardInteractivity::None,
        );
    }

    pub fn on_configured(&mut self, width: u32, height: u32, scale: i32) {
        self.surface_width = width.max(320);
        self.surface_height = height.max(DOCK_SURFACE_HEIGHT);
        self.scale = scale.max(1);
        self.last_input_rect = None;
        self.dirty = true;
    }

    pub fn sync_windows(&mut self, state: &WayfireStateSnapshot, apps: &AppRegistry) {
        let mut old_springs: Vec<(String, Spring, Spring)> = self
            .slots
            .iter()
            .map(|s| {
                (
                    slot_identity(s),
                    s.scale_spring.clone(),
                    s.bounce_spring.clone(),
                )
            })
            .collect();

        let focused_id = state.focused_view.as_ref().map(|v| v.id);
        let mut next_slots: Vec<DockSlot> = Vec::with_capacity(self.pinned_ids.len() + 8);
        let mut matched_window_ids: Vec<u64> = Vec::new();

        // 1. Pinned apps first
        for pin_id in &self.pinned_ids {
            let app_opt = apps.find_by_app_id(pin_id).cloned();
            let label = app_opt
                .as_ref()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| pretty_name(pin_id));
            let icon_name = app_opt
                .as_ref()
                .map(|a| a.icon_name.clone())
                .unwrap_or_else(|| pin_id.clone());

            let mut win_ids = Vec::new();
            let mut focused = false;
            let mut any_minimized = false;

            for w in &state.windows {
                if window_matches_pin(w, pin_id, app_opt.as_ref()) {
                    win_ids.push(w.id);
                    matched_window_ids.push(w.id);
                    if Some(w.id) == focused_id || w.activated {
                        focused = true;
                    }
                    if w.minimized {
                        any_minimized = true;
                    }
                }
            }

            let ident = format!("pin:{pin_id}");
            let (scale_spring, bounce_spring) = take_prev_springs(&mut old_springs, &ident);
            next_slots.push(DockSlot {
                app_id: pin_id.clone(),
                label,
                icon_name,
                desktop_app: app_opt,
                is_pinned: true,
                is_launcher_button: false,
                window_ids: win_ids,
                focused,
                any_minimized,
                scale_spring,
                bounce_spring,
                center_x: 0.0,
                width: BASE_ICON_SIZE + BASE_SLOT_GAP,
                icon_y: 0.0,
                icon_size: BASE_ICON_SIZE,
            });
        }

        // 2. Dynamic running/minimized unpinned windows grouped by app_id
        for w in &state.windows {
            if matched_window_ids.contains(&w.id) {
                continue;
            }
            let key_app_id = normalize_app_key(&w.app_id, &w.title);
            if let Some(existing) = next_slots
                .iter_mut()
                .find(|s| !s.is_launcher_button && normalize_app_key(&s.app_id, &s.label) == key_app_id)
            {
                existing.window_ids.push(w.id);
                if Some(w.id) == focused_id || w.activated {
                    existing.focused = true;
                }
                if w.minimized {
                    existing.any_minimized = true;
                }
                continue;
            }

            let app_opt = apps.find_by_app_id(&w.app_id).cloned();
            let label = app_opt
                .as_ref()
                .map(|a| a.name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if !w.app_id.is_empty() {
                        pretty_name(&w.app_id)
                    } else if !w.title.is_empty() {
                        w.title.clone()
                    } else {
                        "Application".to_string()
                    }
                });
            let icon_name = app_opt
                .as_ref()
                .map(|a| a.icon_name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| w.app_id.clone());

            let ident = format!("run:{key_app_id}");
            let (scale_spring, bounce_spring) = take_prev_springs(&mut old_springs, &ident);
            next_slots.push(DockSlot {
                app_id: if w.app_id.is_empty() {
                    key_app_id
                } else {
                    w.app_id.clone()
                },
                label,
                icon_name,
                desktop_app: app_opt,
                is_pinned: false,
                is_launcher_button: false,
                window_ids: vec![w.id],
                focused: Some(w.id) == focused_id || w.activated,
                any_minimized: w.minimized,
                scale_spring,
                bounce_spring,
                center_x: 0.0,
                width: BASE_ICON_SIZE + BASE_SLOT_GAP,
                icon_y: 0.0,
                icon_size: BASE_ICON_SIZE,
            });
        }

        // 3. Dedicated Launcher / Apps utility slot on right end after separator
        let (scale_spring, bounce_spring) = take_prev_springs(&mut old_springs, "launcher");
        next_slots.push(DockSlot {
            app_id: "__launcher__".to_string(),
            label: "Applications".to_string(),
            icon_name: "view-app-grid-symbolic".to_string(),
            desktop_app: None,
            is_pinned: true,
            is_launcher_button: true,
            window_ids: Vec::new(),
            focused: false,
            any_minimized: false,
            scale_spring,
            bounce_spring,
            center_x: 0.0,
            width: BASE_ICON_SIZE + BASE_SLOT_GAP,
            icon_y: 0.0,
            icon_size: BASE_ICON_SIZE,
        });

        let unchanged = self.slots.len() == next_slots.len()
            && self
                .slots
                .iter()
                .zip(next_slots.iter())
                .all(|(a, b)| {
                    a.app_id == b.app_id
                        && a.is_pinned == b.is_pinned
                        && a.is_launcher_button == b.is_launcher_button
                        && a.window_ids == b.window_ids
                        && a.focused == b.focused
                        && a.any_minimized == b.any_minimized
                });

        let prev_fs = self.fullscreen_hidden;
        let prev_ov = self.overlapped_by_window;

        if !unchanged {
            self.slots = next_slots;
            self.recompute_layout();
            self.dirty = true;
        }
        self.update_overlap_and_hide_target(state);
        if prev_fs != self.fullscreen_hidden || prev_ov != self.overlapped_by_window {
            self.dirty = true;
        }
    }

    fn update_overlap_and_hide_target(&mut self, state: &WayfireStateSnapshot) {
        self.fullscreen_hidden =
            state.fullscreen_active || state.game_active || self.manual_game_mode;
        if self.fullscreen_hidden && self.context_menu.take().is_some() {
            self.dirty = true;
        }
        let out_w = state
            .focused_output
            .as_ref()
            .map(|o| o.geometry.width)
            .filter(|&w| w > 100.0)
            .unwrap_or(1920.0);
        let out_h = state
            .focused_output
            .as_ref()
            .map(|o| o.geometry.height)
            .filter(|&h| h > 100.0)
            .unwrap_or(1080.0);
        let out_id = state.focused_output.as_ref().map(|o| o.id as i64);

        let dock_w = (self.capsule_rect[2] as f64).max(160.0);
        let dock_x = (out_w - dock_w) * 0.5;
        let dock_top = out_h - (self.capsule_height() + CAPSULE_BOTTOM_OFFSET) as f64 - 4.0;

        self.overlapped_by_window = state.windows.iter().any(|w| {
            if !w.mapped || w.minimized {
                return false;
            }
            if let Some(oid) = out_id {
                if w.output_id >= 0 && w.output_id != oid {
                    return false;
                }
            }
            let wx = w.geometry.x;
            let wy = w.geometry.y;
            let ww = w.geometry.width;
            let wh = w.geometry.height;
            // Ignore windows on other workspaces outside output bounds
            if wx + ww <= 0.0 || wx >= out_w || wy + wh <= 0.0 || wy >= out_h {
                return false;
            }
            ww > 0.0
                && wh > 0.0
                && (wy + wh) > dock_top
                && wx < (dock_x + dock_w)
                && (wx + ww) > dock_x
        });

        self.refresh_hide_target();
    }

    pub fn apply_appearance(&mut self, icon_size: f32, magnify: f32, autohide: bool) {
        self.base_icon_size = icon_size.clamp(30.0, 64.0);
        self.max_magnify_scale = magnify.clamp(1.0, 1.85);
        self.autohide_enabled = autohide;
        self.recompute_layout();
        self.refresh_hide_target();
        self.dirty = true;
    }

    pub fn retune_springs(&mut self, stiffness: f32, damping: f32) {
        self.hover_presence.retune(stiffness, damping);
        self.hide_spring.retune(stiffness, damping);
        for slot in &mut self.slots {
            slot.scale_spring.retune(stiffness, damping);
            slot.bounce_spring.retune(stiffness * 0.85, damping * 0.65);
        }
    }

    fn capsule_height(&self) -> f32 {
        (self.base_icon_size + 22.0).clamp(52.0, 92.0)
    }

    fn refresh_hide_target(&mut self) {
        if self.fullscreen_hidden {
            self.pointer_inside = false;
            self.bottom_edge_hovered = false;
            self.hovered_idx = None;
            if self.context_menu.take().is_some() {
                self.dirty = true;
            }
            if (self.hide_spring.value - 1.0).abs() > 0.001
                || (self.hide_spring.target - 1.0).abs() > 0.001
            {
                self.hide_spring.snap(1.0);
                self.recompute_layout();
                self.dirty = true;
            }
            return;
        }
        let should_hide = self.autohide_enabled
            && self.overlapped_by_window
            && !self.bottom_edge_hovered
            && !self.pointer_inside;
        let target = if should_hide { 1.0 } else { 0.0 };
        if should_hide && self.context_menu.take().is_some() {
            self.dirty = true;
        }
        if (self.hide_spring.target - target).abs() > 0.001 {
            self.hide_spring.set_target(target);
            self.dirty = true;
        }
    }

    pub fn snap_hide_to_target(&mut self) {
        let target = self.hide_spring.target;
        self.hide_spring.snap(target);
        self.recompute_layout();
        self.dirty = true;
    }

    pub fn trigger_bounce(&mut self, slot_idx: usize) {
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.bounce_spring.velocity = 165.0;
            self.dirty = true;
        }
    }

    pub fn on_pointer_motion(&mut self, x: f64, y: f64) {
        if self.fullscreen_hidden {
            return;
        }
        let px = x as f32;
        let py = y as f32;
        let sh = self.surface_height as f32;
        let [cx, cy, cw, _ch] = self.capsule_rect;
        let near_bottom = py >= sh - 14.0 && px >= cx - 32.0 && px <= cx + cw + 32.0;
        let in_capsule = self.hide_spring.value < 0.45
            && px >= cx - 8.0
            && px <= cx + cw + 8.0
            && py >= cy - 22.0
            && py <= sh;

        let prev_px = self.pointer_x;
        let prev_in = self.pointer_inside;
        let prev_bottom = self.bottom_edge_hovered;
        let prev_hovered = self.hovered_idx;

        self.pointer_x = px;
        self.pointer_y = py;

        if let Some(menu) = &mut self.context_menu {
            if px >= menu.x && px <= menu.x + menu.width && py >= menu.y && py <= menu.y + menu.height {
                let row = ((py - menu.y - 8.0) / 28.0).floor() as usize;
                if row < menu.items.len() && menu.hovered_idx != Some(row) {
                    menu.hovered_idx = Some(row);
                    self.dirty = true;
                }
            } else if menu.hovered_idx.is_some() {
                menu.hovered_idx = None;
                self.dirty = true;
            }
        }

        self.bottom_edge_hovered = near_bottom || in_capsule;
        self.pointer_inside = in_capsule;
        self.hover_presence.set_target(if in_capsule { 1.0 } else { 0.0 });
        self.refresh_hide_target();
        self.update_hover_targets();

        if (in_capsule && (px - prev_px).abs() > 0.25)
            || prev_in != self.pointer_inside
            || prev_bottom != self.bottom_edge_hovered
            || prev_hovered != self.hovered_idx
        {
            self.dirty = true;
        }
    }

    pub fn on_pointer_leave(&mut self) {
        self.pointer_inside = false;
        self.bottom_edge_hovered = false;
        self.hovered_idx = None;
        self.hover_presence.set_target(0.0);
        self.refresh_hide_target();
        self.update_hover_targets();
        self.dirty = true;
    }

    pub fn on_pointer_button(
        &mut self,
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
    ) -> Option<DockAction> {
        if !pressed || self.hide_spring.value > 0.45 {
            return None;
        }
        self.pointer_x = x as f32;
        self.pointer_y = y as f32;

        // If context menu is open, handle clicks on it
        if let Some(menu) = self.context_menu.take() {
            if self.pointer_x >= menu.x
                && self.pointer_x <= menu.x + menu.width
                && self.pointer_y >= menu.y
                && self.pointer_y <= menu.y + menu.height
            {
                let row = ((self.pointer_y - menu.y - 8.0) / 28.0).floor() as usize;
                if let Some(item) = menu.items.get(row) {
                    self.dirty = true;
                    return Some(item.action.clone());
                }
            }
            self.dirty = true;
            if button != 0x111 {
                return None;
            }
        }

        // Check if clicked in capsule
        let [cx, cy, cw, ch] = self.capsule_rect;
        let inside_capsule = self.pointer_x >= cx
            && self.pointer_x <= cx + cw
            && self.pointer_y >= cy
            && self.pointer_y <= cy + ch;

        // Handle right click (button 0x111): open context menu tailored to hovered slot
        if button == 0x111 {
            if inside_capsule {
                let mut items = Vec::new();
                if let Some(idx) = self.hit_test_slot(self.pointer_x, self.pointer_y) {
                    let slot = &self.slots[idx];
                    if !slot.is_launcher_button {
                        if let Some(&wid) = slot.window_ids.first() {
                            items.push(ContextMenuItem {
                                label: if slot.any_minimized {
                                    "Развернуть окно".to_string()
                                } else {
                                    "Свернуть окно".to_string()
                                },
                                action: if slot.any_minimized {
                                    DockAction::RestoreAndFocusWindow(wid)
                                } else {
                                    DockAction::MinimizeWindow(wid)
                                },
                            });
                            if let Some(app) = &slot.desktop_app {
                                items.push(ContextMenuItem {
                                    label: "Новое окно".to_string(),
                                    action: DockAction::LaunchApp(app.clone()),
                                });
                            }
                            items.push(ContextMenuItem {
                                label: "Закрыть окно".to_string(),
                                action: DockAction::CloseWindow(wid),
                            });
                        } else if let Some(app) = &slot.desktop_app {
                            items.push(ContextMenuItem {
                                label: format!("Открыть {}", slot.label),
                                action: DockAction::LaunchApp(app.clone()),
                            });
                        }
                    }
                }
                if items.is_empty() {
                    items.push(ContextMenuItem {
                        label: "Все приложения (Win+D)".to_string(),
                        action: DockAction::ToggleLauncher,
                    });
                }
                items.push(ContextMenuItem {
                    label: "Настройки Glass...".to_string(),
                    action: DockAction::OpenSettings,
                });

                let menu_w = 216.0;
                let menu_h = items.len() as f32 * 28.0 + 12.0;
                let menu_x = (self.pointer_x - menu_w * 0.5).clamp(8.0, self.surface_width as f32 - menu_w - 8.0);
                let menu_y = (cy - menu_h - 10.0).max(4.0);
                self.context_menu = Some(DockContextMenu {
                    x: menu_x,
                    y: menu_y,
                    width: menu_w,
                    height: menu_h,
                    items,
                    hovered_idx: None,
                });
                self.dirty = true;
                return None;
            }
        }

        let idx = self.hit_test_slot(self.pointer_x, self.pointer_y)?;

        if button == 0x110 {
            // Left click
            if self.slots[idx].is_launcher_button {
                self.trigger_bounce(idx);
                return Some(DockAction::ToggleLauncher);
            }

            let window_ids = &self.slots[idx].window_ids;
            if !window_ids.is_empty() {
                if self.slots[idx].any_minimized {
                    let wid = window_ids[0];
                    self.trigger_bounce(idx);
                    return Some(DockAction::RestoreAndFocusWindow(wid));
                }
                if self.slots[idx].focused && window_ids.len() == 1 {
                    return Some(DockAction::MinimizeWindow(window_ids[0]));
                }
                let wid = window_ids[0];
                return Some(DockAction::FocusWindow(wid));
            }

            if let Some(app) = self.slots[idx].desktop_app.clone() {
                self.trigger_bounce(idx);
                return Some(DockAction::LaunchApp(app));
            }
        } else if button == 0x112 {
            // Middle click: spawn fresh instance
            if let Some(app) = self.slots[idx].desktop_app.clone() {
                self.trigger_bounce(idx);
                return Some(DockAction::LaunchApp(app));
            }
        }

        None
    }

    pub fn on_pointer_axis(&mut self, delta_y: f64) -> Option<DockAction> {
        if self.hide_spring.value > 0.45 {
            return None;
        }
        let idx = self.hovered_idx?;
        let slot = self.slots.get(idx)?;
        let &wid = slot.window_ids.first()?;
        if delta_y < 0.0 {
            if slot.any_minimized {
                Some(DockAction::RestoreAndFocusWindow(wid))
            } else {
                Some(DockAction::FocusWindow(wid))
            }
        } else if delta_y > 0.0 && !slot.any_minimized {
            Some(DockAction::MinimizeWindow(wid))
        } else {
            None
        }
    }

    fn hit_test_slot(&self, px: f32, py: f32) -> Option<usize> {
        let [_, cy, _, ch] = self.capsule_rect;
        if py < cy - 26.0 || py > cy + ch + 4.0 {
            return None;
        }
        self.slots
            .iter()
            .enumerate()
            .find(|(_, s)| (px - s.center_x).abs() <= s.width * 0.5)
            .map(|(idx, _)| idx)
    }

    fn update_hover_targets(&mut self) {
        if !self.pointer_inside {
            self.hovered_idx = None;
            for slot in &mut self.slots {
                slot.scale_spring.set_target(1.0);
            }
            return;
        }

        let presence = self.hover_presence.value.max(if self.pointer_inside { 1.0 } else { 0.0 });
        let mut best_idx = None;
        let mut best_dist = f32::MAX;

        for (i, slot) in self.slots.iter_mut().enumerate() {
            let d = (self.pointer_x - slot.center_x).abs();
            if d < best_dist && d <= slot.width * 0.55 {
                best_dist = d;
                best_idx = Some(i);
            }
            if d < HOVER_INFLUENCE_RADIUS {
                let influence = 0.5 * (1.0 + (PI * d / HOVER_INFLUENCE_RADIUS).cos());
                let target = 1.0 + (self.max_magnify_scale - 1.0) * influence * presence;
                slot.scale_spring.set_target(target);
            } else {
                slot.scale_spring.set_target(1.0);
            }
        }

        self.hovered_idx = best_idx;
    }

    pub fn tick(&mut self, dt_secs: f32) -> bool {
        let mut changed = false;
        if self.hide_spring.step(dt_secs) {
            changed = true;
        }
        if self.hover_presence.step(dt_secs) {
            changed = true;
        }
        if self.pointer_inside {
            self.update_hover_targets();
        }
        for slot in &mut self.slots {
            if slot.scale_spring.step(dt_secs) {
                changed = true;
            }
            if slot.bounce_spring.step(dt_secs) {
                changed = true;
            }
        }
        if changed {
            self.recompute_layout();
            self.dirty = true;
        }
        self.dirty || self.needs_animation()
    }

    pub fn needs_animation(&self) -> bool {
        !self.hide_spring.is_settled()
            || !self.hover_presence.is_settled()
            || self
                .slots
                .iter()
                .any(|s| !s.scale_spring.is_settled() || !s.bounce_spring.is_settled())
    }

    fn visibility_and_slide(&self) -> (f32, f32) {
        let t = self.hide_spring.value.clamp(0.0, 1.0);
        let cap_h = self.capsule_height();
        let slide_y = t * (cap_h + CAPSULE_BOTTOM_OFFSET + 20.0);
        let vis_alpha = (1.0 - t * 1.15).clamp(0.0, 1.0);
        (vis_alpha, slide_y)
    }

    fn recompute_layout(&mut self) {
        let sw = self.surface_width as f32;
        let sh = self.surface_height as f32;
        let cap_h = self.capsule_height();
        let (_, slide_y) = self.visibility_and_slide();
        let capsule_y = sh - cap_h - CAPSULE_BOTTOM_OFFSET + slide_y;

        let sep_extra = if self.slots.len() > 1 { 14.0 } else { 0.0 };
        let mut content_w = sep_extra;
        for slot in &mut self.slots {
            let s = slot.scale_spring.value.clamp(0.95, 1.9);
            slot.icon_size = self.base_icon_size * s;
            slot.width = slot.icon_size + BASE_SLOT_GAP;
            content_w += slot.width;
        }

        let capsule_w = (content_w + CAPSULE_PAD_X * 2.0).min(sw - 16.0).max(96.0);
        let capsule_x = ((sw - capsule_w) * 0.5).round();
        self.capsule_rect = [capsule_x, capsule_y, capsule_w, cap_h];

        let mut cursor_x = capsule_x + CAPSULE_PAD_X;
        let base_bottom_y = capsule_y + cap_h - 14.0;
        let total = self.slots.len();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if total > 1 && i == total - 1 && slot.is_launcher_button {
                cursor_x += sep_extra;
            }
            slot.center_x = cursor_x + slot.width * 0.5;
            let hop = slot.bounce_spring.value.max(0.0);
            slot.icon_y = base_bottom_y - slot.icon_size - hop;
            cursor_x += slot.width;
        }
    }

    pub fn sync_regions(&mut self, wayland: &WaylandAppState, ipc: &mut WayfireIpc) {
        let [cx, cy, cw, ch] = self.capsule_rect;
        if cw <= 0.0 || ch <= 0.0 {
            return;
        }

        let (vis_alpha, _) = self.visibility_and_slide();
        if vis_alpha <= 0.02 || cy >= self.surface_height as f32 {
            ipc.set_glass_region(
                DOCK_APP_ID,
                GlassRegion {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                    corner_radius: 0.0,
                },
            );
        } else {
            let clipped_h = (self.surface_height as f32 - cy).clamp(0.0, ch);
            ipc.set_glass_region(
                DOCK_APP_ID,
                GlassRegion {
                    x: cx as f64,
                    y: cy as f64,
                    width: cw as f64,
                    height: clipped_h as f64,
                    corner_radius: CAPSULE_RADIUS as f64,
                },
            );
        }

        let sh = self.surface_height as i32;
        let sw = self.surface_width as i32;
        let rect = if self.fullscreen_hidden {
            (0, 0, 0, 0)
        } else if vis_alpha <= 0.05 {
            // Keep a narrow 4px bottom-edge hot trigger bar so moving cursor down pops the Dock up
            let rx = (cx - 24.0).floor().max(0.0) as i32;
            let rw = (cw + 48.0).ceil().min((sw - rx).max(4) as f32) as i32;
            (rx, (sh - 4).max(0), rw.max(4), 4)
        } else {
            let rx = (cx - 8.0).floor().max(0.0) as i32;
            let ry = (cy - 22.0).floor().max(0.0) as i32;
            let rw = (cw + 16.0).ceil().min((sw - rx).max(4) as f32) as i32;
            let rh = (sh - ry).max(4);
            (rx, ry, rw, rh)
        };

        if self.last_input_rect != Some(rect) {
            if let Some(surf) = wayland.surface(SurfaceRole::Dock) {
                if let Ok(region) = Region::new(&wayland.compositor_state) {
                    if rect.2 > 0 && rect.3 > 0 {
                        region.add(rect.0, rect.1, rect.2, rect.3);
                    }
                    surf.wl_surface().set_input_region(Some(region.wl_region()));
                    self.last_input_rect = Some(rect);
                }
            }
        }
    }

    pub fn build_draw_list(
        &mut self,
        ctx: &mut RenderContext,
        apps: &mut AppRegistry,
        draw: &mut DrawList,
    ) {
        draw.clear();
        if self.surface_width == 0 || self.surface_height == 0 || self.slots.is_empty() {
            return;
        }

        self.recompute_layout();
        let (vis_alpha, _) = self.visibility_and_slide();
        if vis_alpha <= 0.01 {
            return;
        }

        let [cx, cy, cw, ch] = self.capsule_rect;
        let scale = self.scale as f32;
        let target_icon_px = (self.base_icon_size * self.max_magnify_scale * scale).round() as u32;

        // Soft ambient shadow under Dock capsule
        draw.push_soft_shadow(
            cx + 2.0,
            cy + 4.0,
            cw - 4.0,
            ch - 2.0,
            CAPSULE_RADIUS,
            10.0,
            [0.0, 0.0, 0.0, 0.24 * vis_alpha],
        );

        // Neutral transparent frosted glass overlay + top sheen glaze
        draw.push_rounded_rect_glass(
            cx,
            cy,
            cw,
            ch,
            CAPSULE_RADIUS,
            [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * vis_alpha],
            [GLASS_BORDER[0], GLASS_BORDER[1], GLASS_BORDER[2], GLASS_BORDER[3] * vis_alpha],
            1.0,
            0.055 * vis_alpha,
        );

        // Inner top specular sheen line
        draw.push_rounded_rect(
            cx + CAPSULE_RADIUS * 0.6,
            cy + 1.5,
            (cw - CAPSULE_RADIUS * 1.2).max(1.0),
            1.0,
            0.5,
            [1.0, 1.0, 1.0, 0.22 * vis_alpha],
        );

        let total = self.slots.len();
        for (i, slot) in self.slots.iter().enumerate() {
            // Divider before Launcher utility button
            if total > 1 && i == total - 1 && slot.is_launcher_button {
                let div_x = slot.center_x - slot.width * 0.5 - 7.0;
                draw.push_rounded_rect(
                    div_x,
                    cy + 13.0,
                    1.2,
                    ch - 26.0,
                    0.6,
                    [1.0, 1.0, 1.0, 0.24 * vis_alpha],
                );
            }

            let ix = slot.center_x - slot.icon_size * 0.5;
            let iy = slot.icon_y;
            let isize = slot.icon_size;

            // Subtle shadow under lifted/hovered icon
            if isize > self.base_icon_size + 2.0 {
                draw.push_soft_shadow(
                    ix + 2.0,
                    iy + 4.0,
                    isize - 4.0,
                    isize - 2.0,
                    isize * 0.22,
                    6.0,
                    [0.0, 0.0, 0.0, 0.20 * vis_alpha],
                );
            }

            if slot.is_launcher_button {
                draw.push_rounded_rect_bordered(
                    ix + 2.0,
                    iy + 2.0,
                    isize - 4.0,
                    isize - 4.0,
                    isize * 0.24,
                    [GLASS_HOVER_CAPSULE[0], GLASS_HOVER_CAPSULE[1], GLASS_HOVER_CAPSULE[2], GLASS_HOVER_CAPSULE[3] * vis_alpha],
                    [1.0, 1.0, 1.0, 0.30 * vis_alpha],
                    1.0,
                );
                let dot_r = (isize * 0.085).max(3.0);
                let step = isize * 0.22;
                let gx = slot.center_x;
                let gy = iy + isize * 0.5;
                for row in -1..=1 {
                    for col in -1..=1 {
                        draw.push_circle(
                            gx + col as f32 * step,
                            gy + row as f32 * step,
                            dot_r,
                            [1.0, 1.0, 1.0, 0.92 * vis_alpha],
                        );
                    }
                }
            } else if let Some(icon) =
                ctx.get_or_upload_icon(apps, &slot.icon_name, &slot.label, target_icon_px)
            {
                let alpha = (if !slot.window_ids.is_empty() && slot.any_minimized {
                    0.72
                } else {
                    1.0
                }) * vis_alpha;
                draw.push_icon(&icon, ix, iy, isize, isize, alpha, 0.0);
            }

            // Active / Running pill indicator beneath icon (macOS Tahoe pill highlight)
            if !slot.window_ids.is_empty() {
                let pill_y = cy + ch - 7.5;
                let (pill_w, pill_col) = if slot.focused {
                    (12.0, [1.0, 1.0, 1.0, 0.98 * vis_alpha])
                } else if slot.any_minimized {
                    (5.0, [1.0, 0.78, 0.32, 0.92 * vis_alpha])
                } else {
                    (5.0, [1.0, 1.0, 1.0, 0.72 * vis_alpha])
                };
                draw.push_rounded_rect(
                    slot.center_x - pill_w * 0.5,
                    pill_y,
                    pill_w,
                    3.2,
                    1.6,
                    pill_col,
                );
            }
        }

        // Floating tooltip above hovered slot
        if vis_alpha > 0.75 {
            if let Some(h_idx) = self.hovered_idx {
                if let Some(slot) = self.slots.get(h_idx) {
                    let tip_text = &slot.label;
                    let tm = ctx.measure_text(tip_text, FontWeight::Semibold, 12.0, scale);
                    let tw = (tm.width + 20.0).max(46.0);
                    let th = 24.0;
                    let tx = (slot.center_x - tw * 0.5).clamp(6.0, self.surface_width as f32 - tw - 6.0);
                    let ty = (slot.icon_y - th - 8.0).max(4.0);

                    draw.push_soft_shadow(tx, ty + 2.0, tw, th, 8.0, 6.0, [0.0, 0.0, 0.0, 0.30 * vis_alpha]);
                    draw.push_rounded_rect_bordered(
                        tx,
                        ty,
                        tw,
                        th,
                        8.0,
                        [0.14, 0.14, 0.14, 0.80 * vis_alpha],
                        [GLASS_BORDER[0], GLASS_BORDER[1], GLASS_BORDER[2], GLASS_BORDER[3] * vis_alpha],
                        1.0,
                    );
                    draw.push_text_shadowed(
                        ctx,
                        tip_text,
                        tx + (tw - tm.width) * 0.5,
                        ty + 16.0,
                        FontWeight::Semibold,
                        12.0,
                        scale,
                        [1.0, 1.0, 1.0, 0.98 * vis_alpha],
                    );
                }
            }
        }

        // Render Right-Click Context Menu if active
        if let Some(menu) = &self.context_menu {
            draw.push_soft_shadow(
                menu.x + 2.0,
                menu.y + 4.0,
                menu.width - 4.0,
                menu.height - 2.0,
                14.0,
                12.0,
                [0.0, 0.0, 0.0, 0.55 * vis_alpha],
            );
            draw.push_rounded_rect_bordered(
                menu.x,
                menu.y,
                menu.width,
                menu.height,
                14.0,
                [0.12, 0.13, 0.16, 0.95 * vis_alpha],
                [1.0, 1.0, 1.0, 0.32 * vis_alpha],
                1.2,
            );

            for (idx, item) in menu.items.iter().enumerate() {
                let iy = menu.y + 8.0 + idx as f32 * 28.0;
                let hovered = menu.hovered_idx == Some(idx);
                if hovered {
                    draw.push_rounded_rect(
                        menu.x + 6.0,
                        iy,
                        menu.width - 12.0,
                        26.0,
                        7.0,
                        [1.0, 1.0, 1.0, 0.18 * vis_alpha],
                    );
                }
                draw.push_text_shadowed(
                    ctx,
                    &item.label,
                    menu.x + 16.0,
                    iy + 18.0,
                    FontWeight::Semibold,
                    12.0,
                    scale,
                    [1.0, 1.0, 1.0, 0.98 * vis_alpha],
                );
            }
        }
    }
}

fn slot_identity(slot: &DockSlot) -> String {
    if slot.is_launcher_button {
        "launcher".to_string()
    } else if slot.is_pinned {
        format!("pin:{}", slot.app_id)
    } else {
        format!("run:{}", normalize_app_key(&slot.app_id, &slot.label))
    }
}

fn take_prev_springs(prev: &mut Vec<(String, Spring, Spring)>, ident: &str) -> (Spring, Spring) {
    if let Some(pos) = prev.iter().position(|(k, _, _)| k == ident) {
        let (_, s, b) = prev.swap_remove(pos);
        (s, b)
    } else {
        (Spring::dock_scale(1.0), Spring::bounce(0.0))
    }
}

fn discover_default_pinned(apps: &AppRegistry) -> Vec<String> {
    let candidate_groups: [&[&str]; 6] = [
        &["kitty", "alacritty", "foot", "wezterm", "org.kde.konsole"],
        &[
            "firefox",
            "org.mozilla.firefox",
            "chromium",
            "google-chrome",
            "brave-browser",
            "zen-browser",
        ],
        &["thunar", "org.kde.dolphin", "org.gnome.Nautilus", "nemo", "pcmanfm"],
        &["antigravity", "code", "codium", "dev.zed.Zed", "neovide"],
        &["org.telegram.desktop", "discord", "vesktop"],
        &["steam", "com.valvesoftware.Steam", "lutris", "heroic"],
    ];

    let mut pinned = Vec::new();
    for group in candidate_groups {
        for cand in group {
            if apps.find_by_app_id(cand).is_some() {
                pinned.push((*cand).to_string());
                break;
            }
        }
    }
    if pinned.is_empty() {
        pinned.push("kitty".to_string());
    }
    pinned
}

fn window_matches_pin(w: &crate::ipc::WindowInfo, pin_id: &str, pin_app: Option<&DesktopApp>) -> bool {
    let win_id = w.app_id.trim();
    if win_id.is_empty() {
        return false;
    }
    let w_low = win_id.to_lowercase();
    let p_low = pin_id.to_lowercase();
    if w_low == p_low
        || w_low.rsplit('.').next() == Some(p_low.rsplit('.').next().unwrap_or(&p_low))
    {
        return true;
    }
    if let Some(app) = pin_app {
        if !app.wm_class.is_empty() && app.wm_class.eq_ignore_ascii_case(win_id) {
            return true;
        }
        if app.desktop_id.eq_ignore_ascii_case(win_id) {
            return true;
        }
    }
    false
}

fn normalize_app_key(app_id: &str, fallback: &str) -> String {
    let src = if app_id.trim().is_empty() {
        fallback
    } else {
        app_id
    };
    src.trim().to_lowercase()
}

fn pretty_name(raw: &str) -> String {
    let base = raw.rsplit('.').next().unwrap_or(raw);
    let mut chars = base.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => "App".to_string(),
    }
}
