#![allow(dead_code)]

use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::anim::Spring;
use crate::ipc::{GlassRegion, WayfireIpc};
use crate::render::{
    DrawList, FontWeight, RenderContext, GLASS_BORDER, GLASS_FILL, GLASS_HOVER_CAPSULE,
    GLASS_PANEL_FILL,
};
use crate::sysinfo::{SysCmd, SystemSnapshot};
use crate::wayland::{SurfaceRole, WaylandAppState};

pub const CONTROL_APP_ID: &str = "wayfire-glass-control";
pub const CONTROL_WIDTH: u32 = 382;
pub const CONTROL_HEIGHT: u32 = 548;

const MARGIN: f32 = 10.0;
const CARD_RADIUS: f32 = 22.0;

#[derive(Debug, Clone)]
pub enum ControlAction {
    Close,
    OpenSettings,
    OpenSystemSettings,
    ToggleManualGameMode,
    TakeAreaScreenshot,
    Sys(SysCmd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Brightness,
    Volume,
}

#[derive(Debug, Clone)]
enum HitAction {
    OpenSettings,
    OpenSystemTab,
    ToggleGameMode,
    Sys(SysCmd),
    Slider(SliderKind, f32, f32), // track_x, track_w
    TakeScreenshot,
    ConfirmReboot,
    ConfirmPoweroff,
}

struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    action: HitAction,
}

pub struct ControlCenter {
    pub open: bool,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub dirty: bool,
    pub manual_game_mode: bool,
    menubar_height: u32,
    reveal_spring: Spring,
    hovered_pos: Option<(f32, f32)>,
    hovered_hit_idx: Option<usize>,
    hitboxes: Vec<HitRect>,
    active_slider: Option<(SliderKind, f32, f32)>,
    pending_confirm: Option<u8>, // 1 = reboot, 2 = poweroff
    local_brightness: Option<u8>,
    local_volume: Option<u8>,
}

impl ControlCenter {
    pub fn new(menubar_height: u32) -> Self {
        Self {
            open: false,
            width: CONTROL_WIDTH,
            height: CONTROL_HEIGHT,
            scale: 1,
            dirty: false,
            manual_game_mode: false,
            menubar_height,
            reveal_spring: Spring::modal(0.0),
            hovered_pos: None,
            hovered_hit_idx: None,
            hitboxes: Vec::with_capacity(32),
            active_slider: None,
            pending_confirm: None,
            local_brightness: None,
            local_volume: None,
        }
    }

    pub fn set_menubar_height(&mut self, h: u32) {
        self.menubar_height = h;
    }

    pub fn retune_springs(&mut self, stiffness: f32, damping: f32) {
        self.reveal_spring.retune(stiffness, damping);
    }

    pub fn toggle(&mut self, wayland: &mut WaylandAppState, renderer: &mut RenderContext) {
        if self.open {
            self.close(wayland, renderer);
        } else {
            self.open_window(wayland);
        }
    }

    pub fn open_window(&mut self, wayland: &mut WaylandAppState) {
        if self.open {
            return;
        }
        self.open = true;
        self.width = CONTROL_WIDTH;
        self.height = CONTROL_HEIGHT;
        self.active_slider = None;
        self.pending_confirm = None;
        self.local_brightness = None;
        self.local_volume = None;
        self.reveal_spring.snap(0.0);
        self.reveal_spring.set_target(1.0);
        self.dirty = true;

        let top_margin = self.menubar_height as i32 + 12;
        wayland.create_layer_surface(
            SurfaceRole::ControlCenter,
            Layer::Overlay,
            CONTROL_APP_ID,
            Anchor::TOP | Anchor::RIGHT,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            -1,
            (top_margin, 14, 0, 0),
            KeyboardInteractivity::Exclusive,
        );
    }

    pub fn close(&mut self, wayland: &mut WaylandAppState, renderer: &mut RenderContext) {
        if !self.open {
            return;
        }
        self.open = false;
        self.dirty = false;
        self.active_slider = None;
        self.pending_confirm = None;
        self.hitboxes.clear();
        renderer.destroy_surface(SurfaceRole::ControlCenter);
        wayland.destroy_layer_surface(SurfaceRole::ControlCenter);
    }

