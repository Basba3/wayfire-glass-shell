#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;

use chrono::Local;
use smithay_client_toolkit::reexports::calloop::channel as calloop_channel;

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
    ToggleControlCenter,
    ToggleGameMode,
    MediaPlayPause,
    MediaNext,
    ExitWidgetEditMode,
    SwitchWorkspace(i32, i32),
    ToggleExpo,
    ToggleGlass,
    ToggleAudioMute,
    StepAudioVolume(i32),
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
    WifiStatus,
    MediaPill,
    GameBadge,
    WidgetEditDone,
    Workspace(i32, i32),
    Expo,
    GlassToggle,
    Volume,
    TrayItem(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioStatus {
    pub percent: u8,
    pub muted: bool,
}

#[derive(Debug, Clone)]
pub struct BatteryStatus {
    pub percent: u8,
    pub charging: bool,
}

pub struct AudioWatcherHandle {
    child_pid: AtomicI32,
}

impl AudioWatcherHandle {
    pub fn shutdown(&self) {
        let pid = self.child_pid.swap(-1, Ordering::SeqCst);
        if pid > 0 {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
}

pub fn start_audio_watcher() -> (std::sync::Arc<AudioWatcherHandle>, calloop_channel::Channel<AudioStatus>) {
    let (tx, rx) = calloop_channel::channel::<AudioStatus>();
    let handle = std::sync::Arc::new(AudioWatcherHandle {
        child_pid: AtomicI32::new(-1),
    });
    let h_clone = std::sync::Arc::clone(&handle);
    let _ = thread::Builder::new()
        .name("wayfire-audio-watch".into())
        .spawn(move || {
            let Ok(mut child) = Command::new("pactl")
                .arg("subscribe")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };
            h_clone.child_pid.store(child.id() as i32, Ordering::SeqCst);
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                let mut last_sent = read_system_audio();
                if let Some(st) = last_sent {
                    let _ = tx.send(st);
                }
                for line in reader.lines().map_while(Result::ok) {
                    if !line.contains("sink") {
                        continue;
                    }
                    if let Some(st) = read_system_audio() {
                        if Some(st) != last_sent {
                            last_sent = Some(st);
                            if tx.send(st).is_err() {
                                break;
                            }
                        }
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        });
    (handle, rx)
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
    ws_slide_spring: Spring,
    ws_initialized: bool,
    hitboxes: Vec<MenuHitbox>,
    uploaded_tray_revs: HashMap<String, (u64, u32)>,
    battery: Option<BatteryStatus>,
    audio: Option<AudioStatus>,
    clock_text: String,
    active_app_label: String,
    active_window_title: String,
    wifi_ssid: String,
    wifi_enabled: bool,
    bt_connected: bool,
    manual_game_mode: bool,
    media_text: String,
    media_playing: bool,
    last_ipc_sig: (String, String, i32, i32, i32, i32, bool, bool, bool, bool),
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
            ws_slide_spring: Spring::snappy(0.0),
            ws_initialized: false,
            hitboxes: Vec::with_capacity(24),
            uploaded_tray_revs: HashMap::new(),
            battery: None,
            audio: read_system_audio(),
            clock_text: String::new(),
            active_app_label: "Desktop".to_string(),
            active_window_title: String::new(),
            wifi_ssid: String::new(),
            wifi_enabled: true,
            bt_connected: false,
            manual_game_mode: false,
            media_text: String::new(),
            media_playing: false,
            last_ipc_sig: (
                String::new(),
                String::new(),
                -1,
                -1,
                0,
                0,
                false,
                false,
                false,
                false,
            ),
        };
        bar.refresh_clock_and_battery();
        bar
    }

    pub fn set_sys_status(
        &mut self,
        wifi_enabled: bool,
        wifi_ssid: &str,
        bt_connected: bool,
        media_text: &str,
        media_playing: bool,
    ) {
        if self.wifi_enabled != wifi_enabled
            || self.wifi_ssid != wifi_ssid
            || self.bt_connected != bt_connected
            || self.media_text != media_text
            || self.media_playing != media_playing
        {
            self.wifi_enabled = wifi_enabled;
            self.wifi_ssid = wifi_ssid.to_string();
            self.bt_connected = bt_connected;
            self.media_text = media_text.to_string();
            self.media_playing = media_playing;
            self.dirty = true;
        }
    }

    pub fn set_manual_game_mode(&mut self, active: bool) {
        if self.manual_game_mode != active {
            self.manual_game_mode = active;
            self.dirty = true;
        }
    }

    pub fn set_audio_status(&mut self, status: AudioStatus) {
        if self.audio != Some(status) {
            self.audio = Some(status);
            self.dirty = true;
        }
    }

    pub fn step_audio_optimistic(&mut self, delta: i32) {
        if let Some(mut st) = self.audio {
            let next = (st.percent as i32 + delta).clamp(0, 100) as u8;
            st.percent = next;
            if delta > 0 {
                st.muted = false;
            }
            self.audio = Some(st);
            self.dirty = true;
        }
    }

    pub fn toggle_mute_optimistic(&mut self) {
        if let Some(mut st) = self.audio {
            st.muted = !st.muted;
            self.audio = Some(st);
            self.dirty = true;
        }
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
        self.ws_slide_spring.retune(stiffness * 1.1, damping * 0.95);
    }

    pub fn sync_wayfire_state(&mut self, state: &WayfireStateSnapshot, apps: &AppRegistry) {
        let (ws_x, ws_y, ws_cols, ws_rows) = if let Some(out) = &state.focused_output {
            let cols = out.workspace.grid_width.clamp(1, 8);
            let rows = out.workspace.grid_height.clamp(1, 8);
            let ws_idx = (out.workspace.y * cols + out.workspace.x) as f32;
            if !self.ws_initialized {
                self.ws_slide_spring.snap(ws_idx);
                self.ws_initialized = true;
            } else {
                self.ws_slide_spring.set_target(ws_idx);
            }
            (out.workspace.x, out.workspace.y, cols, rows)
        } else {
            (-1, -1, 0, 0)
        };

        let next_sig = (
            state.active_app_id.clone(),
            state.active_title.clone(),
            ws_x,
            ws_y,
            ws_cols,
            ws_rows,
            state.fullscreen_active,
            state.game_active,
            state.liquid_glass_available,
            state.liquid_glass_enabled,
        );
        if next_sig == self.last_ipc_sig {
            return;
        }
        self.last_ipc_sig = next_sig;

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

        self.active_app_label = next_label;
        self.active_window_title = next_title;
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

        match button {
            0x110 => Some(hb.action.clone()),
            0x111 => match hb.id {
                HitTarget::Settings | HitTarget::WifiStatus => Some(MenuAction::ToggleSettings),
                HitTarget::MediaPill => Some(MenuAction::MediaNext),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn on_pointer_axis(&mut self, delta_y: f64) -> Option<MenuAction> {
        if self.hovered == Some(HitTarget::Volume) {
            let delta = if delta_y < 0.0 { 5 } else { -5 };
            return Some(MenuAction::StepAudioVolume(delta));
        }
        None
    }

    pub fn tick(&mut self, dt_secs: f32) -> bool {
        let mut animating = false;
        if !self.hover_anim.is_settled() && self.hover_anim.step(dt_secs) {
            animating = true;
            self.dirty = true;
        }
        if !self.ws_slide_spring.is_settled() && self.ws_slide_spring.step(dt_secs) {
            animating = true;
            self.dirty = true;
        }
        let _ = animating;
        self.dirty || self.needs_animation()
    }

    pub fn needs_animation(&self) -> bool {
        !self.hover_anim.is_settled() || !self.ws_slide_spring.is_settled()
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
        draw.push_rounded_rect_glass(
            0.0,
            0.0,
            w,
            h,
            MENUBAR_RADIUS,
            GLASS_FILL,
            GLASS_BORDER,
            1.0,
            0.045,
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

        // Smooth spring-sliding active workspace pill behind numbers
        let active_slide = self.ws_slide_spring.value.clamp(0.0, (total_ws - 1).max(0) as f32);
        let active_px = group_x + pad_x + active_slide * (pill_w + pill_gap);
        draw.push_rounded_rect_glass(
            active_px,
            pill_y,
            pill_w,
            pill_h,
            pill_h * 0.5,
            GLASS_ACTIVE_CAPSULE,
            [1.0, 1.0, 1.0, 0.30],
            1.0,
            0.06,
        );

        for idx in 0..total_ws {
            let wx = idx % cols;
            let wy = idx / cols;
            let active = wx == ws.x && wy == ws.y;
            let hovered = self.hovered == Some(HitTarget::Workspace(wx, wy));

            if !active && hovered {
                draw.push_rounded_rect_bordered(
                    ws_x,
                    pill_y,
                    pill_w,
                    pill_h,
                    pill_h * 0.5,
                    GLASS_HOVER_CAPSULE,
                    [0.0, 0.0, 0.0, 0.0],
                    0.0,
                );
            }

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

        // Control Center sliders pill button (Left-click: Control Center, Right-click: Settings)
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
                action: MenuAction::ToggleControlCenter,
                tray_key: None,
            });
            right_cursor = sx - 8.0;
        }

        // Compact Wi-Fi / Bluetooth status pill (opens Control Center)
        {
            let net_txt = if !self.wifi_enabled {
                "Wi-Fi off".to_string()
            } else if !self.wifi_ssid.is_empty() {
                clip_chars(&self.wifi_ssid, 12)
            } else {
                "Net".to_string()
            };
            let nm = ctx.measure_text(&net_txt, FontWeight::Semibold, 11.0, scale);
            let bt_extra = if self.bt_connected { 8.0 } else { 0.0 };
            let nw = (22.0 + nm.width + bt_extra + 10.0).max(48.0);
            let nx = right_cursor - nw;
            let ny = 4.5;
            let nh = h - 9.0;
            let hovered = self.hovered == Some(HitTarget::WifiStatus);
            draw.push_rounded_rect_bordered(
                nx,
                ny,
                nw,
                nh,
                nh * 0.5,
                if hovered {
                    GLASS_ACTIVE_CAPSULE
                } else {
                    GLASS_FILL
                },
                GLASS_BORDER,
                1.0,
            );
            let wx = nx + 11.5;
            let wy = h * 0.5 + 3.5;
            let w_col = if self.wifi_enabled {
                [0.45, 0.85, 1.0, 0.96]
            } else {
                [1.0, 1.0, 1.0, 0.35]
            };
            draw.push_circle(wx, wy, 1.4, w_col);
            draw.push_rounded_rect(wx - 3.0, wy - 3.2, 6.0, 1.4, 0.7, w_col);
            draw.push_rounded_rect(wx - 5.0, wy - 6.0, 10.0, 1.4, 0.7, w_col);
            draw.push_text_shadowed(
                ctx,
                &net_txt,
                nx + 20.0,
                baseline_main - 0.5,
                FontWeight::Semibold,
                11.0,
                scale,
                [1.0, 1.0, 1.0, if self.wifi_enabled { 0.92 } else { 0.56 }],
            );
            if self.bt_connected {
                draw.push_circle(nx + nw - 8.5, h * 0.5, 2.5, [0.35, 0.68, 1.0, 0.95]);
            }
            self.hitboxes.push(MenuHitbox {
                id: HitTarget::WifiStatus,
                x: nx,
                y: 0.0,
                w: nw,
                h,
                action: MenuAction::ToggleControlCenter,
                tray_key: None,
            });
            right_cursor = nx - 8.0;
        }

        // Interactive Audio Volume pill (Click = Mute, Wheel = +/- 5%)
        if let Some(aud) = self.audio {
            let vol_txt = if aud.muted {
                "Muted".to_string()
            } else {
                format!("{}%", aud.percent)
            };
            let vm = ctx.measure_text(&vol_txt, FontWeight::Semibold, 11.5, scale);
            let vw = (24.0 + vm.width + 12.0).max(52.0);
            let vx = right_cursor - vw;
            let vy = 4.5;
            let vh = h - 9.0;
            let hovered = self.hovered == Some(HitTarget::Volume);
            let fill = if aud.muted {
                [1.0, 0.36, 0.36, if hovered { 0.24 } else { 0.14 }]
            } else if hovered {
                GLASS_ACTIVE_CAPSULE
            } else {
                GLASS_FILL
            };
            let bdr = if aud.muted {
                [1.0, 0.52, 0.52, 0.40]
            } else {
                GLASS_BORDER
            };
            draw.push_rounded_rect_bordered(vx, vy, vw, vh, vh * 0.5, fill, bdr, 1.0);

            // Vector speaker cone + dynamic level bars
            let sp_x = vx + 9.0;
            let sp_y = h * 0.5;
            let icon_col = if aud.muted {
                [1.0, 0.62, 0.62, 0.96]
            } else {
                [1.0, 1.0, 1.0, 0.94]
            };
            draw.push_rounded_rect(sp_x, sp_y - 2.2, 2.8, 4.4, 0.7, icon_col);
            draw.push_rounded_rect(sp_x + 2.4, sp_y - 3.8, 3.0, 7.6, 1.0, icon_col);
            if aud.muted {
                draw.push_rounded_rect(sp_x + 7.2, sp_y - 1.2, 3.8, 1.8, 0.6, [1.0, 0.48, 0.48, 0.95]);
            } else {
                if aud.percent > 5 {
                    draw.push_rounded_rect(sp_x + 7.0, sp_y - 2.0, 1.6, 4.0, 0.8, icon_col);
                }
                if aud.percent > 35 {
                    draw.push_rounded_rect(sp_x + 9.4, sp_y - 3.4, 1.6, 6.8, 0.8, icon_col);
                }
                if aud.percent > 70 {
                    draw.push_rounded_rect(sp_x + 11.8, sp_y - 4.8, 1.6, 9.6, 0.8, icon_col);
                }
            }

            draw.push_text_shadowed(
                ctx,
                &vol_txt,
                vx + 24.5,
                baseline_main - 0.5,
                FontWeight::Semibold,
                11.5,
                scale,
                [1.0, 1.0, 1.0, 0.94],
            );
            self.hitboxes.push(MenuHitbox {
                id: HitTarget::Volume,
                x: vx,
                y: 0.0,
                w: vw,
                h,
                action: MenuAction::ToggleAudioMute,
                tray_key: None,
            });
            right_cursor = vx - 8.0;
        }

        // Liquid Glass / Game bypass indicator pill
        if state.fullscreen_active || state.game_active || self.manual_game_mode {
            let badge_label = "GAME";
            let bm = ctx.measure_text(badge_label, FontWeight::Semibold, 11.0, scale);
            let bw = bm.width + 20.0;
            let bx = right_cursor - bw;
            let by = 5.0;
            let bh = h - 10.0;
            let hovered = self.hovered == Some(HitTarget::GameBadge);
            draw.push_rounded_rect_bordered(
                bx,
                by,
                bw,
                bh,
                bh * 0.5,
                if hovered {
                    [0.24, 0.88, 0.50, 0.36]
                } else {
                    [0.18, 0.82, 0.45, 0.25]
                },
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
            self.hitboxes.push(MenuHitbox {
                id: HitTarget::GameBadge,
                x: bx,
                y: 0.0,
                w: bw,
                h,
                action: MenuAction::ToggleGameMode,
                tray_key: None,
            });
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

        // 5. Compact Now Playing Media pill when MPRIS track active & space available
        if !self.media_text.is_empty() {
            let media_lbl = clip_chars(&self.media_text, 22);
            let mm = ctx.measure_text(&media_lbl, FontWeight::Regular, 11.0, scale);
            let mw = (24.0 + mm.width + 10.0).min(190.0);
            if tray_x - mw >= center_limit + 6.0 {
                let mx = tray_x - mw;
                let my = 4.5;
                let mh = h - 9.0;
                let hovered = self.hovered == Some(HitTarget::MediaPill);
                draw.push_rounded_rect_bordered(
                    mx,
                    my,
                    mw,
                    mh,
                    mh * 0.5,
                    if hovered {
                        GLASS_ACTIVE_CAPSULE
                    } else {
                        GLASS_FILL
                    },
                    GLASS_BORDER,
                    1.0,
                );
                let dot_col = if self.media_playing {
                    [0.36, 0.92, 0.58, 0.96]
                } else {
                    [1.0, 1.0, 1.0, 0.48]
                };
                if self.media_playing {
                    draw.push_circle(mx + 11.0, h * 0.5, 3.2, dot_col);
                } else {
                    draw.push_rounded_rect(mx + 8.5, h * 0.5 - 3.5, 2.0, 7.0, 0.7, dot_col);
                    draw.push_rounded_rect(mx + 11.5, h * 0.5 - 3.5, 2.0, 7.0, 0.7, dot_col);
                }
                draw.push_text_shadowed(
                    ctx,
                    &media_lbl,
                    mx + 19.0,
                    baseline_main - 0.5,
                    FontWeight::Regular,
                    11.0,
                    scale,
                    [1.0, 1.0, 1.0, 0.92],
                );
                self.hitboxes.push(MenuHitbox {
                    id: HitTarget::MediaPill,
                    x: mx,
                    y: 0.0,
                    w: mw,
                    h,
                    action: MenuAction::MediaPlayPause,
                    tray_key: None,
                });
            }
        }
    }
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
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

pub fn read_system_audio() -> Option<AudioStatus> {
    let out = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let muted = text.contains("[MUTED]");
    let num_str = text
        .split_whitespace()
        .find_map(|tok| tok.parse::<f32>().ok())?;
    let percent = (num_str * 100.0).round().clamp(0.0, 150.0) as u8;
    Some(AudioStatus { percent, muted })
}
