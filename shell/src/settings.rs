#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::thread;

use smithay_client_toolkit::reexports::calloop::channel as calloop_channel;
use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::anim::Spring;
use crate::apps::{AppRegistry, DesktopApp};
use crate::config::{
    load_shell_config, save_shell_config, wayfire_ini_path, CustomHotkeyConfig, GlassShellConfig,
    IniEditor, WidgetConfig,
};
use crate::ipc::{GlassRegion, WayfireIpc, WayfireStateSnapshot};
use crate::render::{
    DrawList, FontWeight, RenderContext, GLASS_ACTIVE_CAPSULE, GLASS_FILL, GLASS_HOVER_CAPSULE,
};
use crate::sysinfo::{SysCmd, SystemSnapshot};
use crate::wallpaper::spawn_native_folder_dialog;
use crate::wayland::{SurfaceRole, WaylandAppState};
use crate::widgets::{widget_presets, WidgetPreset};

pub const SETTINGS_APP_ID: &str = "wayfire-glass-settings";
pub const SETTINGS_WIDTH: u32 = 880;
pub const SETTINGS_HEIGHT: u32 = 610;

const MARGIN: f32 = 14.0;
const CARD_RADIUS: f32 = 22.0;
const SIDEBAR_W: f32 = 216.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Widgets,
    Wallpapers,
    Appearance,
    Animations,
    Hotkeys,
    Performance,
    System,
}

impl SettingsTab {
    fn all() -> &'static [(SettingsTab, &'static str, &'static str)] {
        &[
            (SettingsTab::Widgets, "Виджеты стола", "PTY HUD и визуализаторы"),
            (SettingsTab::Wallpapers, "Обои", "Папка, галерея и таймер"),
            (SettingsTab::Appearance, "Liquid Glass", "Шейдер, MenuBar и Dock"),
            (SettingsTab::Animations, "Мышь и Анимации", "Чувствительность, ввод и пружины"),
            (SettingsTab::Hotkeys, "Горячие клавиши", "Бинды и запуск программ"),
            (SettingsTab::Performance, "Игры и GPU", "iGPU, ОЗУ и Direct Scanout"),
            (SettingsTab::System, "Система", "Wi-Fi, BT, экран и питание"),
        ]
    }
}