    pub fn on_configured(&mut self, width: u32, height: u32, scale: i32, ipc: &mut WayfireIpc) {
        self.width = width.max(320);
        self.height = height.max(420);
        self.scale = scale.max(1);
        self.dirty = true;

        let card_w = (self.width as f64 - MARGIN as f64 * 2.0).max(200.0);
        let card_h = (self.height as f64 - MARGIN as f64 * 2.0).max(200.0);
        ipc.set_glass_region(
            CONTROL_APP_ID,
            GlassRegion {
                x: MARGIN as f64,
                y: MARGIN as f64,
                width: card_w,
                height: card_h,
                corner_radius: CARD_RADIUS as f64,
            },
        );
    }

    pub fn sync_snapshot(&mut self, snap: &SystemSnapshot) {
        if self.active_slider.is_none() {
            self.local_brightness = Some(snap.brightness_pct);
            self.local_volume = Some(snap.volume_pct);
        }
        if self.open {
            self.dirty = true;
        }
    }

    pub fn tick(&mut self, dt_secs: f32) -> bool {
        if !self.open {
            return false;
        }
        if self.reveal_spring.step(dt_secs) {
            self.dirty = true;
        }
        self.dirty || self.needs_animation()
    }

    pub fn needs_animation(&self) -> bool {
        self.open && !self.reveal_spring.is_settled()
    }

    pub fn on_key_press(&mut self, keysym: Keysym) -> Option<ControlAction> {
        if keysym == Keysym::Escape {
            return Some(ControlAction::Close);
        }
        None
    }

    pub fn on_pointer_motion(&mut self, x: f64, y: f64) -> Option<ControlAction> {
        let px = x as f32;
        let py = y as f32;
        self.hovered_pos = Some((px, py));
        if let Some((kind, tx, tw)) = self.active_slider {
            self.dirty = true;
            return Some(self.apply_slider(kind, px, tx, tw));
        }
        let next = self
            .hitboxes
            .iter()
            .rposition(|h| px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h);
        if next != self.hovered_hit_idx {
            self.hovered_hit_idx = next;
            self.dirty = true;
        }
        None
    }

    pub fn on_pointer_leave(&mut self) {
        self.hovered_pos = None;
        if self.hovered_hit_idx.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn on_pointer_button(
        &mut self,
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
    ) -> Option<ControlAction> {
        if button != 0x110 {
            return None;
        }
        let px = x as f32;
        let py = y as f32;
        if !pressed {
            if let Some((kind, tx, tw)) = self.active_slider.take() {
                return Some(self.apply_slider(kind, px, tx, tw));
            }
            return None;
        }
        let matched = self
            .hitboxes
            .iter()
            .rev()
            .find(|h| px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h)
            .map(|h| h.action.clone());

        let action = matched?;
        if !matches!(action, HitAction::ConfirmReboot | HitAction::ConfirmPoweroff) {
            self.pending_confirm = None;
        }
        match action {
            HitAction::OpenSettings => Some(ControlAction::OpenSettings),
            HitAction::OpenSystemTab => Some(ControlAction::OpenSystemSettings),
            HitAction::ToggleGameMode => Some(ControlAction::ToggleManualGameMode),
            HitAction::TakeScreenshot => Some(ControlAction::TakeAreaScreenshot),
            HitAction::Slider(kind, tx, tw) => {
                self.active_slider = Some((kind, tx, tw));
                Some(self.apply_slider(kind, px, tx, tw))
            }
            HitAction::Sys(cmd) => Some(ControlAction::Sys(cmd)),
            HitAction::ConfirmReboot => {
                if self.pending_confirm == Some(1) {
                    self.pending_confirm = None;
                    Some(ControlAction::Sys(SysCmd::Reboot))
                } else {
                    self.pending_confirm = Some(1);
                    self.dirty = true;
                    None
                }
            }
            HitAction::ConfirmPoweroff => {
                if self.pending_confirm == Some(2) {
                    self.pending_confirm = None;
                    Some(ControlAction::Sys(SysCmd::Poweroff))
                } else {
                    self.pending_confirm = Some(2);
                    self.dirty = true;
                    None
                }
            }
        }
    }

    fn apply_slider(&mut self, kind: SliderKind, px: f32, tx: f32, tw: f32) -> ControlAction {
        let t = ((px - tx) / tw.max(1.0)).clamp(0.0, 1.0);
        match kind {
            SliderKind::Brightness => {
                let pct = (5.0 + 95.0 * t).round().clamp(5.0, 100.0) as u8;
                self.local_brightness = Some(pct);
                self.dirty = true;
                ControlAction::Sys(SysCmd::SetBrightness(pct))
            }
            SliderKind::Volume => {
                let pct = (100.0 * t).round().clamp(0.0, 100.0) as u8;
                self.local_volume = Some(pct);
                self.dirty = true;
                ControlAction::Sys(SysCmd::SetVolume(pct))
            }
        }
    }

    fn is_hovered(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.hovered_pos
            .is_some_and(|(px, py)| px >= x && px <= x + w && py >= y && py <= y + h)
    }

    pub fn build_draw_list(
        &mut self,
        ctx: &mut RenderContext,
        snap: &SystemSnapshot,
        draw: &mut DrawList,
    ) {
        draw.clear();
        self.hitboxes.clear();
        if !self.open {
            return;
        }

        let p = self.reveal_spring.value.clamp(0.0, 1.06);
        let alpha = p.clamp(0.0, 1.0);
        let scale = self.scale.max(1) as f32;

        let base_w = self.width as f32 - MARGIN * 2.0;
        let base_h = self.height as f32 - MARGIN * 2.0;
        let ui_scale = 0.94 + 0.06 * p;
        let w = base_w * ui_scale;
        let h = base_h * ui_scale;
        let x = MARGIN + (base_w - w);
        let y = MARGIN + (1.0 - alpha) * -10.0;

        draw.push_soft_shadow(x + 2.0, y + 6.0, w - 4.0, h - 2.0, CARD_RADIUS, 16.0, [0.0, 0.0, 0.0, 0.36 * alpha]);
        draw.push_rounded_rect_glass(
            x,
            y,
            w,
            h,
            CARD_RADIUS,
            [GLASS_PANEL_FILL[0], GLASS_PANEL_FILL[1], GLASS_PANEL_FILL[2], GLASS_PANEL_FILL[3] * alpha],
            [GLASS_BORDER[0], GLASS_BORDER[1], GLASS_BORDER[2], GLASS_BORDER[3] * alpha],
            1.1,
            0.06 * alpha,
        );

        let pad = 14.0;
        let cw = w - pad * 2.0;
        let ix = x + pad;
        let mut cy = y + 14.0;

        // 1. Header: Title + Game Mode pill + Full Settings button
        draw.push_text_shadowed(ctx, "Центр управления", ix + 2.0, cy + 18.0, FontWeight::Semibold, 14.0, scale, [0.98, 0.99, 1.0, 0.98 * alpha]);
        self.push_pill_btn(
            ctx,
            draw,
            ix + cw - 92.0,
            cy,
            92.0,
            26.0,
            "Настройки",
            alpha,
            false,
            scale,
            HitAction::OpenSettings,
        );
        self.push_pill_btn(
            ctx,
            draw,
            ix + cw - 172.0,
            cy,
            74.0,
            26.0,
            if self.manual_game_mode { "Дота ✓" } else { "Игра" },
            alpha,
            self.manual_game_mode,
            scale,
            HitAction::ToggleGameMode,
        );
        cy += 36.0;

        // 2. Connectivity & Comfort 2x2 Grid
        let tile_gap = 10.0;
        let tile_w = ((cw - tile_gap) * 0.5).floor();
        let tile_h = 56.0;

        let wifi_sub = if !snap.wifi_available {
            "Недоступно".to_string()
        } else if !snap.wifi_enabled {
            "Выключен".to_string()
        } else if snap.wifi_ssid.is_empty() {
            "Нет подключения".to_string()
        } else {
            format!("{} ({}%)", snap.wifi_ssid, snap.wifi_signal)
        };
        self.draw_quick_tile(
            ctx,
            draw,
            ix,
            cy,
            tile_w,
            tile_h,
            "Wi-Fi",
            &wifi_sub,
            snap.wifi_enabled,
            [0.34, 0.72, 1.0],
            alpha,
            scale,
            HitAction::Sys(SysCmd::ToggleWifi),
        );

        let bt_connected = snap.bt_devices.iter().find(|d| d.connected);
        let bt_sub = if !snap.bt_available {
            "Адаптер не найден".to_string()
        } else if !snap.bt_powered {
            "Выключен".to_string()
        } else if let Some(dev) = bt_connected {
            dev.name.clone()
        } else {
            "Включён".to_string()
        };
        self.draw_quick_tile(
            ctx,
            draw,
            ix + tile_w + tile_gap,
            cy,
            tile_w,
            tile_h,
            "Bluetooth",
            &bt_sub,
            snap.bt_powered,
            [0.38, 0.62, 1.0],
            alpha,
            scale,
            HitAction::Sys(SysCmd::ToggleBluetooth),
        );
        cy += tile_h + 10.0;

        self.draw_quick_tile(
            ctx,
            draw,
            ix,
            cy,
            tile_w,
            tile_h,
            "Ночной свет",
            if snap.night_light_on { "Теплый 4200K" } else { "Выключен" },
            snap.night_light_on,
            [1.0, 0.70, 0.30],
            alpha,
            scale,
            HitAction::Sys(SysCmd::ToggleNightLight),
        );

        self.draw_quick_tile(
            ctx,
            draw,
            ix + tile_w + tile_gap,
            cy,
            tile_w,
            tile_h,
            "Кофеин",
            if snap.caffeine_on { "Экран не гаснет" } else { "Автосон активен" },
            snap.caffeine_on,
            [0.36, 0.90, 0.56],
            alpha,
            scale,
            HitAction::Sys(SysCmd::ToggleCaffeine),
        );
        cy += tile_h + 12.0;

        // 3. Power Profile Segmented Bar (Quiet / Balanced / Performance)
        draw.push_rounded_rect_bordered(ix, cy, cw, 68.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.16 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Профиль питания и охлаждения", ix + 12.0, cy + 20.0, FontWeight::Semibold, 11.5, scale, [0.94, 0.96, 1.0, 0.92 * alpha]);
        let seg_y = cy + 30.0;
        let seg_w = ((cw - 24.0 - 12.0) / 3.0).floor();
        for (i, (prof_key, lbl)) in [
            ("Quiet", "Тихий"),
            ("Balanced", "Баланс"),
            ("Performance", "Турбо"),
        ]
        .iter()
        .enumerate()
        {
            let bx = ix + 12.0 + i as f32 * (seg_w + 6.0);
            let active = snap.power_profile.eq_ignore_ascii_case(prof_key);
            self.push_pill_btn(
                ctx,
                draw,
                bx,
                seg_y,
                seg_w,
                28.0,
                lbl,
                alpha,
                active,
                scale,
                HitAction::Sys(SysCmd::SetPowerProfile((*prof_key).to_string())),
            );
        }
        cy += 78.0;

        // 4. Brightness & Volume Sliders
        let bright_val = self.local_brightness.unwrap_or(snap.brightness_pct);
        self.draw_cc_slider(
            ctx,
            draw,
            ix,
            cy,
            cw,
            "Яркость",
            bright_val,
            &format!("{bright_val}%"),
            SliderKind::Brightness,
            alpha,
            scale,
        );
        cy += 54.0;

        let vol_val = self.local_volume.unwrap_or(snap.volume_pct);
        self.draw_cc_slider(
            ctx,
            draw,
            ix,
            cy,
            cw,
            if snap.volume_muted { "Звук (Muted)" } else { "Громкость" },
            vol_val,
            &format!("{vol_val}%"),
            SliderKind::Volume,
            alpha,
            scale,
        );
        cy += 54.0;

        // 5. Compact Hardware Row: Mic Mute | Keyboard LED | 60/120Hz | Wi-Fi & BT List
        let util_w = ((cw - 18.0) / 3.0).floor();
        self.push_pill_btn(
            ctx,
            draw,
            ix,
            cy,
            util_w,
            30.0,
            if snap.mic_muted { "Микр: Выкл" } else { "Микр: Вкл" },
            alpha,
            !snap.mic_muted,
            scale,
            HitAction::Sys(SysCmd::ToggleMicMute),
        );
        self.push_pill_btn(
            ctx,
            draw,
            ix + util_w + 9.0,
            cy,
            util_w,
            30.0,
            &format!("LED: {}", snap.kbd_led_level),
            alpha,
            !snap.kbd_led_level.eq_ignore_ascii_case("off"),
            scale,
            HitAction::Sys(SysCmd::CycleKbdLed),
        );
        let next_hz_mode = if snap.display_hz >= 100 {
            snap.mode_60.clone()
        } else {
            snap.mode_120.clone()
        };
        let hz_lbl = format!("{} Hz", snap.display_hz);
        if let Some(m) = next_hz_mode {
            self.push_pill_btn(
                ctx,
                draw,
                ix + (util_w + 9.0) * 2.0,
                cy,
                util_w,
                30.0,
                &hz_lbl,
                alpha,
                snap.display_hz >= 100,
                scale,
                HitAction::Sys(SysCmd::SetDisplayMode(m)),
            );
        } else {
            self.push_pill_btn(
                ctx,
                draw,
                ix + (util_w + 9.0) * 2.0,
                cy,
                util_w,
                30.0,
                "Сеть / BT…",
                alpha,
                false,
                scale,
                HitAction::OpenSystemTab,
            );
        }
        cy += 40.0;

        // 6. Media Player Card (MPRIS via playerctl)
        draw.push_rounded_rect_glass(
            ix,
            cy,
            cw,
            66.0,
            14.0,
            [1.0, 1.0, 1.0, 0.05 * alpha],
            [1.0, 1.0, 1.0, 0.16 * alpha],
            1.0,
            0.03 * alpha,
        );
        if let Some(ref m) = snap.media {
            let title = ctx.truncate_text(&m.title, cw - 134.0, FontWeight::Semibold, 12.5, scale);
            let sub_src = if m.artist.is_empty() { m.player.as_str() } else { m.artist.as_str() };
            let sub = ctx.truncate_text(sub_src, cw - 134.0, FontWeight::Regular, 11.0, scale);
            draw.push_text_shadowed(ctx, &title, ix + 12.0, cy + 26.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.99, 1.0, 0.98 * alpha]);
            draw.push_text_shadowed(ctx, &sub, ix + 12.0, cy + 46.0, FontWeight::Regular, 11.0, scale, [0.76, 0.80, 0.86, 0.84 * alpha]);

            let bx = ix + cw - 114.0;
            self.push_pill_btn(ctx, draw, bx, cy + 18.0, 32.0, 30.0, "◀", alpha, false, scale, HitAction::Sys(SysCmd::MediaPrev));
            self.push_pill_btn(
                ctx,
                draw,
                bx + 36.0,
                cy + 18.0,
                34.0,
                30.0,
                if m.playing { "❚❚" } else { "▶" },
                alpha,
                true,
                scale,
                HitAction::Sys(SysCmd::MediaPlayPause),
            );
            self.push_pill_btn(ctx, draw, bx + 74.0, cy + 18.0, 32.0, 30.0, "▶", alpha, false, scale, HitAction::Sys(SysCmd::MediaNext));
        } else {
            draw.push_text_shadowed(ctx, "Медиаплеер", ix + 12.0, cy + 26.0, FontWeight::Semibold, 12.5, scale, [0.90, 0.92, 0.96, 0.85 * alpha]);
            draw.push_text_shadowed(ctx, "Сейчас ничего не воспроизводится", ix + 12.0, cy + 46.0, FontWeight::Regular, 11.0, scale, [0.72, 0.76, 0.82, 0.74 * alpha]);
        }
        cy += 76.0;

        // 7. Bottom Quick Actions & Power Row
        let bot_w = ((cw - 24.0) / 4.0).floor();
        self.push_pill_btn(ctx, draw, ix, cy, bot_w, 32.0, "Скрин", alpha, false, scale, HitAction::TakeScreenshot);
        self.push_pill_btn(ctx, draw, ix + bot_w + 8.0, cy, bot_w, 32.0, "Сон", alpha, false, scale, HitAction::Sys(SysCmd::Suspend));
        self.push_pill_btn(
            ctx,
            draw,
            ix + (bot_w + 8.0) * 2.0,
            cy,
            bot_w,
            32.0,
            if self.pending_confirm == Some(1) { "Точно?" } else { "Ребут" },
            alpha,
            self.pending_confirm == Some(1),
            scale,
            HitAction::ConfirmReboot,
        );
        self.push_pill_btn(
            ctx,
            draw,
            ix + (bot_w + 8.0) * 3.0,
            cy,
            bot_w,
            32.0,
            if self.pending_confirm == Some(2) { "Точно?" } else { "Выкл" },
            alpha,
            self.pending_confirm == Some(2),
            scale,
            HitAction::ConfirmPoweroff,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_quick_tile(
        &mut self,
        ctx: &mut RenderContext,
        draw: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        title: &str,
        sub: &str,
        on: bool,
        accent: [f32; 3],
        alpha: f32,
        scale: f32,
        action: HitAction,
    ) {
        let hov = self.is_hovered(x, y, w, h);
        let fill = if on {
            [accent[0], accent[1], accent[2], (if hov { 0.30 } else { 0.22 }) * alpha]
        } else if hov {
            [GLASS_HOVER_CAPSULE[0], GLASS_HOVER_CAPSULE[1], GLASS_HOVER_CAPSULE[2], GLASS_HOVER_CAPSULE[3] * alpha]
        } else {
            [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha]
        };
        let bdr = if on {
            [accent[0], accent[1], accent[2], 0.56 * alpha]
        } else {
            [1.0, 1.0, 1.0, 0.16 * alpha]
        };
        draw.push_rounded_rect_glass(x, y, w, h, 14.0, fill, bdr, 1.0, 0.03 * alpha);
        draw.push_circle(x + 15.0, y + 20.0, 4.5, if on { [1.0, 1.0, 1.0, 0.96 * alpha] } else { [1.0, 1.0, 1.0, 0.34 * alpha] });
        draw.push_text_shadowed(ctx, title, x + 26.0, y + 24.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.99, 1.0, 0.98 * alpha]);
        let st = ctx.truncate_text(sub, w - 22.0, FontWeight::Regular, 10.8, scale);
        draw.push_text_shadowed(ctx, &st, x + 11.0, y + 43.0, FontWeight::Regular, 10.8, scale, [0.90, 0.93, 0.98, 0.86 * alpha]);
        self.hitboxes.push(HitRect { x, y, w, h, action });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cc_slider(
        &mut self,
        ctx: &mut RenderContext,
        draw: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        label: &str,
        pct: u8,
        val_txt: &str,
        kind: SliderKind,
        alpha: f32,
        scale: f32,
    ) {
        draw.push_rounded_rect_bordered(x, y, w, 46.0, 13.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.16 * alpha], 1.0);
        draw.push_text_shadowed(ctx, label, x + 12.0, y + 18.0, FontWeight::Semibold, 11.5, scale, [0.95, 0.97, 1.0, 0.95 * alpha]);
        let vm = ctx.measure_text(val_txt, FontWeight::Mono, 11.0, scale);
        draw.push_text_shadowed(ctx, val_txt, x + w - 12.0 - vm.width, y + 18.0, FontWeight::Mono, 11.0, scale, [0.88, 0.91, 0.96, 0.90 * alpha]);

        let tx = x + 12.0;
        let tw = w - 24.0;
        let ty = y + 28.0;
        let t = (pct as f32 / 100.0).clamp(0.0, 1.0);
        draw.push_rounded_rect(tx, ty, tw, 8.0, 4.0, [1.0, 1.0, 1.0, 0.16 * alpha]);
        draw.push_rounded_rect(tx, ty, (tw * t).max(8.0), 8.0, 4.0, [1.0, 1.0, 1.0, 0.78 * alpha]);
        draw.push_circle(tx + tw * t, ty + 4.0, 6.5, [1.0, 1.0, 1.0, 0.98 * alpha]);

        self.hitboxes.push(HitRect {
            x: tx - 4.0,
            y: y + 14.0,
            w: tw + 8.0,
            h: 32.0,
            action: HitAction::Slider(kind, tx, tw),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn push_pill_btn(
        &mut self,
        ctx: &mut RenderContext,
        draw: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        alpha: f32,
        active: bool,
        scale: f32,
        action: HitAction,
    ) {
        let hov = self.is_hovered(x, y, w, h);
        let fill_a = if active {
            if hov { 0.30 } else { 0.22 }
        } else if hov {
            0.16
        } else {
            0.07
        };
        draw.push_rounded_rect_bordered(
            x,
            y,
            w,
            h,
            (h * 0.42).min(11.0),
            [1.0, 1.0, 1.0, fill_a * alpha],
            [1.0, 1.0, 1.0, if active { 0.48 } else { 0.20 } * alpha],
            1.0,
        );
        let tm = ctx.measure_text(label, FontWeight::Semibold, 11.2, scale);
        draw.push_text_shadowed(
            ctx,
            label,
            x + (w - tm.width) * 0.5,
            y + (h + tm.ascent) * 0.5 - 1.5,
            FontWeight::Semibold,
            11.2,
            scale,
            [0.98, 0.99, 1.0, 0.96 * alpha],
        );
        self.hitboxes.push(HitRect { x, y, w, h, action });
    }
}