#[derive(Debug, Clone)]
pub struct HotkeyEntry {
    pub uid: String,
    pub section: String,
    pub ini_key: String,
    pub label: String,
    pub detail: String,
    pub binding: String,
    pub icon_name: String,
    pub is_custom: bool,
    pub slug: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SliderId {
    BlurOffset,
    BlurIters,
    Refraction,
    Dispersion,
    CornerRadius,
    TintAlpha,
    MenubarHeight,
    DockIconSize,
    DockMagnify,
    SpringStiffness,
    SpringDamping,
    WayfireAnimMs,
    VswitchMs,
    MouseCursorSpeed,
    MouseScrollSpeed,
    KeyboardBacklight,
    SysBrightness,
    SysVolume,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddHotkeyMode {
    Application,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddHotkeyFocus {
    AppFilter,
    Label,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddWidgetFocus {
    Name,
    Command,
}

#[derive(Debug, Clone, Copy)]
enum WidgetField {
    X(i32),
    Y(i32),
    W(i32),
    H(i32),
}

#[derive(Debug, Clone)]
enum HitAction {
    Close,
    SelectTab(SettingsTab),
    ToggleGlass,
    // Widgets tab
    AddPreset(usize),
    ToggleWidgetEnabled(u32),
    DeleteWidget(u32),
    StepWidgetGeo(u32, WidgetField),
    EnterWidgetEditMode,
    OpenAddWidgetModal,
    FocusWidgetField(AddWidgetFocus),
    StepNewWidgetFont(f32),
    StepNewWidgetAlpha(f32),
    SaveNewWidget,
    CancelAddWidget,
    // Wallpapers tab
    PickWallpaperFolder,
    SetAutoRotate(u32),
    OpenWallpaperGallery,
    // Sliders & Switches
    SliderTrack(SliderId, f32, f32, f32, f32), // id, track_x, track_w, min, max
    ApplyGlassPreset(u8),
    ToggleDockAutohide,
    TogglePauseFullscreen,
    ToggleDirectScanout,
    ToggleMouseFlatProfile,
    ToggleMouseNaturalScroll,
    SetMouseSpeedPreset(i32),
    // Hotkeys tab
    SelectHotkeyRow(usize),
    RecordHotkeyRow(usize),
    DeleteHotkeyRow(usize),
    OpenAddHotkeyModal,
    SetHotkeyMode(AddHotkeyMode),
    FocusHotkeyField(AddHotkeyFocus),
    SelectHotkeyApp(usize),
    StartAddHotkeyRecord,
    SaveNewHotkey,
    CancelAddHotkey,
    // System tab
    Sys(SysCmd),
}

struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    action: HitAction,
}

pub enum SettingsAction {
    Close,
    ToggleGlass,
    AppearanceChanged,
    AnimationsChanged,
    WidgetsChanged,
    EnterWidgetEditMode,
    WallpaperSettingsChanged,
    OpenWallpapers,
    PerformanceChanged,
    Sys(SysCmd),
}

pub enum SettingsWorkerEvent {
    FolderPicked(PathBuf),
}

pub struct SettingsWindow {
    pub open: bool,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub dirty: bool,
    pub config: GlassShellConfig,
    tab: SettingsTab,
    scroll_px: f32,
    status_banner: String,
    reveal_spring: Spring,
    hovered_pos: Option<(f32, f32)>,
    hovered_hit_idx: Option<usize>,
    hitboxes: Vec<HitRect>,
    active_slider: Option<(SliderId, f32, f32, f32, f32)>,

    // Mouse & input cached settings
    mouse_speed: f32,
    mouse_scroll: f32,
    mouse_is_flat: bool,
    mouse_natural_scroll: bool,
    kbd_backlight: f32,

    // Hotkeys state
    entries: Vec<HotkeyEntry>,
    filtered_indices: Vec<usize>,
    search_query: String,
    selected_row: usize,
    recording_uid: Option<String>,
    pending_mods_preview: String,

    // Add Hotkey modal
    adding_hotkey: bool,
    hk_mode: AddHotkeyMode,
    hk_focus: AddHotkeyFocus,
    hk_app_query: String,
    hk_app_matches: Vec<usize>,
    hk_app_selected: usize,
    hk_app_scroll: usize,
    hk_label: String,
    hk_command: String,
    hk_icon_name: String,
    hk_binding: String,
    hk_recording: bool,

    // Add Widget modal
    adding_widget: bool,
    wd_focus: AddWidgetFocus,
    wd_name: String,
    wd_command: String,
    wd_font_size: f32,
    wd_alpha: f32,

    // Folder picker channel
    worker_rx: Option<calloop_channel::Channel<SettingsWorkerEvent>>,
    worker_tx: calloop_channel::Sender<SettingsWorkerEvent>,

    // Live system state snapshot
    pub sys_snap: SystemSnapshot,
}

impl SettingsWindow {
    pub fn new() -> Self {
        let (worker_tx, worker_rx) = calloop_channel::channel();
        let config = load_shell_config();
        Self {
            open: false,
            width: SETTINGS_WIDTH,
            height: SETTINGS_HEIGHT,
            scale: 1,
            dirty: false,
            config,
            tab: SettingsTab::Widgets,
            scroll_px: 0.0,
            status_banner: String::new(),
            reveal_spring: Spring::modal(0.0),
            hovered_pos: None,
            hovered_hit_idx: None,
            hitboxes: Vec::with_capacity(96),
            active_slider: None,
            mouse_speed: -0.5,
            mouse_scroll: 1.0,
            mouse_is_flat: true,
            mouse_natural_scroll: true,
            kbd_backlight: 3.0,
            entries: Vec::new(),
            filtered_indices: Vec::new(),
            search_query: String::new(),
            selected_row: 0,
            recording_uid: None,
            pending_mods_preview: String::new(),
            adding_hotkey: false,
            hk_mode: AddHotkeyMode::Application,
            hk_focus: AddHotkeyFocus::AppFilter,
            hk_app_query: String::new(),
            hk_app_matches: Vec::new(),
            hk_app_selected: 0,
            hk_app_scroll: 0,
            hk_label: String::new(),
            hk_command: String::new(),
            hk_icon_name: String::new(),
            hk_binding: String::new(),
            hk_recording: false,
            adding_widget: false,
            wd_focus: AddWidgetFocus::Name,
            wd_name: String::new(),
            wd_command: String::new(),
            wd_font_size: 12.5,
            wd_alpha: 0.08,
            worker_rx: Some(worker_rx),
            worker_tx,
            sys_snap: SystemSnapshot::default(),
        }
    }

    pub fn sync_sys_snapshot(&mut self, snap: SystemSnapshot) {
        if self.sys_snap != snap {
            self.sys_snap = snap;
            if self.open && self.tab == SettingsTab::System {
                self.dirty = true;
            }
        }
    }

    pub fn take_worker_rx(&mut self) -> Option<calloop_channel::Channel<SettingsWorkerEvent>> {
        self.worker_rx.take()
    }

    pub fn retune_springs(&mut self, stiffness: f32, damping: f32) {
        self.reveal_spring.retune(stiffness, damping);
    }

    pub fn reload_config(&mut self) {
        self.config = load_shell_config();
    }

    pub fn toggle(&mut self, wayland: &mut WaylandAppState, renderer: &mut RenderContext, apps: &AppRegistry) {
        if self.open {
            self.close(wayland, renderer);
        } else {
            self.open(wayland, apps);
        }
    }

    pub fn open_tab(&mut self, tab: SettingsTab, wayland: &mut WaylandAppState, apps: &AppRegistry) {
        self.tab = tab;
        self.scroll_px = 0.0;
        if self.open {
            self.dirty = true;
        } else {
            self.open(wayland, apps);
        }
    }

    pub fn open(&mut self, wayland: &mut WaylandAppState, apps: &AppRegistry) {
        if self.open {
            return;
        }
        self.open = true;
        self.width = SETTINGS_WIDTH;
        self.height = SETTINGS_HEIGHT;
        self.config = load_shell_config();
        self.reload_input_settings();
        self.scroll_px = 0.0;
        self.status_banner.clear();
        self.recording_uid = None;
        self.adding_hotkey = false;
        self.adding_widget = false;
        self.active_slider = None;
        self.reload_hotkeys(apps);
        self.refresh_app_picker(apps);
        self.reveal_spring.snap(0.0);
        self.reveal_spring.set_target(1.0);
        self.dirty = true;

        wayland.create_layer_surface(
            SurfaceRole::Settings,
            Layer::Overlay,
            SETTINGS_APP_ID,
            Anchor::empty(),
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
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
        self.active_slider = None;
        self.recording_uid = None;
        self.adding_hotkey = false;
        self.adding_widget = false;
        self.hitboxes.clear();
        let px_main = (26.0 * self.scale.max(1) as f32).round() as u32;
        let px_picker = (22.0 * self.scale.max(1) as f32).round() as u32;
        renderer.evict_icons_of_size(px_main);
        renderer.evict_icons_of_size(px_picker);
        renderer.destroy_surface(SurfaceRole::Settings);
        wayland.destroy_layer_surface(SurfaceRole::Settings);
    }

    pub fn on_configured(&mut self, width: u32, height: u32, scale: i32, ipc: &mut WayfireIpc) {
        self.width = width.max(680);
        self.height = height.max(460);
        self.scale = scale.max(1);
        self.dirty = true;

        let card_w = (self.width as f32 - MARGIN * 2.0).max(200.0);
        let card_h = (self.height as f32 - MARGIN * 2.0).max(200.0);
        ipc.set_glass_region(
            SETTINGS_APP_ID,
            GlassRegion {
                x: MARGIN as f64,
                y: MARGIN as f64,
                width: card_w as f64,
                height: card_h as f64,
                corner_radius: CARD_RADIUS as f64,
            },
        );
    }

    pub fn handle_worker_event(&mut self, ev: SettingsWorkerEvent) -> Option<SettingsAction> {
        match ev {
            SettingsWorkerEvent::FolderPicked(dir) => {
                self.config.wallpaper.folder = dir.to_string_lossy().into_owned();
                let _ = save_shell_config(&self.config);
                self.status_banner = format!("Папка обоев: {}", self.config.wallpaper.folder);
                self.dirty = true;
                Some(SettingsAction::WallpaperSettingsChanged)
            }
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

    pub fn on_pointer_motion(&mut self, x: f64, y: f64) -> Option<SettingsAction> {
        let px = x as f32;
        let py = y as f32;
        self.hovered_pos = Some((px, py));
        if let Some((id, tx, tw, min, max)) = self.active_slider {
            self.dirty = true;
            return self.apply_slider_at(id, px, tx, tw, min, max, false);
        }
        let next_hit = self
            .hitboxes
            .iter()
            .rposition(|h| px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h);
        if next_hit != self.hovered_hit_idx {
            self.hovered_hit_idx = next_hit;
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

    fn max_scroll_for_tab(&self) -> f32 {
        let view_h = (self.height as f32 - MARGIN * 2.0 - 74.0).max(200.0);
        let content_h = match self.tab {
            SettingsTab::Widgets => {
                let presets_h = 48.0 + 24.0 + widget_presets().len() as f32 * 60.0 + 32.0;
                presets_h + self.config.widgets.len() as f32 * 80.0
            }
            SettingsTab::Appearance => 50.0 + 9.0 * 48.0 + 52.0,
            SettingsTab::Animations => 52.0 + 44.0 + 48.0 * 4.0 + 70.0 + 50.0 * 4.0,
            SettingsTab::Hotkeys => 44.0 + self.filtered_indices.len() as f32 * 54.0,
            SettingsTab::Wallpapers | SettingsTab::Performance => 0.0,
            SettingsTab::System => {
                let wifi_n = self.sys_snap.wifi_networks.len().clamp(1, 6) as f32;
                let bt_n = self.sys_snap.bt_devices.len().clamp(1, 5) as f32;
                415.0 + wifi_n * 42.0 + bt_n * 42.0
            }
        };
        (content_h - view_h).max(0.0)
    }

    pub fn on_pointer_axis(&mut self, delta_y: f64) {
        if self.adding_hotkey && self.hk_mode == AddHotkeyMode::Application {
            let max_s = self.hk_app_matches.len().saturating_sub(4);
            if delta_y > 0.0 {
                self.hk_app_scroll = (self.hk_app_scroll + 1).min(max_s);
            } else {
                self.hk_app_scroll = self.hk_app_scroll.saturating_sub(1);
            }
            self.dirty = true;
            return;
        }
        let max_scroll = self.max_scroll_for_tab();
        if max_scroll <= 0.5 {
            return;
        }
        self.scroll_px = (self.scroll_px + delta_y as f32).clamp(0.0, max_scroll);
        self.dirty = true;
    }

    pub fn on_pointer_button(
        &mut self,
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
        apps: &AppRegistry,
    ) -> Option<SettingsAction> {
        if button != 0x110 {
            return None;
        }
        if !pressed {
            if let Some((id, tx, tw, min, max)) = self.active_slider.take() {
                return self.apply_slider_at(id, x as f32, tx, tw, min, max, true);
            }
            return None;
        }

        let px = x as f32;
        let py = y as f32;
        let matched = self
            .hitboxes
            .iter()
            .rev()
            .find(|h| px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h)
            .map(|h| h.action.clone());

        let action = matched?;
        self.execute_hit(action, px, apps)
    }

    fn execute_hit(
        &mut self,
        action: HitAction,
        px: f32,
        apps: &AppRegistry,
    ) -> Option<SettingsAction> {
        match action {
            HitAction::Close => return Some(SettingsAction::Close),
            HitAction::SelectTab(t) => {
                self.tab = t;
                self.scroll_px = 0.0;
                self.recording_uid = None;
                self.adding_hotkey = false;
                self.adding_widget = false;
                self.status_banner.clear();
                self.dirty = true;
                if t == SettingsTab::System {
                    return Some(SettingsAction::Sys(SysCmd::RefreshAll { scan_wifi: false }));
                }
            }
            HitAction::ToggleGlass => {
                self.dirty = true;
                return Some(SettingsAction::ToggleGlass);
            }
            HitAction::AddPreset(idx) => {
                if let Some(p) = widget_presets().get(idx) {
                    return self.add_preset_widget(p);
                }
            }
            HitAction::ToggleWidgetEnabled(id) => {
                if let Some(w) = self.config.widgets.iter_mut().find(|w| w.id == id) {
                    w.enabled = !w.enabled;
                    let _ = save_shell_config(&self.config);
                    self.dirty = true;
                    return Some(SettingsAction::WidgetsChanged);
                }
            }
            HitAction::DeleteWidget(id) => {
                self.config.widgets.retain(|w| w.id != id);
                let _ = save_shell_config(&self.config);
                self.dirty = true;
                return Some(SettingsAction::WidgetsChanged);
            }
            HitAction::StepWidgetGeo(id, field) => {
                if let Some(w) = self.config.widgets.iter_mut().find(|w| w.id == id) {
                    match field {
                        WidgetField::X(d) => w.x = (w.x + d).clamp(0, 3840),
                        WidgetField::Y(d) => {
                            let min_y = self.config.appearance.menubar_height as i32 + 6;
                            w.y = (w.y + d).clamp(min_y, 2160);
                        }
                        WidgetField::W(d) => w.width = ((w.width as i32 + d).clamp(160, 1900)) as u32,
                        WidgetField::H(d) => w.height = ((w.height as i32 + d).clamp(96, 1200)) as u32,
                    }
                    let _ = save_shell_config(&self.config);
                    self.dirty = true;
                    return Some(SettingsAction::WidgetsChanged);
                }
            }
            HitAction::EnterWidgetEditMode => {
                return Some(SettingsAction::EnterWidgetEditMode);
            }
            HitAction::OpenAddWidgetModal => {
                self.adding_widget = true;
                self.wd_focus = AddWidgetFocus::Name;
                self.wd_name.clear();
                self.wd_command.clear();
                self.wd_font_size = 12.5;
                self.wd_alpha = 0.08;
                self.dirty = true;
            }
            HitAction::FocusWidgetField(f) => {
                self.wd_focus = f;
                self.dirty = true;
            }
            HitAction::StepNewWidgetFont(d) => {
                self.wd_font_size = (self.wd_font_size + d).clamp(9.0, 24.0);
                self.dirty = true;
            }
            HitAction::StepNewWidgetAlpha(d) => {
                self.wd_alpha = (self.wd_alpha + d).clamp(0.0, 0.40);
                self.dirty = true;
            }
            HitAction::SaveNewWidget => {
                if !self.wd_command.trim().is_empty() {
                    let next_id = self.next_widget_id();
                    let idx_offset = self.config.widgets.len() as i32 * 36;
                    let name = if self.wd_name.trim().is_empty() {
                        self.wd_command.split_whitespace().next().unwrap_or("CLI").to_string()
                    } else {
                        self.wd_name.trim().to_string()
                    };
                    self.config.widgets.push(WidgetConfig {
                        id: next_id,
                        name,
                        command: self.wd_command.trim().to_string(),
                        x: 42 + (idx_offset % 420),
                        y: (self.config.appearance.menubar_height as i32 + 16) + (idx_offset % 240),
                        width: 480,
                        height: 220,
                        font_size: self.wd_font_size,
                        glass_alpha: self.wd_alpha,
                        enabled: true,
                    });
                    let _ = save_shell_config(&self.config);
                    self.adding_widget = false;
                    self.status_banner = "Виджет добавлен на стол".to_string();
                    self.dirty = true;
                    return Some(SettingsAction::WidgetsChanged);
                } else {
                    self.status_banner = "Укажите команду".to_string();
                    self.dirty = true;
                }
            }
            HitAction::CancelAddWidget => {
                self.adding_widget = false;
                self.dirty = true;
            }
            HitAction::PickWallpaperFolder => {
                let tx = self.worker_tx.clone();
                let start = PathBuf::from(&self.config.wallpaper.folder);
                thread::spawn(move || {
                    if let Some(dir) = spawn_native_folder_dialog(&start) {
                        let _ = tx.send(SettingsWorkerEvent::FolderPicked(dir));
                    }
                });
                self.status_banner = "Открыт диалог выбора папки...".to_string();
                self.dirty = true;
            }
            HitAction::SetAutoRotate(mins) => {
                self.config.wallpaper.auto_rotate_minutes = mins;
                let _ = save_shell_config(&self.config);
                self.status_banner = if mins == 0 {
                    "Автосмена обоев выключена".to_string()
                } else {
                    format!("Автосмена каждые {mins} мин")
                };
                self.dirty = true;
                return Some(SettingsAction::WallpaperSettingsChanged);
            }
            HitAction::OpenWallpaperGallery => return Some(SettingsAction::OpenWallpapers),
            HitAction::SliderTrack(id, tx, tw, min, max) => {
                self.active_slider = Some((id, tx, tw, min, max));
                return self.apply_slider_at(id, px, tx, tw, min, max, true);
            }
            HitAction::ApplyGlassPreset(preset_id) => {
                match preset_id {
                    0 => {
                        // Кристалл (macOS Tahoe)
                        self.config.appearance.blur_offset = 1.95;
                        self.config.appearance.blur_iterations = 3;
                        self.config.appearance.refraction_strength = 22.0;
                        self.config.appearance.chromatic_aberration = 0.28;
                        self.config.appearance.corner_radius = 20.0;
                        self.config.appearance.tint_alpha = 0.05;
                        self.status_banner = "Пресет: Кристалл (macOS Tahoe)".to_string();
                    }
                    1 => {
                        // Матовое стекло
                        self.config.appearance.blur_offset = 3.10;
                        self.config.appearance.blur_iterations = 4;
                        self.config.appearance.refraction_strength = 12.0;
                        self.config.appearance.chromatic_aberration = 0.10;
                        self.config.appearance.corner_radius = 18.0;
                        self.config.appearance.tint_alpha = 0.16;
                        self.status_banner = "Пресет: Матовое стекло".to_string();
                    }
                    _ => {
                        // Игровой минимум (наименьшая нагрузка iGPU)
                        self.config.appearance.blur_offset = 1.40;
                        self.config.appearance.blur_iterations = 1;
                        self.config.appearance.refraction_strength = 8.0;
                        self.config.appearance.chromatic_aberration = 0.0;
                        self.config.appearance.corner_radius = 16.0;
                        self.config.appearance.tint_alpha = 0.04;
                        self.status_banner = "Пресет: Минимальная нагрузка".to_string();
                    }
                }
                let _ = save_shell_config(&self.config);
                self.sync_appearance_to_ini();
                self.dirty = true;
                return Some(SettingsAction::AppearanceChanged);
            }
            HitAction::ToggleDockAutohide => {
                self.config.appearance.dock_autohide = !self.config.appearance.dock_autohide;
                let _ = save_shell_config(&self.config);
                self.dirty = true;
                return Some(SettingsAction::AppearanceChanged);
            }
            HitAction::TogglePauseFullscreen => {
                self.config.performance.pause_on_fullscreen = !self.config.performance.pause_on_fullscreen;
                let _ = save_shell_config(&self.config);
                self.dirty = true;
                return Some(SettingsAction::PerformanceChanged);
            }
            HitAction::ToggleDirectScanout => {
                self.config.performance.direct_scanout = !self.config.performance.direct_scanout;
                self.sync_performance_to_ini();
                let _ = save_shell_config(&self.config);
                self.dirty = true;
                return Some(SettingsAction::PerformanceChanged);
            }
            HitAction::ToggleMouseFlatProfile => {
                self.mouse_is_flat = !self.mouse_is_flat;
                self.sync_input_to_ini();
                self.status_banner = format!(
                    "Профиль мыши: {}",
                    if self.mouse_is_flat { "Flat (игровой без ускорения)" } else { "Adaptive" }
                );
                self.dirty = true;
                return None;
            }
            HitAction::ToggleMouseNaturalScroll => {
                self.mouse_natural_scroll = !self.mouse_natural_scroll;
                self.sync_input_to_ini();
                self.dirty = true;
                return None;
            }
            HitAction::SetMouseSpeedPreset(milli) => {
                let spd = (milli as f32 / 100.0).clamp(-1.0, 1.0);
                self.mouse_speed = spd;
                self.sync_input_to_ini();
                self.status_banner = format!("Чувствительность мыши: {:.2}", spd);
                self.dirty = true;
                return None;
            }
            HitAction::SelectHotkeyRow(r) => {
                self.selected_row = r;
                self.recording_uid = None;
                self.dirty = true;
            }
            HitAction::RecordHotkeyRow(r) => {
                self.selected_row = r;
                if let Some(&ei) = self.filtered_indices.get(r) {
                    self.recording_uid = Some(self.entries[ei].uid.clone());
                    self.pending_mods_preview.clear();
                    self.status_banner = format!("Нажмите комбинацию для «{}» (Esc отмена)", self.entries[ei].label);
                    self.dirty = true;
                }
            }
            HitAction::DeleteHotkeyRow(r) => {
                if let Some(&ei) = self.filtered_indices.get(r) {
                    let e = self.entries[ei].clone();
                    if e.is_custom {
                        self.delete_custom_hotkey(&e.ini_key, e.slug.as_deref(), apps);
                        self.status_banner = format!("Удалён: {}", e.label);
                        self.dirty = true;
                    }
                }
            }
            HitAction::OpenAddHotkeyModal => {
                self.adding_hotkey = true;
                self.hk_recording = false;
                self.hk_mode = AddHotkeyMode::Application;
                self.hk_focus = AddHotkeyFocus::AppFilter;
                self.hk_app_query.clear();
                self.hk_binding.clear();
                self.refresh_app_picker(apps);
                self.dirty = true;
            }
            HitAction::SetHotkeyMode(m) => {
                self.hk_mode = m;
                self.hk_recording = false;
                self.hk_focus = if m == AddHotkeyMode::Application {
                    AddHotkeyFocus::AppFilter
                } else {
                    AddHotkeyFocus::Label
                };
                self.dirty = true;
            }
            HitAction::FocusHotkeyField(f) => {
                self.hk_focus = f;
                self.hk_recording = false;
                self.dirty = true;
            }
            HitAction::SelectHotkeyApp(pos) => {
                if pos < self.hk_app_matches.len() {
                    self.hk_app_selected = pos;
                    self.sync_selected_app_fields(apps);
                    self.dirty = true;
                }
            }
            HitAction::StartAddHotkeyRecord => {
                self.hk_recording = true;
                self.pending_mods_preview.clear();
                self.dirty = true;
            }
            HitAction::SaveNewHotkey => {
                if self.commit_new_hotkey(apps) {
                    self.adding_hotkey = false;
                    self.hk_recording = false;
                    self.status_banner = "Хоткей сохранён в wayfire.ini и config.toml".to_string();
                } else {
                    self.status_banner = "Заполните команду и комбинацию клавиш".to_string();
                }
                self.dirty = true;
            }
            HitAction::CancelAddHotkey => {
                self.adding_hotkey = false;
                self.hk_recording = false;
                self.dirty = true;
            }
            HitAction::Sys(cmd) => {
                match &cmd {
                    SysCmd::ToggleNightLight => self.sys_snap.night_light_on = !self.sys_snap.night_light_on,
                    SysCmd::ToggleCaffeine => self.sys_snap.caffeine_on = !self.sys_snap.caffeine_on,
                    SysCmd::ToggleMicMute => self.sys_snap.mic_muted = !self.sys_snap.mic_muted,
                    SysCmd::ToggleWifi => self.sys_snap.wifi_enabled = !self.sys_snap.wifi_enabled,
                    SysCmd::ToggleBluetooth => self.sys_snap.bt_powered = !self.sys_snap.bt_powered,
                    SysCmd::SetPowerProfile(p) => self.sys_snap.power_profile = p.clone(),
                    SysCmd::ToggleBatteryLimit80 => {
                        let cur = self.sys_snap.battery_limit_pct.unwrap_or(100);
                        self.sys_snap.battery_limit_pct = Some(if cur <= 82 { 100 } else { 80 });
                    }
                    SysCmd::RefreshAll { scan_wifi: true } => {
                        self.status_banner = "Сканирование Wi-Fi и устройств…".to_string();
                    }
                    _ => {}
                }
                self.dirty = true;
                return Some(SettingsAction::Sys(cmd));
            }
        }
        None
    }

    fn add_preset_widget(&mut self, p: &WidgetPreset) -> Option<SettingsAction> {
        // If preset exists already, toggle or add another instance if user wants
        if let Some(existing) = self.config.widgets.iter_mut().find(|w| w.command == p.command) {
            existing.enabled = !existing.enabled;
            let state_word = if existing.enabled { "включён" } else { "выключен" };
            self.status_banner = format!("Виджет «{}» {}", p.name, state_word);
        } else {
            let next_id = self.next_widget_id();
            let offset = (self.config.widgets.len() as i32) * 34;
            let start_y = self.config.appearance.menubar_height as i32 + 16;
            self.config.widgets.push(WidgetConfig {
                id: next_id,
                name: p.name.to_string(),
                command: p.command.to_string(),
                x: 42 + (offset % 440),
                y: start_y + (offset % 260),
                width: p.width,
                height: p.height,
                font_size: p.font_size,
                glass_alpha: 0.08,
                enabled: true,
            });
            self.status_banner = format!("Добавлен виджет: {}", p.name);
        }
        let _ = save_shell_config(&self.config);
        self.dirty = true;
        Some(SettingsAction::WidgetsChanged)
    }

    fn next_widget_id(&self) -> u32 {
        self.config.widgets.iter().map(|w| w.id).max().unwrap_or(0) + 1
    }

    fn apply_slider_at(
        &mut self,
        id: SliderId,
        px: f32,
        tx: f32,
        tw: f32,
        min: f32,
        max: f32,
        persist_ini: bool,
    ) -> Option<SettingsAction> {
        let t = ((px - tx) / tw.max(1.0)).clamp(0.0, 1.0);
        let val = min + (max - min) * t;
        match id {
            SliderId::BlurOffset => self.config.appearance.blur_offset = (val * 20.0).round() / 20.0,
            SliderId::BlurIters => self.config.appearance.blur_iterations = val.round() as i32,
            SliderId::Refraction => self.config.appearance.refraction_strength = val.round(),
            SliderId::Dispersion => self.config.appearance.chromatic_aberration = (val * 100.0).round() / 100.0,
            SliderId::CornerRadius => self.config.appearance.corner_radius = val.round(),
            SliderId::TintAlpha => self.config.appearance.tint_alpha = (val * 100.0).round() / 100.0,
            SliderId::MenubarHeight => self.config.appearance.menubar_height = val.round() as u32,
            SliderId::DockIconSize => self.config.appearance.dock_icon_size = val.round(),
            SliderId::DockMagnify => self.config.appearance.dock_magnify = (val * 20.0).round() / 20.0,
            SliderId::SpringStiffness => self.config.animations.spring_stiffness = (val / 10.0).round() * 10.0,
            SliderId::SpringDamping => self.config.animations.spring_damping = val.round(),
            SliderId::WayfireAnimMs => self.config.animations.wayfire_anim_ms = ((val / 10.0).round() as u32) * 10,
            SliderId::VswitchMs => self.config.animations.vswitch_ms = ((val / 10.0).round() as u32) * 10,
            SliderId::MouseCursorSpeed => {
                let speed = ((val * 20.0).round() / 20.0).clamp(-1.0, 1.0);
                self.mouse_speed = speed;
                self.dirty = true;
                if persist_ini {
                    self.sync_input_to_ini();
                    self.status_banner = format!("Чувствительность мыши: {:.2}", speed);
                }
                return None;
            }
            SliderId::MouseScrollSpeed => {
                let speed = ((val * 10.0).round() / 10.0).clamp(0.2, 5.0);
                self.mouse_scroll = speed;
                self.dirty = true;
                if persist_ini {
                    self.sync_input_to_ini();
                }
                return None;
            }
            SliderId::KeyboardBacklight => {
                let next = val.round();
                let changed = (self.kbd_backlight - next).abs() > 0.1;
                self.kbd_backlight = next;
                self.dirty = true;
                if changed || persist_ini {
                    let lvl = match self.kbd_backlight as i32 {
                        0 => "off",
                        1 => "low",
                        2 => "med",
                        _ => "high",
                    };
                    run_update_input(&["kbd-led", lvl]);
                }
                return None;
            }
            SliderId::SysBrightness => {
                let pct = val.round().clamp(5.0, 100.0) as u8;
                let changed = self.sys_snap.brightness_pct != pct;
                self.sys_snap.brightness_pct = pct;
                self.dirty = true;
                if changed || persist_ini {
                    return Some(SettingsAction::Sys(SysCmd::SetBrightness(pct)));
                }
                return None;
            }
            SliderId::SysVolume => {
                let pct = val.round().clamp(0.0, 120.0) as u8;
                let changed = self.sys_snap.volume_pct != pct;
                self.sys_snap.volume_pct = pct;
                if pct > 0 {
                    self.sys_snap.volume_muted = false;
                }
                self.dirty = true;
                if changed || persist_ini {
                    return Some(SettingsAction::Sys(SysCmd::SetVolume(pct)));
                }
                return None;
            }
        }
        self.dirty = true;
        if persist_ini {
            let _ = save_shell_config(&self.config);
            if matches!(
                id,
                SliderId::BlurOffset
                    | SliderId::BlurIters
                    | SliderId::Refraction
                    | SliderId::Dispersion
                    | SliderId::CornerRadius
                    | SliderId::TintAlpha
            ) {
                self.sync_appearance_to_ini();
            } else if matches!(id, SliderId::WayfireAnimMs | SliderId::VswitchMs) {
                self.sync_animations_to_ini();
            }
        }
        match id {
            SliderId::SpringStiffness
            | SliderId::SpringDamping
            | SliderId::WayfireAnimMs
            | SliderId::VswitchMs => Some(SettingsAction::AnimationsChanged),
            _ => Some(SettingsAction::AppearanceChanged),
        }
    }

    fn reload_input_settings(&mut self) {
        let p = wayfire_ini_path();
        let ini = IniEditor::load(&p);
        if let Some(s) = ini.get("input", "mouse_cursor_speed") {
            if let Ok(v) = s.trim().parse::<f32>() {
                self.mouse_speed = v.clamp(-1.0, 1.0);
            }
        }
        if let Some(s) = ini.get("input", "mouse_scroll_speed") {
            if let Ok(v) = s.trim().parse::<f32>() {
                self.mouse_scroll = v.clamp(0.2, 5.0);
            }
        }
        if let Some(s) = ini.get("input", "mouse_accel_profile") {
            self.mouse_is_flat = s.trim() == "flat";
        }
        if let Some(s) = ini.get("input", "natural_scroll") {
            self.mouse_natural_scroll = s.trim() == "true";
        }
    }

    fn sync_input_to_ini(&self) {
        let p = wayfire_ini_path();
        let mut ini = IniEditor::load(&p);
        ini.set("input", "mouse_cursor_speed", &format!("{:.2}", self.mouse_speed));
        ini.set("input", "mouse_scroll_speed", &format!("{:.1}", self.mouse_scroll));
        ini.set(
            "input",
            "mouse_accel_profile",
            if self.mouse_is_flat { "flat" } else { "adaptive" },
        );
        ini.set(
            "input",
            "natural_scroll",
            if self.mouse_natural_scroll { "true" } else { "false" },
        );
        let _ = ini.save(&p);
    }

    fn sync_appearance_to_ini(&self) {
        let p = wayfire_ini_path();
        let mut ini = IniEditor::load(&p);
        let a = &self.config.appearance;
        ini.set("liquid-glass", "blur_iterations", &a.blur_iterations.to_string());
        ini.set("liquid-glass", "blur_offset", &format!("{:.2}", a.blur_offset));
        ini.set("liquid-glass", "corner_radius", &format!("{:.1}", a.corner_radius));
        ini.set("liquid-glass", "refraction_strength", &format!("{:.1}", a.refraction_strength));
        ini.set("liquid-glass", "dispersion", &format!("{:.2}", a.chromatic_aberration));
        ini.set("liquid-glass", "tint_color", &format!("0.95 0.95 0.95 {:.2}", a.tint_alpha));
        let _ = ini.save(&p);
    }

    fn sync_animations_to_ini(&self) {
        let p = wayfire_ini_path();
        let mut ini = IniEditor::load(&p);
        let anim_val = format!("{}ms cubic-bezier 0.16 1.0 0.30 1.0", self.config.animations.wayfire_anim_ms);
        let vs_val = format!("{}ms cubic-bezier 0.16 1.0 0.30 1.0", self.config.animations.vswitch_ms);
        ini.set("animate", "duration", &anim_val);
        ini.set("animate", "zoom_duration", &anim_val);
        ini.set("animate", "zap_duration", &anim_val);
        ini.set("animate", "squeezimize_duration", &anim_val);
        ini.set("vswitch", "duration", &vs_val);
        let _ = ini.save(&p);
    }

    fn sync_performance_to_ini(&self) {
        let p = wayfire_ini_path();
        let mut ini = IniEditor::load(&p);
        let scanout_val = if self.config.performance.direct_scanout { "true" } else { "false" };
        ini.set("liquid-glass", "bypass_on_fullscreen", scanout_val);
        ini.set("idle", "disable_on_fullscreen", scanout_val);
        let _ = ini.save(&p);
    }

    pub fn on_key_press(
        &mut self,
        raw_code: u32,
        keysym: Keysym,
        utf8: Option<&str>,
        modifiers: Modifiers,
        apps: &AppRegistry,
    ) -> Option<SettingsAction> {
        if self.adding_widget {
            match keysym {
                Keysym::Escape => {
                    self.adding_widget = false;
                    self.dirty = true;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    return self.execute_hit(HitAction::SaveNewWidget, 0.0, apps);
                }
                Keysym::Tab => {
                    self.wd_focus = match self.wd_focus {
                        AddWidgetFocus::Name => AddWidgetFocus::Command,
                        AddWidgetFocus::Command => AddWidgetFocus::Name,
                    };
                    self.dirty = true;
                }
                Keysym::BackSpace => {
                    let target = if self.wd_focus == AddWidgetFocus::Name {
                        &mut self.wd_name
                    } else {
                        &mut self.wd_command
                    };
                    target.pop();
                    self.dirty = true;
                }
                _ => {
                    if !modifiers.ctrl && !modifiers.alt && !modifiers.logo {
                        if let Some(txt) = utf8 {
                            let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                            if !clean.is_empty() {
                                if self.wd_focus == AddWidgetFocus::Name {
                                    self.wd_name.push_str(&clean);
                                } else {
                                    self.wd_command.push_str(&clean);
                                }
                                self.dirty = true;
                            }
                        }
                    }
                }
            }
            return None;
        }

        if let Some(uid) = self.recording_uid.clone() {
            if keysym == Keysym::Escape {
                self.recording_uid = None;
                self.pending_mods_preview.clear();
                self.status_banner = "Запись клавиш отменена".to_string();
                self.dirty = true;
                return None;
            }
            if is_modifier_raw_code(raw_code) {
                self.pending_mods_preview = format_mods_preview(modifiers);
                self.dirty = true;
                return None;
            }
            if let Some(key_name) = raw_or_keysym_to_wayfire_key(raw_code, keysym) {
                let combo = format_wayfire_binding(modifiers, &key_name);
                self.update_binding_by_uid(&uid, &combo, apps);
                self.recording_uid = None;
                self.pending_mods_preview.clear();
                self.status_banner = format!("Назначено: {}", pretty_combo(&combo));
                self.dirty = true;
            }
            return None;
        }

        if self.adding_hotkey {
            return self.on_key_add_hotkey_modal(raw_code, keysym, utf8, modifiers, apps);
        }

        if keysym == Keysym::Escape {
            return Some(SettingsAction::Close);
        }

        if self.tab == SettingsTab::Hotkeys {
            match keysym {
                Keysym::Down => {
                    if self.selected_row + 1 < self.filtered_indices.len() {
                        self.selected_row += 1;
                        self.dirty = true;
                    }
                }
                Keysym::Up => {
                    if self.selected_row > 0 {
                        self.selected_row -= 1;
                        self.dirty = true;
                    }
                }
                Keysym::Return | Keysym::KP_Enter => {
                    let row = self.selected_row;
                    self.execute_hit(HitAction::RecordHotkeyRow(row), 0.0, apps);
                }
                Keysym::BackSpace => {
                    if self.search_query.pop().is_some() {
                        self.apply_hotkey_filter();
                    }
                }
                _ => {
                    if !modifiers.ctrl && !modifiers.alt && !modifiers.logo {
                        if let Some(txt) = utf8 {
                            let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                            if !clean.is_empty() {
                                self.search_query.push_str(&clean);
                                self.apply_hotkey_filter();
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn on_key_add_hotkey_modal(
        &mut self,
        raw_code: u32,
        keysym: Keysym,
        utf8: Option<&str>,
        modifiers: Modifiers,
        apps: &AppRegistry,
    ) -> Option<SettingsAction> {
        if self.hk_recording {
            if keysym == Keysym::Escape {
                self.hk_recording = false;
                self.pending_mods_preview.clear();
                self.dirty = true;
                return None;
            }
            if is_modifier_raw_code(raw_code) {
                self.pending_mods_preview = format_mods_preview(modifiers);
                self.dirty = true;
                return None;
            }
            if let Some(key_name) = raw_or_keysym_to_wayfire_key(raw_code, keysym) {
                self.hk_binding = format_wayfire_binding(modifiers, &key_name);
                self.hk_recording = false;
                self.pending_mods_preview.clear();
                self.dirty = true;
            }
            return None;
        }

        match keysym {
            Keysym::Escape => {
                self.adding_hotkey = false;
                self.dirty = true;
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.execute_hit(HitAction::SaveNewHotkey, 0.0, apps);
            }
            Keysym::Down if self.hk_mode == AddHotkeyMode::Application && self.hk_focus == AddHotkeyFocus::AppFilter => {
                if self.hk_app_selected + 1 < self.hk_app_matches.len() {
                    self.hk_app_selected += 1;
                    if self.hk_app_selected >= self.hk_app_scroll + 4 {
                        self.hk_app_scroll = self.hk_app_selected - 3;
                    }
                    self.sync_selected_app_fields(apps);
                    self.dirty = true;
                }
            }
            Keysym::Up if self.hk_mode == AddHotkeyMode::Application && self.hk_focus == AddHotkeyFocus::AppFilter => {
                if self.hk_app_selected > 0 {
                    self.hk_app_selected -= 1;
                    if self.hk_app_selected < self.hk_app_scroll {
                        self.hk_app_scroll = self.hk_app_selected;
                    }
                    self.sync_selected_app_fields(apps);
                    self.dirty = true;
                }
            }
            Keysym::BackSpace => {
                let mut changed_q = false;
                match self.hk_focus {
                    AddHotkeyFocus::AppFilter => changed_q = self.hk_app_query.pop().is_some(),
                    AddHotkeyFocus::Label => { self.hk_label.pop(); }
                    AddHotkeyFocus::Command => { self.hk_command.pop(); }
                }
                if changed_q {
                    self.refresh_app_picker(apps);
                }
                self.dirty = true;
            }
            _ => {
                if !modifiers.ctrl && !modifiers.alt && !modifiers.logo {
                    if let Some(txt) = utf8 {
                        let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                        if !clean.is_empty() {
                            match self.hk_focus {
                                AddHotkeyFocus::AppFilter => {
                                    self.hk_app_query.push_str(&clean);
                                    self.refresh_app_picker(apps);
                                }
                                AddHotkeyFocus::Label => self.hk_label.push_str(&clean),
                                AddHotkeyFocus::Command => self.hk_command.push_str(&clean),
                            }
                            self.dirty = true;
                        }
                    }
                }
            }
        }
        None
    }

    fn reload_hotkeys(&mut self, apps: &AppRegistry) {
        let ini = IniEditor::load(&wayfire_ini_path());
        let shell_cfg = load_shell_config();

        let system_defs: &[(&str, &str, &str, &str, &str)] = &[
            ("command", "binding_launcher", "Spotlight Лаунчер", "Открыть поиск приложений", ""),
            ("command", "binding_wallpapers", "Галерея обоев", "Выбор и предпросмотр обоев", ""),
            ("command", "binding_settings", "Настройки шелла", "Открыть окно настроек", ""),
            ("command", "binding_terminal", "Терминал Kitty", "Запустить терминал", "kitty"),
            ("expo", "toggle", "Mission Control (Expo)", "Обзор всех рабочих столов", ""),
            ("vswitch", "binding_left", "Предыдущий рабочий стол", "Перелистнуть влево", ""),
            ("vswitch", "binding_right", "Следующий рабочий стол", "Перелистнуть вправо", ""),
            ("vswitch", "binding_1", "Рабочий стол 1", "Перейти на Space 1", ""),
            ("vswitch", "binding_2", "Рабочий стол 2", "Перейти на Space 2", ""),
            ("vswitch", "binding_3", "Рабочий стол 3", "Перейти на Space 3", ""),
            ("vswitch", "binding_4", "Рабочий стол 4", "Перейти на Space 4", ""),
            ("wm-actions", "minimize", "Свернуть окно", "Минимизировать активное окно", ""),
            ("wm-actions", "toggle_fullscreen", "Полноэкранный режим", "Fullscreen / Direct Scanout", ""),
            ("wm-actions", "toggle_maximize", "Развернуть окно", "Maximize / Restore", ""),
            ("core", "close_top_view", "Закрыть окно", "Закрыть активное окно", ""),
        ];

        let mut list = Vec::new();
        for &(sec, key, label, detail, icon) in system_defs {
            let val = ini.get(sec, key).unwrap_or_default();
            let resolved_icon = if !icon.is_empty() {
                apps.find_by_app_id(icon)
                    .map(|a| a.icon_name.clone())
                    .unwrap_or_else(|| icon.to_string())
            } else {
                String::new()
            };
            list.push(HotkeyEntry {
                uid: format!("{sec}:{key}"),
                section: sec.to_string(),
                ini_key: key.to_string(),
                label: label.to_string(),
                detail: detail.to_string(),
                binding: val,
                icon_name: resolved_icon,
                is_custom: false,
                slug: None,
            });
        }

        for (key, val) in ini.section_pairs("command") {
            let Some(slug) = key.strip_prefix("binding_").map(|s| s.to_string()) else {
                continue;
            };
            if matches!(slug.as_str(), "launcher" | "wallpapers" | "settings" | "terminal") {
                continue;
            }
            let cmd = ini.get("command", &format!("command_{slug}")).unwrap_or_default();
            if cmd.is_empty() {
                continue;
            }
            let meta = shell_cfg.custom_hotkeys.iter().find(|c| c.id == slug);
            let app = find_app_for_command(apps, &cmd);
            let label = meta
                .map(|m| m.label.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| app.map(|a| a.name.clone()))
                .unwrap_or_else(|| format!("Команда: {slug}"));
            let icon_name = meta
                .map(|m| m.icon_name.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| app.map(|a| a.icon_name.clone()))
                .unwrap_or_default();

            list.push(HotkeyEntry {
                uid: format!("command:{key}"),
                section: "command".to_string(),
                ini_key: key,
                label,
                detail: cmd,
                binding: val,
                icon_name,
                is_custom: true,
                slug: Some(slug),
            });
        }

        self.entries = list;
        self.apply_hotkey_filter();
    }

    fn apply_hotkey_filter(&mut self) {
        let q = self.search_query.trim().to_lowercase();
        self.filtered_indices = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                q.is_empty()
                    || e.label.to_lowercase().contains(&q)
                    || e.detail.to_lowercase().contains(&q)
                    || e.binding.to_lowercase().contains(&q)
                    || pretty_combo(&e.binding).to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        self.selected_row = self.selected_row.min(self.filtered_indices.len().saturating_sub(1));
        self.dirty = true;
    }

    fn refresh_app_picker(&mut self, apps: &AppRegistry) {
        let q = self.hk_app_query.trim().to_lowercase();
        self.hk_app_matches = apps
            .apps
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                q.is_empty()
                    || a.name.to_lowercase().contains(&q)
                    || a.desktop_id.to_lowercase().contains(&q)
                    || a.exec.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        self.hk_app_selected = 0;
        self.hk_app_scroll = 0;
        self.sync_selected_app_fields(apps);
    }

    fn sync_selected_app_fields(&mut self, apps: &AppRegistry) {
        if self.hk_mode != AddHotkeyMode::Application {
            return;
        }
        if let Some(&app_idx) = self.hk_app_matches.get(self.hk_app_selected) {
            if let Some(app) = apps.apps.get(app_idx) {
                self.hk_label = app.name.clone();
                self.hk_command = clean_exec_for_command(app);
                self.hk_icon_name = app.icon_name.clone();
            }
        }
    }

    fn update_binding_by_uid(&mut self, uid: &str, new_combo: &str, apps: &AppRegistry) {
        let Some((section, key)) = uid.split_once(':') else {
            return;
        };
        let ini_path = wayfire_ini_path();
        let mut ini = IniEditor::load(&ini_path);
        ini.set(section, key, new_combo);
        let _ = ini.save(&ini_path);
        self.reload_hotkeys(apps);
        for e in &self.entries {
            if !e.is_custom {
                self.config.system_hotkeys.insert(e.uid.clone(), e.binding.clone());
            } else if let Some(slug) = &e.slug {
                if let Some(ex) = self.config.custom_hotkeys.iter_mut().find(|c| c.id == *slug) {
                    ex.binding = e.binding.clone();
                }
            }
        }
        let _ = save_shell_config(&self.config);
    }

    fn commit_new_hotkey(&mut self, apps: &AppRegistry) -> bool {
        let cmd = self.hk_command.trim();
        let combo = self.hk_binding.trim();
        if cmd.is_empty() || combo.is_empty() {
            return false;
        }
        let label = if self.hk_label.trim().is_empty() {
            cmd.split_whitespace().next().unwrap_or("App").to_string()
        } else {
            self.hk_label.trim().to_string()
        };
        let slug = unique_slug(&label);
        let ini_path = wayfire_ini_path();
        let mut ini = IniEditor::load(&ini_path);
        ini.set("command", &format!("binding_{slug}"), combo);
        ini.set("command", &format!("command_{slug}"), cmd);
        let _ = ini.save(&ini_path);

        self.config.custom_hotkeys.retain(|c| c.id != slug);
        self.config.custom_hotkeys.push(CustomHotkeyConfig {
            id: slug,
            label,
            command: cmd.to_string(),
            icon_name: self.hk_icon_name.clone(),
            binding: combo.to_string(),
        });
        let _ = save_shell_config(&self.config);
        self.reload_hotkeys(apps);
        true
    }

    fn delete_custom_hotkey(&mut self, binding_key: &str, slug: Option<&str>, apps: &AppRegistry) {
        let ini_path = wayfire_ini_path();
        let mut ini = IniEditor::load(&ini_path);
        ini.remove("command", binding_key);
        if let Some(s) = slug {
            ini.remove("command", &format!("command_{s}"));
            self.config.custom_hotkeys.retain(|c| c.id != s);
            let _ = save_shell_config(&self.config);
        }
        let _ = ini.save(&ini_path);
        self.reload_hotkeys(apps);
    }

    pub fn build_draw_list(
        &mut self,
        ctx: &mut RenderContext,
        apps: &mut AppRegistry,
        ipc_state: &WayfireStateSnapshot,
        draw: &mut DrawList,
    ) {
        draw.clear();
        self.hitboxes.clear();
        if !self.open {
            return;
        }

        let p = self.reveal_spring.value.clamp(0.0, 1.05);
        let alpha = p.clamp(0.0, 1.0);
        let scale = self.scale.max(1) as f32;

        // Align 1:1 with custom GlassRegion so libliquid-glass rim is the single card frame
        let x = MARGIN;
        let y = MARGIN;
        let w = self.width as f32 - MARGIN * 2.0;
        let h = self.height as f32 - MARGIN * 2.0;

        draw.push_soft_shadow(x + 2.0, y + 6.0, w - 4.0, h - 2.0, CARD_RADIUS, 14.0, [0.0, 0.0, 0.0, 0.30 * alpha]);
        draw.push_rounded_rect_glass(
            x,
            y,
            w,
            h,
            CARD_RADIUS,
            [0.04, 0.06, 0.10, 0.34 * alpha],
            [1.0, 1.0, 1.0, 0.08 * alpha],
            0.8,
            0.03 * alpha,
        );

        // Left Sidebar
        let sb_x = x + 10.0;
        let sb_y = y + 12.0;
        let sb_h = h - 24.0;
        draw.push_rounded_rect_bordered(
            sb_x,
            sb_y,
            SIDEBAR_W - 14.0,
            sb_h,
            16.0,
            [1.0, 1.0, 1.0, 0.04 * alpha],
            [1.0, 1.0, 1.0, 0.14 * alpha],
            1.0,
        );
        draw.push_text_shadowed(ctx, "Настройки Glass", sb_x + 14.0, sb_y + 28.0, FontWeight::Semibold, 14.5, scale, [0.98, 0.98, 1.0, 0.98 * alpha]);
        draw.push_rect(sb_x + 12.0, sb_y + 42.0, SIDEBAR_W - 38.0, 1.0, [1.0, 1.0, 1.0, 0.12 * alpha]);

        let mut ty = sb_y + 54.0;
        for &(tab_id, title, sub) in SettingsTab::all() {
            let active = self.tab == tab_id;
            let tw = SIDEBAR_W - 28.0;
            let th = 48.0;
            let tx = sb_x + 7.0;
            let hov = self.is_hovered(tx, ty, tw, th);
            let fill_a = if active {
                GLASS_ACTIVE_CAPSULE[3]
            } else if hov {
                GLASS_HOVER_CAPSULE[3] * 0.75
            } else {
                0.0
            };
            if fill_a > 0.0 {
                draw.push_rounded_rect_bordered(
                    tx,
                    ty,
                    tw,
                    th,
                    12.0,
                    [1.0, 1.0, 1.0, fill_a * alpha],
                    [1.0, 1.0, 1.0, if active { 0.34 } else { 0.14 } * alpha],
                    1.0,
                );
            }
            draw.push_text_shadowed(ctx, title, tx + 11.0, ty + 21.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, (if active { 1.0 } else { 0.86 }) * alpha]);
            draw.push_text_shadowed(ctx, sub, tx + 11.0, ty + 38.0, FontWeight::Regular, 10.0, scale, [0.76, 0.79, 0.84, 0.78 * alpha]);
            self.hitboxes.push(HitRect {
                x: tx,
                y: ty,
                w: tw,
                h: th,
                action: HitAction::SelectTab(tab_id),
            });
            ty += th + 6.0;
        }

        // Sidebar bottom Glass toggle
        let g_label = if ipc_state.liquid_glass_enabled { "Glass: Активен" } else { "Glass: Выключен" };
        self.push_btn(ctx, draw, sb_x + 10.0, sb_y + sb_h - 42.0, SIDEBAR_W - 34.0, 30.0, g_label, alpha, ipc_state.liquid_glass_enabled, scale, HitAction::ToggleGlass);

        // Right content header
        let cx = x + SIDEBAR_W + 8.0;
        let cw = x + w - 16.0 - cx;
        let tab_title = SettingsTab::all()
            .iter()
            .find(|t| t.0 == self.tab)
            .map(|t| t.1)
            .unwrap_or("Настройки");
        draw.push_text_shadowed(ctx, tab_title, cx + 4.0, y + 36.0, FontWeight::Semibold, 16.0, scale, [0.98, 0.99, 1.0, 0.98 * alpha]);
        if !self.status_banner.is_empty() {
            let bm = ctx.truncate_text(&self.status_banner, cw - 200.0, FontWeight::Regular, 11.5, scale);
            draw.push_text_shadowed(ctx, &bm, cx + 190.0, y + 35.0, FontWeight::Regular, 11.5, scale, [0.84, 0.94, 0.88, 0.90 * alpha]);
        }
        self.push_btn(ctx, draw, x + w - 76.0, y + 16.0, 58.0, 26.0, "Esc", alpha, false, scale, HitAction::Close);
        draw.push_rect(cx, y + 52.0, cw, 1.0, [1.0, 1.0, 1.0, 0.14 * alpha]);

        let view_y = y + 60.0;
        let view_bottom = y + h - 14.0;

        match self.tab {
            SettingsTab::Widgets => self.draw_widgets_tab(ctx, draw, cx, view_y, cw, view_bottom, alpha, scale),
            SettingsTab::Wallpapers => self.draw_wallpapers_tab(ctx, draw, cx, view_y, cw, view_bottom, alpha, scale),
            SettingsTab::Appearance => self.draw_appearance_tab(ctx, draw, cx, view_y, cw, view_bottom, alpha, scale),
            SettingsTab::Animations => self.draw_animations_tab(ctx, draw, cx, view_y, cw, view_bottom, alpha, scale),
            SettingsTab::Hotkeys => self.draw_hotkeys_tab(ctx, apps, draw, cx, view_y, cw, view_bottom, alpha, scale),
            SettingsTab::Performance => self.draw_performance_tab(ctx, draw, cx, view_y, cw, view_bottom, alpha, scale),
            SettingsTab::System => self.draw_system_tab(ctx, draw, cx, view_y, cw, view_bottom, alpha, scale),
        }

        // Sleek scrollbar indicator on scrollable tabs
        let max_scroll = self.max_scroll_for_tab();
        if max_scroll > 1.0 && !self.adding_hotkey && !self.adding_widget {
            let track_h = (view_bottom - view_y).max(20.0);
            let total_h = track_h + max_scroll;
            let thumb_h = (track_h * (track_h / total_h)).clamp(28.0, track_h);
            let frac = (self.scroll_px / max_scroll).clamp(0.0, 1.0);
            let thumb_y = view_y + frac * (track_h - thumb_h);
            draw.push_rounded_rect(x + w - 8.5, thumb_y, 3.0, thumb_h, 1.5, [1.0, 1.0, 1.0, 0.34 * alpha]);
        }

        if self.adding_hotkey {
            self.draw_add_hotkey_modal(ctx, apps, draw, x, y, w, h, alpha, scale);
        } else if self.adding_widget {
            self.draw_add_widget_modal(ctx, draw, x, y, w, h, alpha, scale);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_widgets_tab(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y_top: f32, w: f32, y_bot: f32, alpha: f32, scale: f32) {
        let mut cy = y_top - self.scroll_px;

        // Top action row
        if cy + 36.0 >= y_top && cy <= y_bot {
            let bw = ((w - 10.0) * 0.5).floor();
            self.push_btn(ctx, draw, x, cy, bw, 34.0, "Перемещать виджеты на столе", alpha, true, scale, HitAction::EnterWidgetEditMode);
            self.push_btn(ctx, draw, x + bw + 10.0, cy, bw, 34.0, "+ Создать свой CLI-виджет", alpha, false, scale, HitAction::OpenAddWidgetModal);
        }
        cy += 48.0;

        if cy + 20.0 >= y_top && cy <= y_bot {
            draw.push_text_shadowed(ctx, "Готовые пресеты", x + 2.0, cy + 14.0, FontWeight::Semibold, 12.5, scale, [0.90, 0.92, 0.96, 0.90 * alpha]);
        }
        cy += 24.0;

        let presets = widget_presets();
        for (idx, preset) in presets.iter().enumerate() {
            let rh = 52.0;
            if cy + rh >= y_top && cy <= y_bot {
                let existing = self.config.widgets.iter().find(|w| w.command == preset.command);
                draw.push_rounded_rect_bordered(x, cy, w, rh, 12.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.16 * alpha], 1.0);
                draw.push_text_shadowed(ctx, preset.name, x + 12.0, cy + 21.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
                let desc = ctx.truncate_text(preset.description, w - 165.0, FontWeight::Regular, 10.5, scale);
                draw.push_text_shadowed(ctx, &desc, x + 12.0, cy + 39.0, FontWeight::Regular, 10.5, scale, [0.76, 0.79, 0.85, 0.82 * alpha]);

                let (btn_lbl, prim) = match existing {
                    Some(wcfg) if wcfg.enabled => ("Включён ✓", true),
                    Some(_) => ("Включить", false),
                    None => ("+ На стол", false),
                };
                self.push_btn(ctx, draw, x + w - 122.0, cy + 12.0, 110.0, 28.0, btn_lbl, alpha, prim, scale, HitAction::AddPreset(idx));
            }
            cy += rh + 8.0;
        }

        cy += 8.0;
        if cy + 20.0 >= y_top && cy <= y_bot {
            draw.push_text_shadowed(
                ctx,
                &format!("Активные и добавленные виджеты ({})", self.config.widgets.len()),
                x + 2.0,
                cy + 14.0,
                FontWeight::Semibold,
                12.5,
                scale,
                [0.90, 0.92, 0.96, 0.90 * alpha],
            );
        }
        cy += 24.0;

        let list = self.config.widgets.clone();
        for wcfg in &list {
            let rh = 72.0;
            if cy + rh >= y_top && cy <= y_bot {
                draw.push_rounded_rect_bordered(x, cy, w, rh, 12.0, [1.0, 1.0, 1.0, 0.05 * alpha], [1.0, 1.0, 1.0, 0.16 * alpha], 1.0);
                draw.push_text_shadowed(ctx, &wcfg.name, x + 12.0, cy + 22.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
                draw.push_text_shadowed(ctx, &format!("$ {}", wcfg.command), x + 12.0, cy + 40.0, FontWeight::Mono, 10.5, scale, [0.76, 0.80, 0.86, 0.84 * alpha]);

                // Toggle + Delete top right
                self.draw_toggle(draw, x + w - 88.0, cy + 10.0, wcfg.enabled, alpha, HitAction::ToggleWidgetEnabled(wcfg.id));
                self.push_btn(ctx, draw, x + w - 34.0, cy + 9.0, 24.0, 24.0, "×", alpha, false, scale, HitAction::DeleteWidget(wcfg.id));

                // Coordinate steppers bottom row: X, Y, W, H
                let sy = cy + 46.0;
                let specs = [
                    ("X", wcfg.x, WidgetField::X(-20), WidgetField::X(20)),
                    ("Y", wcfg.y, WidgetField::Y(-20), WidgetField::Y(20)),
                    ("W", wcfg.width as i32, WidgetField::W(-20), WidgetField::W(20)),
                    ("H", wcfg.height as i32, WidgetField::H(-20), WidgetField::H(20)),
                ];
                let mut sx = x + 12.0;
                for (lbl, val, dec_f, inc_f) in specs {
                    draw.push_text_shadowed(ctx, &format!("{lbl}:{val}"), sx, sy + 14.0, FontWeight::Mono, 10.5, scale, [0.85, 0.87, 0.92, 0.88 * alpha]);
                    self.push_btn(ctx, draw, sx + 54.0, sy, 22.0, 20.0, "−", alpha, false, scale, HitAction::StepWidgetGeo(wcfg.id, dec_f));
                    self.push_btn(ctx, draw, sx + 78.0, sy, 22.0, 20.0, "+", alpha, false, scale, HitAction::StepWidgetGeo(wcfg.id, inc_f));
                    sx += 112.0;
                }
            }
            cy += rh + 8.0;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_wallpapers_tab(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y_top: f32, w: f32, _y_bot: f32, alpha: f32, scale: f32) {
        let mut cy = y_top;
        draw.push_rounded_rect_bordered(x, cy, w, 74.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.18 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Папка с обоями", x + 14.0, cy + 24.0, FontWeight::Semibold, 13.0, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        let folder_txt = ctx.truncate_text(&self.config.wallpaper.folder, w - 180.0, FontWeight::Mono, 11.5, scale);
        draw.push_text_shadowed(ctx, &folder_txt, x + 14.0, cy + 48.0, FontWeight::Mono, 11.5, scale, [0.80, 0.83, 0.88, 0.88 * alpha]);
        self.push_btn(ctx, draw, x + w - 150.0, cy + 22.0, 134.0, 30.0, "Выбрать папку...", alpha, false, scale, HitAction::PickWallpaperFolder);
        cy += 88.0;

        draw.push_rounded_rect_bordered(x, cy, w, 84.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.18 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Автосмена обоев по таймеру", x + 14.0, cy + 25.0, FontWeight::Semibold, 13.0, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        let opts = [(0u32, "Выкл"), (15, "15 мин"), (30, "30 мин"), (60, "60 мин")];
        let bw = ((w - 28.0 - 30.0) / 4.0).floor();
        for (i, &(mins, lbl)) in opts.iter().enumerate() {
            let bx = x + 14.0 + i as f32 * (bw + 10.0);
            let active = self.config.wallpaper.auto_rotate_minutes == mins;
            self.push_btn(ctx, draw, bx, cy + 40.0, bw, 30.0, lbl, alpha, active, scale, HitAction::SetAutoRotate(mins));
        }
        cy += 98.0;

        let active_name = self
            .config
            .wallpaper
            .current_path
            .as_deref()
            .unwrap_or("assets/wallpaper.png (по умолчанию)");
        draw.push_rounded_rect_bordered(x, cy, w, 74.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.18 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Текущие обои (Super + W для выбора)", x + 14.0, cy + 24.0, FontWeight::Semibold, 13.0, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        let cur_short = ctx.truncate_text(active_name, w - 210.0, FontWeight::Regular, 11.5, scale);
        draw.push_text_shadowed(ctx, &cur_short, x + 14.0, cy + 48.0, FontWeight::Regular, 11.5, scale, [0.80, 0.83, 0.88, 0.86 * alpha]);
        self.push_btn(ctx, draw, x + w - 184.0, cy + 22.0, 168.0, 32.0, "Открыть галерею (Win+W)", alpha, true, scale, HitAction::OpenWallpaperGallery);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_appearance_tab(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y_top: f32, w: f32, y_bot: f32, alpha: f32, scale: f32) {
        let a = self.config.appearance.clone();
        let rows: &[(SliderId, &str, f32, f32, f32, String)] = &[
            (SliderId::BlurOffset, "Радиус размытия (Blur Offset)", a.blur_offset, 0.5, 6.0, format!("{:.2}", a.blur_offset)),
            (SliderId::BlurIters, "Глубина Dual-Kawase (Итерации)", a.blur_iterations as f32, 1.0, 5.0, format!("{}", a.blur_iterations)),
            (SliderId::Refraction, "Сила преломления фаски", a.refraction_strength, 0.0, 60.0, format!("{:.0} px", a.refraction_strength)),
            (SliderId::Dispersion, "Хроматическая аберрация", a.chromatic_aberration, 0.0, 0.8, format!("{:.2}", a.chromatic_aberration)),
            (SliderId::CornerRadius, "Скругление углов панелей", a.corner_radius, 0.0, 32.0, format!("{:.0} px", a.corner_radius)),
            (SliderId::TintAlpha, "Прозрачность стекла (Tint Alpha)", a.tint_alpha, 0.02, 0.35, format!("{:.2}", a.tint_alpha)),
            (SliderId::MenubarHeight, "Высота верхнего MenuBar", a.menubar_height as f32, 24.0, 40.0, format!("{} px", a.menubar_height)),
            (SliderId::DockIconSize, "Базовый размер иконок Dock", a.dock_icon_size, 32.0, 60.0, format!("{:.0} px", a.dock_icon_size)),
            (SliderId::DockMagnify, "Увеличение Dock при наведении", a.dock_magnify, 1.0, 1.8, format!("{:.2}×", a.dock_magnify)),
        ];

        let mut cy = y_top - self.scroll_px;
        if cy + 36.0 >= y_top && cy <= y_bot {
            let bw = ((w - 20.0) / 3.0).floor();
            let presets = [
                (0u8, "Кристалл (macOS)"),
                (1u8, "Матовое стекло"),
                (2u8, "Минимум iGPU"),
            ];
            for (i, (pid, lbl)) in presets.iter().enumerate() {
                let bx = x + i as f32 * (bw + 10.0);
                let active = (*pid == 0 && (a.refraction_strength - 22.0).abs() < 1.5 && a.blur_iterations == 3)
                    || (*pid == 1 && (a.blur_offset - 3.1).abs() < 0.25 && a.blur_iterations == 4)
                    || (*pid == 2 && a.blur_iterations == 1);
                self.push_btn(ctx, draw, bx, cy, bw, 32.0, lbl, alpha, active, scale, HitAction::ApplyGlassPreset(*pid));
            }
        }
        cy += 44.0;

        for (id, label, val, min, max, val_txt) in rows {
            if cy + 44.0 >= y_top && cy <= y_bot {
                self.draw_slider_row(ctx, draw, x, cy, w, *id, label, *val, *min, *max, val_txt, alpha, scale);
            }
            cy += 48.0;
        }

        if cy + 46.0 >= y_top && cy <= y_bot {
            draw.push_rounded_rect_bordered(x, cy, w, 44.0, 12.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.16 * alpha], 1.0);
            draw.push_text_shadowed(ctx, "Автоскрытие Dock при перекрытии окном", x + 14.0, cy + 27.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.95 * alpha]);
            self.draw_toggle(draw, x + w - 58.0, cy + 10.0, a.dock_autohide, alpha, HitAction::ToggleDockAutohide);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_animations_tab(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y_top: f32, w: f32, y_bot: f32, alpha: f32, scale: f32) {
        let mut cy = y_top - self.scroll_px;

        // Mouse sensitivity & input controls right at the top (immediately visible without scrolling)
        if cy + 44.0 >= y_top && cy <= y_bot {
            let spd_txt = format!("{:+.2}", self.mouse_speed);
            self.draw_slider_row(ctx, draw, x, cy, w, SliderId::MouseCursorSpeed, "Чувствительность мыши (DPI / Cursor Speed)", self.mouse_speed, -1.0, 1.0, &spd_txt, alpha, scale);
        }
        cy += 48.0;

        if cy + 38.0 >= y_top && cy <= y_bot {
            let presets: [(i32, &str); 5] = [
                (-75, "−0.75 Снайпер"),
                (-50, "−0.50 Dota"),
                (-25, "−0.25 Мягко"),
                (0, "0.00 Норма"),
                (35, "+0.35 Быстро"),
            ];
            let gap = 8.0;
            let bw = ((w - gap * 4.0) / 5.0).floor();
            for (i, (milli, lbl)) in presets.iter().enumerate() {
                let target = *milli as f32 / 100.0;
                let active = (self.mouse_speed - target).abs() < 0.04;
                let bx = x + i as f32 * (bw + gap);
                self.push_btn(ctx, draw, bx, cy, bw, 32.0, lbl, alpha, active, scale, HitAction::SetMouseSpeedPreset(*milli));
            }
        }
        cy += 42.0;

        if cy + 44.0 >= y_top && cy <= y_bot {
            let scr_txt = format!("{:.1}×", self.mouse_scroll);
            self.draw_slider_row(ctx, draw, x, cy, w, SliderId::MouseScrollSpeed, "Скорость колеса мыши (Scroll Speed)", self.mouse_scroll, 0.2, 3.0, &scr_txt, alpha, scale);
        }
        cy += 48.0;

        if cy + 44.0 >= y_top && cy <= y_bot {
            draw.push_rounded_rect_bordered(x, cy, w, 44.0, 12.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.16 * alpha], 1.0);
            draw.push_text_shadowed(ctx, "Прямой ввод без акселерации (Flat / Gaming Profile)", x + 14.0, cy + 27.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.95 * alpha]);
            self.draw_toggle(draw, x + w - 58.0, cy + 10.0, self.mouse_is_flat, alpha, HitAction::ToggleMouseFlatProfile);
        }
        cy += 48.0;

        if cy + 44.0 >= y_top && cy <= y_bot {
            draw.push_rounded_rect_bordered(x, cy, w, 44.0, 12.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.16 * alpha], 1.0);
            draw.push_text_shadowed(ctx, "Естественная прокрутка мыши (Natural Scroll)", x + 14.0, cy + 27.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.95 * alpha]);
            self.draw_toggle(draw, x + w - 58.0, cy + 10.0, self.mouse_natural_scroll, alpha, HitAction::ToggleMouseNaturalScroll);
        }
        cy += 48.0;

        if cy + 44.0 >= y_top && cy <= y_bot {
            let lvl_txt = match self.kbd_backlight.round() as i32 {
                0 => "Выкл",
                1 => "Низкая",
                2 => "Средняя",
                _ => "Макс",
            };
            self.draw_slider_row(ctx, draw, x, cy, w, SliderId::KeyboardBacklight, "Подсветка клавиатуры ASUS TUF", self.kbd_backlight, 0.0, 3.0, lvl_txt, alpha, scale);
        }
        cy += 52.0;

        if cy + 62.0 >= y_top && cy <= y_bot {
            draw.push_rounded_rect_bordered(x, cy, w, 56.0, 12.0, [1.0, 1.0, 1.0, 0.04 * alpha], [1.0, 1.0, 1.0, 0.14 * alpha], 1.0);
            draw.push_text_shadowed(ctx, "Раскладка клавиатуры: English (US) / Russian", x + 14.0, cy + 24.0, FontWeight::Semibold, 12.5, scale, [0.96, 0.97, 1.0, 0.94 * alpha]);
            draw.push_text_shadowed(ctx, "Переключение: Win + Space или Alt + Shift", x + 14.0, cy + 43.0, FontWeight::Regular, 11.5, scale, [0.78, 0.81, 0.86, 0.82 * alpha]);
        }
        cy += 66.0;

        let an = self.config.animations.clone();
        let rows: &[(SliderId, &str, f32, f32, f32, String)] = &[
            (SliderId::SpringStiffness, "Жесткость пружинного движка (Stiffness)", an.spring_stiffness, 180.0, 750.0, format!("{:.0}", an.spring_stiffness)),
            (SliderId::SpringDamping, "Затухание пружин (Damping)", an.spring_damping, 14.0, 60.0, format!("{:.0}", an.spring_damping)),
            (SliderId::WayfireAnimMs, "Длительность анимации окон (animate)", an.wayfire_anim_ms as f32, 100.0, 500.0, format!("{} мс", an.wayfire_anim_ms)),
            (SliderId::VswitchMs, "Инерция перелистывания столов (vswitch)", an.vswitch_ms as f32, 100.0, 500.0, format!("{} мс", an.vswitch_ms)),
        ];
        for (id, label, val, min, max, val_txt) in rows {
            if cy + 44.0 >= y_top && cy <= y_bot {
                self.draw_slider_row(ctx, draw, x, cy, w, *id, label, *val, *min, *max, val_txt, alpha, scale);
            }
            cy += 50.0;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_hotkeys_tab(&mut self, ctx: &mut RenderContext, apps: &mut AppRegistry, draw: &mut DrawList, x: f32, y_top: f32, w: f32, y_bot: f32, alpha: f32, scale: f32) {
        // Search bar + Add button
        let sw = w - 150.0;
        draw.push_rounded_rect_bordered(x, y_top, sw, 34.0, 10.0, [1.0, 1.0, 1.0, 0.06 * alpha], [1.0, 1.0, 1.0, 0.20 * alpha], 1.0);
        let q_txt = if self.search_query.is_empty() {
            "Поиск хоткея (название, команда или клавиша)..."
        } else {
            &self.search_query
        };
        let q_col = if self.search_query.is_empty() { [0.75, 0.78, 0.84, 0.65 * alpha] } else { [0.98, 0.99, 1.0, 0.96 * alpha] };
        draw.push_text_shadowed(ctx, q_txt, x + 12.0, y_top + 22.0, FontWeight::Regular, 12.0, scale, q_col);
        self.push_btn(ctx, draw, x + sw + 8.0, y_top, 142.0, 34.0, "+ Добавить хоткей", alpha, true, scale, HitAction::OpenAddHotkeyModal);

        let list_y = y_top + 44.0;
        let start_row = (self.scroll_px / 54.0).floor() as usize;
        let max_rows = ((y_bot - list_y) / 54.0).floor().max(1.0) as usize;
        let count = self.filtered_indices.len();

        for slot in 0..max_rows {
            let r = start_row + slot;
            if r >= count {
                break;
            }
            let entry = self.entries[self.filtered_indices[r]].clone();
            let ry = list_y + slot as f32 * 54.0;
            let rh = 48.0;
            let is_rec = self.recording_uid.as_deref() == Some(entry.uid.as_str());
            let is_sel = r == self.selected_row;
            let is_hov = self.is_hovered(x, ry, w, rh);

            let bg_a = if is_rec { 0.24 } else if is_sel { GLASS_ACTIVE_CAPSULE[3] } else if is_hov { GLASS_HOVER_CAPSULE[3] } else { GLASS_FILL[3] };
            let bdr_a = if is_rec { 0.56 } else if is_sel { 0.34 } else { 0.14 };
            draw.push_rounded_rect_bordered(x, ry, w, rh, 12.0, [1.0, 1.0, 1.0, bg_a * alpha], [1.0, 1.0, 1.0, bdr_a * alpha], 1.0);

            if !entry.icon_name.is_empty() {
                let target_px = (26.0 * scale).round() as u32;
                if let Some(tex) = ctx.get_or_upload_icon(apps, &entry.icon_name, &entry.label, target_px) {
                    draw.push_icon(&tex, x + 10.0, ry + 11.0, 26.0, 26.0, alpha, 6.0);
                }
            } else {
                draw.push_rounded_rect_bordered(x + 10.0, ry + 11.0, 26.0, 26.0, 7.0, [1.0, 1.0, 1.0, 0.10 * alpha], [1.0, 1.0, 1.0, 0.20 * alpha], 1.0);
                let tag = if entry.section == "command" { "Cmd" } else { "WM" };
                draw.push_text(ctx, tag, x + 13.0, ry + 28.0, FontWeight::Mono, 8.5, scale, [0.95, 0.96, 1.0, 0.88 * alpha]);
            }

            draw.push_text_shadowed(ctx, &ctx.truncate_text(&entry.label, w - 260.0, FontWeight::Semibold, 12.5, scale), x + 46.0, ry + 20.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
            draw.push_text_shadowed(ctx, &ctx.truncate_text(&entry.detail, w - 260.0, FontWeight::Regular, 10.5, scale), x + 46.0, ry + 37.0, FontWeight::Regular, 10.5, scale, [0.76, 0.79, 0.85, 0.82 * alpha]);

            self.hitboxes.push(HitRect { x, y: ry, w: w - 180.0, h: rh, action: HitAction::SelectHotkeyRow(r) });

            let mut rx = x + w - 10.0;
            if entry.is_custom {
                rx -= 26.0;
                self.push_btn(ctx, draw, rx, ry + 11.0, 24.0, 24.0, "×", alpha, false, scale, HitAction::DeleteHotkeyRow(r));
                rx -= 8.0;
            }
            let cap_x = draw_keycaps_right(ctx, draw, &entry.binding, is_rec, &self.pending_mods_preview, rx, ry + 11.0, alpha, scale);
            self.hitboxes.push(HitRect { x: cap_x, y: ry + 6.0, w: (rx - cap_x).max(40.0), h: rh - 12.0, action: HitAction::RecordHotkeyRow(r) });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_performance_tab(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y_top: f32, w: f32, _y_bot: f32, alpha: f32, scale: f32) {
        let (gpu_n, gpu_b, is_igpu) = ctx.gpu_info();
        let gpu_label = format!("GPU: {gpu_n} ({gpu_b})");
        let (pss_mb, rss_mb) = read_self_memory_mb();
        let mut cy = y_top;

        draw.push_rounded_rect_bordered(x, cy, w, 92.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.20 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Аппаратное ускорение UI (Vulkan / Wayland)", x + 14.0, cy + 24.0, FontWeight::Semibold, 13.0, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        draw.push_text_shadowed(
            ctx,
            &ctx.truncate_text(&gpu_label, w - 28.0, FontWeight::Mono, 11.5, scale),
            x + 14.0,
            cy + 48.0,
            FontWeight::Mono,
            11.5,
            scale,
            [0.86, 0.94, 0.88, 0.94 * alpha],
        );
        let role_desc = if is_igpu {
            "Активна iGPU — дискретная GTX 1650 полностью свободна для игр"
        } else {
            "Активный Vulkan-адаптер для рендера шелла"
        };
        draw.push_text_shadowed(ctx, role_desc, x + 14.0, cy + 72.0, FontWeight::Regular, 11.5, scale, [0.78, 0.81, 0.87, 0.86 * alpha]);
        cy += 104.0;

        draw.push_rounded_rect_bordered(x, cy, w, 64.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.18 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Потребление памяти шеллом (без Electron/GTK/Qt)", x + 14.0, cy + 25.0, FontWeight::Semibold, 13.0, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        draw.push_text_shadowed(ctx, &format!("PSS (реальная ОЗУ): {:.1} МиБ   |   RSS: {:.1} МиБ   |   Idle CPU: 0%", pss_mb, rss_mb), x + 14.0, cy + 48.0, FontWeight::Mono, 11.5, scale, [0.85, 0.88, 0.93, 0.90 * alpha]);
        cy += 78.0;

        draw.push_rounded_rect_bordered(x, cy, w, 54.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.18 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Пауза виджетов (SIGSTOP) и анимаций в полноэкранных играх", x + 14.0, cy + 32.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        self.draw_toggle(draw, x + w - 58.0, cy + 15.0, self.config.performance.pause_on_fullscreen, alpha, HitAction::TogglePauseFullscreen);
        cy += 64.0;

        draw.push_rounded_rect_bordered(x, cy, w, 54.0, 14.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.18 * alpha], 1.0);
        draw.push_text_shadowed(ctx, "Direct Scanout и bypass Liquid Glass в играх", x + 14.0, cy + 32.0, FontWeight::Semibold, 12.5, scale, [0.98, 0.98, 1.0, 0.96 * alpha]);
        self.draw_toggle(draw, x + w - 58.0, cy + 15.0, self.config.performance.direct_scanout, alpha, HitAction::ToggleDirectScanout);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_system_tab(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y_top: f32, w: f32, y_bot: f32, alpha: f32, scale: f32) {
        let snap = self.sys_snap.clone();
        let mut cy = y_top - self.scroll_px;

        let visible = |top: f32, h: f32| top + h >= y_top - 4.0 && top <= y_bot;

        // 1. Sliders: Brightness & Audio Volume
        if visible(cy, 42.0) {
            self.draw_slider_row(
                ctx,
                draw,
                x,
                cy,
                w,
                SliderId::SysBrightness,
                "Яркость экрана (eDP)",
                snap.brightness_pct as f32,
                5.0,
                100.0,
                &format!("{}%", snap.brightness_pct),
                alpha,
                scale,
            );
        }
        cy += 48.0;

        if visible(cy, 42.0) {
            self.draw_slider_row(
                ctx,
                draw,
                x,
                cy,
                w,
                SliderId::SysVolume,
                "Громкость звука (PipeWire)",
                snap.volume_pct as f32,
                0.0,
                100.0,
                if snap.volume_muted {
                    "Mute".to_string()
                } else {
                    format!("{}%", snap.volume_pct)
                }
                .as_str(),
                alpha,
                scale,
            );
        }
        cy += 48.0;

        if visible(cy, 42.0) {
            let spd_txt = format!("{:+.2}", self.mouse_speed);
            self.draw_slider_row(
                ctx,
                draw,
                x,
                cy,
                w,
                SliderId::MouseCursorSpeed,
                "Чувствительность мыши (DPI / Speed)",
                self.mouse_speed,
                -1.0,
                1.0,
                &spd_txt,
                alpha,
                scale,
            );
        }
        cy += 50.0;

        // 2. Quick System Toggles strip (Night Light, Caffeine, Mic Mute, Rescan)
        if visible(cy, 44.0) {
            let gap = 8.0;
            let bw = (w - gap * 3.0) / 4.0;
            let quick: [(&str, bool, SysCmd); 4] = [
                ("Ночной свет", snap.night_light_on, SysCmd::ToggleNightLight),
                ("Кофеин (Awake)", snap.caffeine_on, SysCmd::ToggleCaffeine),
                ("Микр. Mute", snap.mic_muted, SysCmd::ToggleMicMute),
                ("Обновить всё", false, SysCmd::RefreshAll { scan_wifi: true }),
            ];
            for (i, (lbl, active, cmd)) in quick.into_iter().enumerate() {
                let bx = x + i as f32 * (bw + gap);
                self.push_btn(ctx, draw, bx, cy, bw, 36.0, lbl, alpha, active, scale, HitAction::Sys(cmd));
            }
        }
        cy += 48.0;

        // 3. Display Refresh Rate & Output Mode
        if visible(cy, 58.0) {
            draw.push_rounded_rect_bordered(
                x,
                cy,
                w,
                54.0,
                12.0,
                [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha],
                [1.0, 1.0, 1.0, 0.16 * alpha],
                1.0,
            );
            let disp_title = format!(
                "Экран {}: {} @ {} Hz",
                snap.display_name, snap.display_mode, snap.display_hz
            );
            draw.push_text_shadowed(ctx, &disp_title, x + 14.0, cy + 31.0, FontWeight::Semibold, 12.5, scale, [0.96, 0.98, 1.0, 0.96 * alpha]);
            if let Some(ref m60) = snap.mode_60 {
                self.push_btn(
                    ctx,
                    draw,
                    x + w - 188.0,
                    cy + 11.0,
                    86.0,
                    32.0,
                    "60 Гц",
                    alpha,
                    snap.display_hz <= 75,
                    scale,
                    HitAction::Sys(SysCmd::SetDisplayMode(m60.clone())),
                );
            }
            if let Some(ref m120) = snap.mode_120 {
                self.push_btn(
                    ctx,
                    draw,
                    x + w - 96.0,
                    cy + 11.0,
                    86.0,
                    32.0,
                    "120 Гц",
                    alpha,
                    snap.display_hz > 75,
                    scale,
                    HitAction::Sys(SysCmd::SetDisplayMode(m120.clone())),
                );
            }
        }
        cy += 64.0;

        // 4. Power Profile & ASUS TUF Battery Limit / Kbd LED
        if visible(cy, 96.0) {
            draw.push_rounded_rect_bordered(
                x,
                cy,
                w,
                92.0,
                12.0,
                [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha],
                [1.0, 1.0, 1.0, 0.16 * alpha],
                1.0,
            );
            draw.push_text_shadowed(ctx, "Профиль питания и ASUS TUF", x + 14.0, cy + 25.0, FontWeight::Semibold, 12.5, scale, [0.96, 0.98, 1.0, 0.96 * alpha]);
            let profiles = [
                ("Тихий", "Quiet"),
                ("Баланс", "Balanced"),
                ("Турбо", "Performance"),
            ];
            for (i, (lbl, prof)) in profiles.iter().enumerate() {
                let active = snap.power_profile.eq_ignore_ascii_case(prof);
                let bx = x + 14.0 + i as f32 * 96.0;
                self.push_btn(
                    ctx,
                    draw,
                    bx,
                    cy + 40.0,
                    88.0,
                    34.0,
                    lbl,
                    alpha,
                    active,
                    scale,
                    HitAction::Sys(SysCmd::SetPowerProfile((*prof).to_string())),
                );
            }
            let lim = snap.battery_limit_pct.unwrap_or(100);
            let lim_on = lim <= 82;
            let lim_lbl = format!("АКБ лимит: {lim}%");
            self.push_btn(
                ctx,
                draw,
                x + w - 266.0,
                cy + 40.0,
                126.0,
                34.0,
                &lim_lbl,
                alpha,
                lim_on,
                scale,
                HitAction::Sys(SysCmd::ToggleBatteryLimit80),
            );
            let kbd_lbl = format!("LED: {}", snap.kbd_led_level);
            self.push_btn(
                ctx,
                draw,
                x + w - 132.0,
                cy + 40.0,
                120.0,
                34.0,
                &kbd_lbl,
                alpha,
                snap.kbd_led_level != "Off",
                scale,
                HitAction::Sys(SysCmd::CycleKbdLed),
            );
        }
        cy += 104.0;

        // 5. Wi-Fi Section
        if visible(cy, 40.0) {
            let ssid_info = if !snap.wifi_enabled {
                "Wi-Fi выключен".to_string()
            } else if snap.wifi_ssid.is_empty() {
                "Wi-Fi: не подключён".to_string()
            } else {
                format!("Wi-Fi: {} ({}%)", snap.wifi_ssid, snap.wifi_signal)
            };
            draw.push_text_shadowed(ctx, &ssid_info, x + 4.0, cy + 22.0, FontWeight::Semibold, 13.0, scale, [0.96, 0.98, 1.0, 0.96 * alpha]);
            self.push_btn(
                ctx,
                draw,
                x + w - 166.0,
                cy + 2.0,
                104.0,
                28.0,
                "Скан Wi-Fi",
                alpha,
                false,
                scale,
                HitAction::Sys(SysCmd::RefreshAll { scan_wifi: true }),
            );
            self.draw_toggle(draw, x + w - 52.0, cy + 4.0, snap.wifi_enabled, alpha, HitAction::Sys(SysCmd::ToggleWifi));
        }
        cy += 38.0;

        if snap.wifi_networks.is_empty() {
            if visible(cy, 38.0) {
                let empty_msg = if snap.wifi_enabled { "Нет видимых сетей Wi-Fi (нажмите Скан)" } else { "Включите адаптер Wi-Fi для поиска сетей" };
                draw.push_text_shadowed(ctx, empty_msg, x + 8.0, cy + 20.0, FontWeight::Regular, 11.5, scale, [0.76, 0.80, 0.88, 0.80 * alpha]);
            }
            cy += 42.0;
        } else {
            for net in snap.wifi_networks.iter().take(6) {
                if visible(cy, 38.0) {
                    draw.push_rounded_rect_bordered(
                        x,
                        cy,
                        w,
                        36.0,
                        10.0,
                        [1.0, 1.0, 1.0, (if net.active { 0.14 } else { 0.05 }) * alpha],
                        [1.0, 1.0, 1.0, (if net.active { 0.36 } else { 0.14 }) * alpha],
                        1.0,
                    );
                    let row_lbl = if net.security.is_empty() {
                        format!("{}  ·  {}%", net.ssid, net.signal)
                    } else {
                        format!("{}  ·  {}%  ·  {}", net.ssid, net.signal, net.security)
                    };
                    draw.push_text_shadowed(
                        ctx,
                        &ctx.truncate_text(&row_lbl, w - 140.0, FontWeight::Regular, 12.0, scale),
                        x + 12.0,
                        cy + 22.5,
                        FontWeight::Regular,
                        12.0,
                        scale,
                        [0.95, 0.97, 1.0, 0.95 * alpha],
                    );
                    let btn_lbl = if net.active { "Подкл." } else { "Выбрать" };
                    self.push_btn(
                        ctx,
                        draw,
                        x + w - 110.0,
                        cy + 4.0,
                        100.0,
                        28.0,
                        btn_lbl,
                        alpha,
                        net.active,
                        scale,
                        HitAction::Sys(SysCmd::ConnectWifi(net.ssid.clone())),
                    );
                }
                cy += 42.0;
            }
        }
        cy += 8.0;

        // 6. Bluetooth Section
        if visible(cy, 40.0) {
            let bt_title = if snap.bt_powered { "Bluetooth устройства" } else { "Bluetooth выключен" };
            draw.push_text_shadowed(ctx, bt_title, x + 4.0, cy + 22.0, FontWeight::Semibold, 13.0, scale, [0.96, 0.98, 1.0, 0.96 * alpha]);
            self.draw_toggle(draw, x + w - 52.0, cy + 4.0, snap.bt_powered, alpha, HitAction::Sys(SysCmd::ToggleBluetooth));
        }
        cy += 38.0;

        if snap.bt_devices.is_empty() {
            if visible(cy, 38.0) {
                draw.push_text_shadowed(ctx, "Нет сопряжённых Bluetooth устройств", x + 8.0, cy + 20.0, FontWeight::Regular, 11.5, scale, [0.76, 0.80, 0.88, 0.80 * alpha]);
            }
        } else {
            for dev in snap.bt_devices.iter().take(5) {
                if visible(cy, 38.0) {
                    draw.push_rounded_rect_bordered(
                        x,
                        cy,
                        w,
                        36.0,
                        10.0,
                        [1.0, 1.0, 1.0, (if dev.connected { 0.14 } else { 0.05 }) * alpha],
                        [1.0, 1.0, 1.0, (if dev.connected { 0.36 } else { 0.14 }) * alpha],
                        1.0,
                    );
                    draw.push_text_shadowed(
                        ctx,
                        &ctx.truncate_text(&dev.name, w - 140.0, FontWeight::Regular, 12.0, scale),
                        x + 12.0,
                        cy + 22.5,
                        FontWeight::Regular,
                        12.0,
                        scale,
                        [0.95, 0.97, 1.0, 0.95 * alpha],
                    );
                    let lbl = if dev.connected { "Откл." } else { "Подкл." };
                    self.push_btn(
                        ctx,
                        draw,
                        x + w - 110.0,
                        cy + 4.0,
                        100.0,
                        28.0,
                        lbl,
                        alpha,
                        dev.connected,
                        scale,
                        HitAction::Sys(SysCmd::ToggleBluetoothDevice {
                            mac: dev.mac.clone(),
                            currently_connected: dev.connected,
                        }),
                    );
                }
                cy += 42.0;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_slider_row(
        &mut self,
        ctx: &mut RenderContext,
        draw: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        id: SliderId,
        label: &str,
        val: f32,
        min: f32,
        max: f32,
        val_txt: &str,
        alpha: f32,
        scale: f32,
    ) {
        draw.push_rounded_rect_bordered(x, y, w, 42.0, 11.0, [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], GLASS_FILL[3] * alpha], [1.0, 1.0, 1.0, 0.14 * alpha], 1.0);
        draw.push_text_shadowed(ctx, label, x + 12.0, y + 25.0, FontWeight::Semibold, 12.0, scale, [0.96, 0.97, 1.0, 0.94 * alpha]);

        let track_w = 190.0;
        let track_x = x + w - track_w - 74.0;
        let track_y = y + 18.0;
        let t = ((val - min) / (max - min).max(0.001)).clamp(0.0, 1.0);
        draw.push_rounded_rect(track_x, track_y, track_w, 6.0, 3.0, [1.0, 1.0, 1.0, 0.16 * alpha]);
        draw.push_rounded_rect(track_x, track_y, (track_w * t).max(6.0), 6.0, 3.0, [1.0, 1.0, 1.0, 0.62 * alpha]);
        draw.push_circle(track_x + track_w * t, track_y + 3.0, 7.0, [1.0, 1.0, 1.0, 0.96 * alpha]);

        let vm = ctx.measure_text(val_txt, FontWeight::Mono, 11.5, scale);
        draw.push_text_shadowed(ctx, val_txt, x + w - 12.0 - vm.width, y + 25.0, FontWeight::Mono, 11.5, scale, [0.88, 0.90, 0.95, 0.92 * alpha]);

        self.hitboxes.push(HitRect {
            x: track_x - 8.0,
            y,
            w: track_w + 16.0,
            h: 42.0,
            action: HitAction::SliderTrack(id, track_x, track_w, min, max),
        });
    }

    fn draw_toggle(&mut self, draw: &mut DrawList, x: f32, y: f32, on: bool, alpha: f32, action: HitAction) {
        let w = 44.0;
        let h = 24.0;
        draw.push_rounded_rect_bordered(
            x,
            y,
            w,
            h,
            12.0,
            [1.0, 1.0, 1.0, (if on { 0.34 } else { 0.10 }) * alpha],
            [1.0, 1.0, 1.0, (if on { 0.56 } else { 0.24 }) * alpha],
            1.0,
        );
        let kx = if on { x + w - 12.0 } else { x + 12.0 };
        draw.push_circle(kx, y + 12.0, 8.5, [1.0, 1.0, 1.0, 0.96 * alpha]);
        self.hitboxes.push(HitRect { x, y, w, h, action });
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
        action: HitAction,
    ) {
        let hov = self.is_hovered(x, y, w, h);
        let fill_a = if primary {
            if hov { 0.28 } else { 0.18 }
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
            (h * 0.35).min(10.0),
            [1.0, 1.0, 1.0, fill_a * alpha],
            [1.0, 1.0, 1.0, if primary { 0.42 } else { 0.22 } * alpha],
            1.0,
        );
        let tm = ctx.measure_text(label, FontWeight::Semibold, 11.5, scale);
        draw.push_text_shadowed(ctx, label, x + (w - tm.width) * 0.5, y + (h + tm.ascent) * 0.5 - 1.5, FontWeight::Semibold, 11.5, scale, [0.98, 0.99, 1.0, 0.96 * alpha]);
        self.hitboxes.push(HitRect { x, y, w, h, action });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_add_widget_modal(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y: f32, w: f32, h: f32, alpha: f32, scale: f32) {
        draw.push_rounded_rect(x, y, w, h, CARD_RADIUS, [0.0, 0.0, 0.0, 0.65 * alpha]);
        let mw = 520.0;
        let mh = 310.0;
        let mx = x + (w - mw) * 0.5;
        let my = y + (h - mh) * 0.5;
        draw.push_soft_shadow(mx + 2.0, my + 6.0, mw - 4.0, mh - 2.0, 18.0, 16.0, [0.0, 0.0, 0.0, 0.60 * alpha]);
        draw.push_rounded_rect_bordered(mx, my, mw, mh, 18.0, [0.12, 0.13, 0.15, 0.98 * alpha], [1.0, 1.0, 1.0, 0.32 * alpha], 1.2);
        draw.push_text_shadowed(ctx, "Создать свой CLI-виджет", mx + 20.0, my + 32.0, FontWeight::Semibold, 15.0, scale, [1.0, 1.0, 1.0, 0.98]);

        self.draw_input_box(ctx, draw, mx + 20.0, my + 52.0, mw - 40.0, "Название виджета:", &self.wd_name.clone(), "Например: Монитор дисков", self.wd_focus == AddWidgetFocus::Name, scale, HitAction::FocusWidgetField(AddWidgetFocus::Name));
        self.draw_input_box(ctx, draw, mx + 20.0, my + 114.0, mw - 40.0, "CLI команда (PTY):", &self.wd_command.clone(), "Например: watch -n 2 df -h", self.wd_focus == AddWidgetFocus::Command, scale, HitAction::FocusWidgetField(AddWidgetFocus::Command));

        let ry = my + 186.0;
        draw.push_text_shadowed(ctx, &format!("Шрифт SF Mono: {:.1} pt", self.wd_font_size), mx + 20.0, ry + 18.0, FontWeight::Semibold, 12.0, scale, [0.95, 0.96, 1.0, 0.92]);
        self.push_btn(ctx, draw, mx + 178.0, ry, 28.0, 26.0, "−", alpha, false, scale, HitAction::StepNewWidgetFont(-0.5));
        self.push_btn(ctx, draw, mx + 210.0, ry, 28.0, 26.0, "+", alpha, false, scale, HitAction::StepNewWidgetFont(0.5));

        draw.push_text_shadowed(ctx, &format!("Прозрачность: {:.2}", self.wd_alpha), mx + 270.0, ry + 18.0, FontWeight::Semibold, 12.0, scale, [0.95, 0.96, 1.0, 0.92]);
        self.push_btn(ctx, draw, mx + 412.0, ry, 28.0, 26.0, "−", alpha, false, scale, HitAction::StepNewWidgetAlpha(-0.02));
        self.push_btn(ctx, draw, mx + 444.0, ry, 28.0, 26.0, "+", alpha, false, scale, HitAction::StepNewWidgetAlpha(0.02));

        self.push_btn(ctx, draw, mx + mw - 230.0, my + mh - 50.0, 100.0, 32.0, "Отмена", alpha, false, scale, HitAction::CancelAddWidget);
        self.push_btn(ctx, draw, mx + mw - 120.0, my + mh - 50.0, 100.0, 32.0, "Добавить", alpha, true, scale, HitAction::SaveNewWidget);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_add_hotkey_modal(&mut self, ctx: &mut RenderContext, apps: &mut AppRegistry, draw: &mut DrawList, x: f32, y: f32, w: f32, h: f32, alpha: f32, scale: f32) {
        draw.push_rounded_rect(x, y, w, h, CARD_RADIUS, [0.0, 0.0, 0.0, 0.65 * alpha]);
        let mw = 580.0;
        let mh = 430.0;
        let mx = x + (w - mw) * 0.5;
        let my = y + (h - mh) * 0.5;
        draw.push_soft_shadow(mx + 2.0, my + 6.0, mw - 4.0, mh - 2.0, 18.0, 16.0, [0.0, 0.0, 0.0, 0.60 * alpha]);
        draw.push_rounded_rect_bordered(mx, my, mw, mh, 18.0, [0.12, 0.13, 0.15, 0.98 * alpha], [1.0, 1.0, 1.0, 0.32 * alpha], 1.2);
        draw.push_text_shadowed(ctx, "Новый горячий хоткей", mx + 20.0, my + 32.0, FontWeight::Semibold, 15.0, scale, [1.0, 1.0, 1.0, 0.98]);

        self.push_btn(ctx, draw, mx + 20.0, my + 48.0, 170.0, 28.0, "Приложение (.desktop)", alpha, self.hk_mode == AddHotkeyMode::Application, scale, HitAction::SetHotkeyMode(AddHotkeyMode::Application));
        self.push_btn(ctx, draw, mx + 198.0, my + 48.0, 170.0, 28.0, "Своя команда", alpha, self.hk_mode == AddHotkeyMode::Command, scale, HitAction::SetHotkeyMode(AddHotkeyMode::Command));

        let mut cur_y = my + 90.0;
        if self.hk_mode == AddHotkeyMode::Application {
            self.draw_input_box(ctx, draw, mx + 20.0, cur_y, mw - 40.0, "Фильтр программ:", &self.hk_app_query.clone(), "Введите название приложения...", self.hk_focus == AddHotkeyFocus::AppFilter, scale, HitAction::FocusHotkeyField(AddHotkeyFocus::AppFilter));
            cur_y += 60.0;
            for vis_i in 0..4 {
                let idx = self.hk_app_scroll + vis_i;
                if let Some(&app_i) = self.hk_app_matches.get(idx) {
                    let app_icon = apps.apps[app_i].icon_name.clone();
                    let app_name = apps.apps[app_i].name.clone();
                    let ry = cur_y + vis_i as f32 * 40.0;
                    let sel = idx == self.hk_app_selected;
                    draw.push_rounded_rect_bordered(mx + 20.0, ry, mw - 40.0, 36.0, 9.0, [1.0, 1.0, 1.0, if sel { 0.18 } else { 0.05 }], [1.0, 1.0, 1.0, if sel { 0.35 } else { 0.10 }], 1.0);
                    let target_px = (22.0 * scale).round() as u32;
                    if let Some(tex) = ctx.get_or_upload_icon(apps, &app_icon, &app_name, target_px) {
                        draw.push_icon(&tex, mx + 28.0, ry + 7.0, 22.0, 22.0, 1.0, 5.0);
                    }
                    let name = ctx.truncate_text(&app_name, mw - 90.0, FontWeight::Semibold, 12.5, scale);
                    draw.push_text_shadowed(ctx, &name, mx + 58.0, ry + 23.0, FontWeight::Semibold, 12.5, scale, [1.0, 1.0, 1.0, 0.96]);
                    self.hitboxes.push(HitRect { x: mx + 20.0, y: ry, w: mw - 40.0, h: 36.0, action: HitAction::SelectHotkeyApp(idx) });
                }
            }
            cur_y += 172.0;
        } else {
            self.draw_input_box(ctx, draw, mx + 20.0, cur_y, mw - 40.0, "Название:", &self.hk_label.clone(), "Например: Файловый менеджер", self.hk_focus == AddHotkeyFocus::Label, scale, HitAction::FocusHotkeyField(AddHotkeyFocus::Label));
            cur_y += 66.0;
            self.draw_input_box(ctx, draw, mx + 20.0, cur_y, mw - 40.0, "Команда:", &self.hk_command.clone(), "Например: thunar", self.hk_focus == AddHotkeyFocus::Command, scale, HitAction::FocusHotkeyField(AddHotkeyFocus::Command));
            cur_y += 80.0;
        }

        let bind_lbl = if self.hk_recording {
            if self.pending_mods_preview.is_empty() {
                "Нажмите клавишу... (Esc отмена)".to_string()
            } else {
                format!("{} + ...", self.pending_mods_preview)
            }
        } else if self.hk_binding.is_empty() {
            "Нажмите здесь, чтобы задать комбинацию".to_string()
        } else {
            format!("Комбинация: {}", pretty_combo(&self.hk_binding))
        };
        self.push_btn(ctx, draw, mx + 20.0, cur_y, mw - 40.0, 34.0, &bind_lbl, alpha, self.hk_recording, scale, HitAction::StartAddHotkeyRecord);

        self.push_btn(ctx, draw, mx + mw - 230.0, my + mh - 48.0, 100.0, 32.0, "Отмена", alpha, false, scale, HitAction::CancelAddHotkey);
        self.push_btn(ctx, draw, mx + mw - 120.0, my + mh - 48.0, 100.0, 32.0, "Сохранить", alpha, true, scale, HitAction::SaveNewHotkey);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_input_box(&mut self, ctx: &mut RenderContext, draw: &mut DrawList, x: f32, y: f32, w: f32, caption: &str, value: &str, placeholder: &str, focused: bool, scale: f32, action: HitAction) {
        draw.push_text_shadowed(ctx, caption, x, y + 12.0, FontWeight::Semibold, 11.5, scale, [0.85, 0.88, 0.94, 0.90]);
        let by = y + 18.0;
        draw.push_rounded_rect_bordered(x, by, w, 32.0, 9.0, [1.0, 1.0, 1.0, if focused { 0.12 } else { 0.06 }], [1.0, 1.0, 1.0, if focused { 0.45 } else { 0.18 }], 1.0);
        let txt = if value.is_empty() { placeholder } else { value };
        let col = if value.is_empty() { [0.72, 0.75, 0.82, 0.62] } else { [1.0, 1.0, 1.0, 0.96] };
        draw.push_text_shadowed(ctx, &ctx.truncate_text(txt, w - 20.0, FontWeight::Regular, 12.0, scale), x + 10.0, by + 20.0, FontWeight::Regular, 12.0, scale, col);
        self.hitboxes.push(HitRect { x, y: by, w, h: 32.0, action });
    }

    fn is_hovered(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.hovered_pos
            .is_some_and(|(px, py)| px >= x && px <= x + w && py >= y && py <= y + h)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_keycaps_right(
    ctx: &mut RenderContext,
    draw: &mut DrawList,
    binding: &str,
    recording: bool,
    pending_mods: &str,
    right_x: f32,
    y: f32,
    alpha: f32,
    scale: f32,
) -> f32 {
    if recording {
        let lbl = if pending_mods.is_empty() {
            "Press key...".to_string()
        } else {
            format!("{pending_mods} + ?")
        };
        let m = ctx.measure_text(&lbl, FontWeight::Semibold, 11.5, scale);
        let cw = m.width + 20.0;
        let cx = right_x - cw;
        draw.push_rounded_rect_bordered(cx, y, cw, 26.0, 7.0, [1.0, 1.0, 1.0, 0.24 * alpha], [1.0, 1.0, 1.0, 0.56 * alpha], 1.1);
        draw.push_text_shadowed(ctx, &lbl, cx + 10.0, y + 17.5, FontWeight::Semibold, 11.5, scale, [1.0, 1.0, 1.0, alpha]);
        return cx;
    }

    let tokens = parse_combo_tokens(binding);
    let mut rx = right_x;
    for tok in tokens.iter().rev() {
        let m = ctx.measure_text(tok, FontWeight::Mono, 11.0, scale);
        let cw = (m.width + 16.0).max(26.0);
        rx -= cw;
        draw.push_rounded_rect_bordered(rx, y, cw, 25.0, 6.0, [1.0, 1.0, 1.0, 0.12 * alpha], [1.0, 1.0, 1.0, 0.26 * alpha], 1.0);
        draw.push_text_shadowed(ctx, tok, rx + (cw - m.width) * 0.5, y + 17.0, FontWeight::Mono, 11.0, scale, [0.98, 0.99, 1.0, 0.96 * alpha]);
        rx -= 5.0;
    }
    rx + 5.0
}

fn read_self_memory_mb() -> (f32, f32) {
    let Ok(raw) = fs::read_to_string("/proc/self/smaps_rollup") else {
        return (0.0, 0.0);
    };
    let mut pss_kb = 0.0f32;
    let mut rss_kb = 0.0f32;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Pss:") {
            pss_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        } else if let Some(rest) = line.strip_prefix("Rss:") {
            rss_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        }
    }
    (pss_kb / 1024.0, rss_kb / 1024.0)
}

fn clean_exec_for_command(app: &DesktopApp) -> String {
    let parts: Vec<&str> = app
        .exec
        .split_whitespace()
        .filter(|t| !matches!(*t, "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%i" | "%c" | "%k" | "%v" | "%m"))
        .collect();
    if app.terminal {
        format!("kitty {}", parts.join(" "))
    } else {
        parts.join(" ")
    }
}

fn find_app_for_command<'a>(apps: &'a AppRegistry, cmd: &str) -> Option<&'a DesktopApp> {
    let bin = cmd.split_whitespace().next()?.rsplit('/').next()?;
    apps.find_by_app_id(bin)
}

fn unique_slug(label: &str) -> String {
    let mut s = String::new();
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
        } else if (ch == ' ' || ch == '-' || ch == '_') && !s.ends_with('_') && !s.is_empty() {
            s.push('_');
        }
    }
    while s.ends_with('_') {
        s.pop();
    }
    if s.is_empty() {
        "app".to_string()
    } else {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 10_000)
            .unwrap_or(0);
        format!("{s}_{ts}")
    }
}

fn parse_combo_tokens(binding: &str) -> Vec<String> {
    let first = binding.split('|').next().unwrap_or(binding).trim();
    if first.is_empty() {
        return vec!["Unset".to_string()];
    }
    first
        .split_whitespace()
        .map(|tok| match tok {
            "<super>" => "Super".to_string(),
            "<ctrl>" => "Ctrl".to_string(),
            "<alt>" => "Alt".to_string(),
            "<shift>" => "Shift".to_string(),
            other => other
                .strip_prefix("KEY_")
                .map(|k| match k {
                    "COMMA" => ",".to_string(),
                    "DOT" => ".".to_string(),
                    "SLASH" => "/".to_string(),
                    "MINUS" => "-".to_string(),
                    "EQUAL" => "=".to_string(),
                    "SPACE" => "Space".to_string(),
                    "ENTER" => "Enter".to_string(),
                    "BACKSPACE" => "Bksp".to_string(),
                    "TAB" => "Tab".to_string(),
                    "LEFT" => "Left".to_string(),
                    "RIGHT" => "Right".to_string(),
                    "UP" => "Up".to_string(),
                    "DOWN" => "Down".to_string(),
                    s => s.to_string(),
                })
                .unwrap_or_else(|| other.to_string()),
        })
        .collect()
}

fn pretty_combo(binding: &str) -> String {
    parse_combo_tokens(binding).join(" + ")
}

fn format_mods_preview(m: Modifiers) -> String {
    let mut parts = Vec::new();
    if m.logo {
        parts.push("Super");
    }
    if m.ctrl {
        parts.push("Ctrl");
    }
    if m.alt {
        parts.push("Alt");
    }
    if m.shift {
        parts.push("Shift");
    }
    parts.join(" + ")
}

fn format_wayfire_binding(m: Modifiers, key: &str) -> String {
    let mut parts = Vec::new();
    if m.logo {
        parts.push("<super>");
    }
    if m.ctrl {
        parts.push("<ctrl>");
    }
    if m.alt {
        parts.push("<alt>");
    }
    if m.shift {
        parts.push("<shift>");
    }
    parts.push(key);
    parts.join(" ")
}

fn is_modifier_raw_code(raw_code: u32) -> bool {
    matches!(raw_code, 29 | 42 | 54 | 56 | 58 | 97 | 100 | 125 | 126)
}

fn raw_or_keysym_to_wayfire_key(raw_code: u32, keysym: Keysym) -> Option<String> {
    let from_raw = match raw_code {
        1 => Some("KEY_ESC"),
        2 => Some("KEY_1"),
        3 => Some("KEY_2"),
        4 => Some("KEY_3"),
        5 => Some("KEY_4"),
        6 => Some("KEY_5"),
        7 => Some("KEY_6"),
        8 => Some("KEY_7"),
        9 => Some("KEY_8"),
        10 => Some("KEY_9"),
        11 => Some("KEY_0"),
        12 => Some("KEY_MINUS"),
        13 => Some("KEY_EQUAL"),
        14 => Some("KEY_BACKSPACE"),
        15 => Some("KEY_TAB"),
        16 => Some("KEY_Q"),
        17 => Some("KEY_W"),
        18 => Some("KEY_E"),
        19 => Some("KEY_R"),
        20 => Some("KEY_T"),
        21 => Some("KEY_Y"),
        22 => Some("KEY_U"),
        23 => Some("KEY_I"),
        24 => Some("KEY_O"),
        25 => Some("KEY_P"),
        26 => Some("KEY_LEFTBRACE"),
        27 => Some("KEY_RIGHTBRACE"),
        28 => Some("KEY_ENTER"),
        30 => Some("KEY_A"),
        31 => Some("KEY_S"),
        32 => Some("KEY_D"),
        33 => Some("KEY_F"),
        34 => Some("KEY_G"),
        35 => Some("KEY_H"),
        36 => Some("KEY_J"),
        37 => Some("KEY_K"),
        38 => Some("KEY_L"),
        39 => Some("KEY_SEMICOLON"),
        40 => Some("KEY_APOSTROPHE"),
        41 => Some("KEY_GRAVE"),
        43 => Some("KEY_BACKSLASH"),
        44 => Some("KEY_Z"),
        45 => Some("KEY_X"),
        46 => Some("KEY_C"),
        47 => Some("KEY_V"),
        48 => Some("KEY_B"),
        49 => Some("KEY_N"),
        50 => Some("KEY_M"),
        51 => Some("KEY_COMMA"),
        52 => Some("KEY_DOT"),
        53 => Some("KEY_SLASH"),
        57 => Some("KEY_SPACE"),
        59 => Some("KEY_F1"),
        60 => Some("KEY_F2"),
        61 => Some("KEY_F3"),
        62 => Some("KEY_F4"),
        63 => Some("KEY_F5"),
        64 => Some("KEY_F6"),
        65 => Some("KEY_F7"),
        66 => Some("KEY_F8"),
        67 => Some("KEY_F9"),
        68 => Some("KEY_F10"),
        87 => Some("KEY_F11"),
        88 => Some("KEY_F12"),
        102 => Some("KEY_HOME"),
        103 => Some("KEY_UP"),
        104 => Some("KEY_PAGEUP"),
        105 => Some("KEY_LEFT"),
        106 => Some("KEY_RIGHT"),
        107 => Some("KEY_END"),
        108 => Some("KEY_DOWN"),
        109 => Some("KEY_PAGEDOWN"),
        110 => Some("KEY_INSERT"),
        111 => Some("KEY_DELETE"),
        _ => None,
    };
    if let Some(k) = from_raw {
        return Some(k.to_string());
    }
    match keysym {
        Keysym::space => Some("KEY_SPACE".to_string()),
        Keysym::Return => Some("KEY_ENTER".to_string()),
        Keysym::comma => Some("KEY_COMMA".to_string()),
        Keysym::period => Some("KEY_DOT".to_string()),
        _ => None,
    }
}

fn run_update_input(args: &[&str]) {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(4) {
            candidates.push(anc.join("update-input.sh"));
        }
    }
    candidates.push(crate::config::home_dir().join("wayfire-glass-shell/update-input.sh"));
    let script = candidates
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("update-input.sh"));
    let _ = std::process::Command::new(script).args(args).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn ini_editor_preserves_comments_and_updates_sections() {
        let dir = env::temp_dir().join(format!("glass-shell-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let ini_path = dir.join("wayfire.ini");
        fs::write(
            &ini_path,
            "# header comment\n[command]\n# launcher note\nbinding_launcher = <alt> KEY_SPACE\ncommand_launcher = wayfire-glass-shell --toggle-launcher\n\n[core]\nvwidth = 4\n",
        )
        .unwrap();

        let mut ini = IniEditor::load(&ini_path);
        ini.set("command", "binding_test_app", "<super> KEY_T");
        ini.set("command", "command_test_app", "firefox");
        ini.set("command", "binding_launcher", "<super> KEY_D");
        ini.save(&ini_path).unwrap();

        let saved = fs::read_to_string(&ini_path).unwrap();
        assert!(saved.contains("# header comment"));
        assert!(saved.contains("# launcher note"));

        let reloaded = IniEditor::load(&ini_path);
        assert_eq!(reloaded.get("command", "binding_launcher").as_deref(), Some("<super> KEY_D"));
        assert_eq!(reloaded.get("command", "binding_test_app").as_deref(), Some("<super> KEY_T"));
        assert_eq!(reloaded.get("core", "vwidth").as_deref(), Some("4"));

        let mut remover = reloaded;
        remover.remove("command", "binding_test_app");
        remover.remove("command", "command_test_app");
        remover.save(&ini_path).unwrap();
        let cleaned = IniEditor::load(&ini_path);
        assert_eq!(cleaned.get("command", "binding_test_app"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_recorder_handles_cyrillic_layout_via_evdev_raw_code() {
        let mut mods = Modifiers::default();
        mods.logo = true;
        mods.alt = true;
        let cyrillic_a = Keysym::from(0x06c6);
        let key = raw_or_keysym_to_wayfire_key(30, cyrillic_a).unwrap();
        assert_eq!(key, "KEY_A");
        assert_eq!(format_wayfire_binding(mods, &key), "<super> <alt> KEY_A");
    }

    #[test]
    fn shell_config_toml_roundtrip() {
        let mut cfg = GlassShellConfig::default();
        cfg.system_hotkeys
            .insert("command:binding_launcher".to_string(), "<alt> KEY_SPACE".to_string());
        cfg.custom_hotkeys.push(CustomHotkeyConfig {
            id: "firefox".to_string(),
            label: "Firefox".to_string(),
            command: "firefox".to_string(),
            icon_name: "firefox".to_string(),
            binding: "<super> KEY_B".to_string(),
        });
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let parsed: GlassShellConfig = toml::from_str(&raw).unwrap();
        assert_eq!(
            parsed.system_hotkeys.get("command:binding_launcher").map(String::as_str),
            Some("<alt> KEY_SPACE")
        );
        assert_eq!(parsed.custom_hotkeys.len(), 1);
        assert_eq!(parsed.custom_hotkeys[0].binding, "<super> KEY_B");
    }
}
