mod anim;
mod apps;
mod config;
mod ipc;
mod modules;
mod render;
mod settings;
mod tray;
mod wallpaper;
mod wayland;
mod widgets;

use std::cell::{Cell, RefCell};
use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use chrono::{Local, Timelike};
use smithay_client_toolkit::reexports::calloop::channel::Event as ChannelEvent;
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};

use crate::anim::FrameClock;
use crate::apps::AppRegistry;
use crate::config::{save_shell_config, GlassShellConfig};
use crate::ipc::WayfireIpc;
use crate::modules::dock::{Dock, DockAction};
use crate::modules::launcher::{Launcher, LauncherAction};
use crate::modules::menubar::{MenuAction, MenuBar};
use crate::render::{DrawList, RenderContext};
use crate::settings::{SettingsAction, SettingsWindow, SettingsWorkerEvent};
use crate::tray::{TrayClient, TrayEvent, TrayMenuPopup};
use crate::wallpaper::{
    collect_image_files, expand_folder_path, WallpaperAction, WallpaperApplier, WallpaperPicker,
    WallpaperWorkerEvent,
};
use crate::wayland::{ShellInputEvent, SurfaceRole, WaylandAppState};
use crate::widgets::{WidgetAction, WidgetEngine};

const SIGUSR1_NUM: i32 = 10;
const SIGINT_NUM: i32 = 2;
const SIGTERM_NUM: i32 = 15;

static SIGUSR1_WRITE_FD: AtomicI32 = AtomicI32::new(-1);
static SIGTERM_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
    fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
}

extern "C" fn handle_sigusr1(_: i32) {
    let fd = SIGUSR1_WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = [1u8; 1];
        // POSIX async-signal-safe pipe write
        unsafe {
            let _ = write(fd, byte.as_ptr().cast(), 1);
        }
    }
}

extern "C" fn handle_sigterm(_: i32) {
    let fd = SIGTERM_WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = [1u8; 1];
        unsafe {
            let _ = write(fd, byte.as_ptr().cast(), 1);
        }
    }
}

fn control_socket_path() -> Option<PathBuf> {
    let runtime = env::var("XDG_RUNTIME_DIR").ok().filter(|s| !s.is_empty())?;
    let display = env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".to_string());
    Some(PathBuf::from(runtime).join(format!("wayfire-glass-shell-{display}.ctl")))
}

fn send_control_command(cmd: &[u8]) -> Result<(), String> {
    if let Some(path) = control_socket_path() {
        if let Ok(mut stream) = UnixStream::connect(&path) {
            let _ = stream.write_all(cmd);
            return Ok(());
        }
    }
    if let Ok(runtime) = env::var("XDG_RUNTIME_DIR") {
        if let Ok(entries) = fs::read_dir(&runtime) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("wayfire-glass-shell-") && name.ends_with(".ctl") {
                    if let Ok(mut stream) = UnixStream::connect(entry.path()) {
                        let _ = stream.write_all(cmd);
                        return Ok(());
                    }
                }
            }
        }
    }
    Err("No running wayfire-glass-shell control socket found".to_string())
}

fn prefer_igpu_vulkan_icd() {
    if env::var_os("VK_ICD_FILENAMES").is_some() || env::var_os("VK_DRIVER_FILES").is_some() {
        return;
    }
    let icd_dir = PathBuf::from("/usr/share/vulkan/icd.d");
    let has_nvidia = icd_dir.join("nvidia_icd.json").exists();
    if !has_nvidia {
        return;
    }
    let mut igpu_icds = Vec::new();
    for name in ["radeon_icd.json", "intel_icd.json", "intel_hasvk_icd.json"] {
        let p = icd_dir.join(name);
        if p.exists() {
            igpu_icds.push(p.to_string_lossy().into_owned());
        }
    }
    if !igpu_icds.is_empty() {
        let joined = igpu_icds.join(":");
        env::set_var("VK_ICD_FILENAMES", &joined);
        env::set_var("VK_DRIVER_FILES", &joined);
    }
}

fn duration_until_next_minute() -> Duration {
    let now = Local::now();
    let secs_left = 60u64.saturating_sub(now.second() as u64).max(1);
    Duration::from_secs(secs_left) + Duration::from_millis(25)
}

fn setup_signal_wakeup<D: 'static, F: FnMut(&mut D) + 'static>(
    handle: &smithay_client_toolkit::reexports::calloop::LoopHandle<'static, D>,
    sig_num: i32,
    fd_slot: &AtomicI32,
    handler: extern "C" fn(i32),
    mut on_signal: F,
) -> Option<UnixStream> {
    let (rx, tx) = UnixStream::pair().ok()?;
    let _ = rx.set_nonblocking(true);
    let _ = tx.set_nonblocking(true);
    fd_slot.store(tx.as_raw_fd(), Ordering::SeqCst);
    unsafe {
        let _ = signal(sig_num, handler as usize);
    }

    let source = Generic::new(rx, Interest::READ, Mode::Level);
    let mut drain_buf = [0u8; 64];
    let _ = handle.insert_source(source, move |readiness, file, data| {
        if readiness.readable {
            let mut fired = false;
            loop {
                match (&**file).read(&mut drain_buf) {
                    Ok(0) => break,
                    Ok(_) => fired = true,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if fired {
                on_signal(data);
            }
        }
        Ok(PostAction::Continue)
    });

    Some(tx)
}

fn main() {
    if env::args().any(|a| a == "--toggle-launcher" || a == "--launcher") {
        match send_control_command(b"launcher\n") {
            Ok(()) => return,
            Err(err) => {
                eprintln!("wayfire-glass-shell: {err}");
                std::process::exit(1);
            }
        }
    }
    if env::args().any(|a| a == "--settings" || a == "--toggle-settings") {
        match send_control_command(b"settings\n") {
            Ok(()) => return,
            Err(err) => {
                eprintln!("wayfire-glass-shell: {err}");
                std::process::exit(1);
            }
        }
    }
    if env::args().any(|a| a == "--toggle-wallpapers" || a == "--wallpapers") {
        match send_control_command(b"wallpapers\n") {
            Ok(()) => return,
            Err(err) => {
                eprintln!("wayfire-glass-shell: {err}");
                std::process::exit(1);
            }
        }
    }

    let mut event_loop: EventLoop<WaylandAppState> =
        EventLoop::try_new().expect("Failed to create calloop EventLoop");
    let handle = event_loop.handle();

    prefer_igpu_vulkan_icd();
    let mut wayland = WaylandAppState::connect(handle.clone());
    let mut apps = AppRegistry::load();
    let mut ipc = WayfireIpc::new();
    let mut renderer = RenderContext::new(wayland.raw_display_handle());
    // Once wgpu has chosen the iGPU adapter, clear global VK env overrides so games launch cleanly on NVIDIA
    env::remove_var("VK_ICD_FILENAMES");
    env::remove_var("VK_DRIVER_FILES");
    let (mut tray_client, tray_rx) = TrayClient::start();

    let mut menubar = MenuBar::new();
    let mut dock = Dock::new(&apps);
    let mut launcher = Launcher::new();
    let mut tray_menu = TrayMenuPopup::new();
    let mut settings_win = SettingsWindow::new();
    let mut shell_cfg = settings_win.config.clone();

    let mut wallpaper_applier = WallpaperApplier::new();
    let mut wallpaper_picker = WallpaperPicker::new(&shell_cfg.wallpaper.folder);
    let mut widget_engine = WidgetEngine::new(shell_cfg.appearance.menubar_height);

    wallpaper_applier.restore_or_default(&shell_cfg.wallpaper);
    menubar.sync_wayfire_state(&ipc.state, &apps);
    dock.sync_windows(&ipc.state, &apps);
    apply_runtime_settings(
        &shell_cfg,
        &mut menubar,
        &mut dock,
        &mut launcher,
        &mut settings_win,
        &mut wallpaper_picker,
        &mut widget_engine,
        &mut wayland,
        &mut ipc,
    );
    dock.snap_hide_to_target();

    // Create initial Wayland Layer-Shell surfaces (MenuBar + Dock + enabled Desktop Widgets)
    menubar.create_surface(&mut wayland);
    menubar.set_bar_height(shell_cfg.appearance.menubar_height, &mut wayland, &mut ipc);
    dock.create_surface(&mut wayland);
    widget_engine.sync_configs(&shell_cfg.widgets, &mut wayland, &mut renderer, &mut ipc, &handle);

    // IPC async event watcher (0% CPU when idle via epoll)
    let ipc_wakeup = Rc::new(Cell::new(false));
    let ipc_wakeup_cb = Rc::clone(&ipc_wakeup);
    let _ipc_token = ipc
        .attach_watch_source(&handle, move |_wl| {
            ipc_wakeup_cb.set(true);
        })
        .ok();

    // Minute-aligned clock + battery refresh timer (fires once every 60s)
    let clock_wakeup = Rc::new(Cell::new(false));
    let clock_wakeup_cb = Rc::clone(&clock_wakeup);
    let _clock_token = handle
        .insert_source(
            Timer::from_duration(duration_until_next_minute()),
            move |_, _, _wl| {
                clock_wakeup_cb.set(true);
                TimeoutAction::ToDuration(duration_until_next_minute())
            },
        )
        .ok();

    // SIGUSR1 + Unix control socket launcher/settings/wallpapers toggle
    let launcher_wakeup = Rc::new(Cell::new(false));
    let settings_wakeup = Rc::new(Cell::new(false));
    let wallpapers_wakeup = Rc::new(Cell::new(false));
    let sigusr1_cb = Rc::clone(&launcher_wakeup);
    let _sigusr1_tx = setup_signal_wakeup(
        &handle,
        SIGUSR1_NUM,
        &SIGUSR1_WRITE_FD,
        handle_sigusr1,
        move |_wl| sigusr1_cb.set(true),
    );

    // Tray D-Bus channel (zero polling via calloop::channel)
    let tray_events: Rc<RefCell<Vec<TrayEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let tray_events_cb = Rc::clone(&tray_events);
    let _tray_token = handle
        .insert_source(tray_rx, move |ev, _, _wl| {
            if let ChannelEvent::Msg(msg) = ev {
                tray_events_cb.borrow_mut().push(msg);
            }
        })
        .ok();

    let wall_worker_events: Rc<RefCell<Vec<WallpaperWorkerEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let wall_worker_cb = Rc::clone(&wall_worker_events);
    let _wall_worker_tok = wallpaper_picker.take_event_rx().and_then(|rx| {
        handle
            .insert_source(rx, move |ev, _, _wl| {
                if let ChannelEvent::Msg(msg) = ev {
                    wall_worker_cb.borrow_mut().push(msg);
                }
            })
            .ok()
    });

    let settings_worker_events: Rc<RefCell<Vec<SettingsWorkerEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let settings_worker_cb = Rc::clone(&settings_worker_events);
    let _settings_worker_tok = settings_win.take_worker_rx().and_then(|rx| {
        handle
            .insert_source(rx, move |ev, _, _wl| {
                if let ChannelEvent::Msg(msg) = ev {
                    settings_worker_cb.borrow_mut().push(msg);
                }
            })
            .ok()
    });

    let wall_rotate_wakeup = Rc::new(Cell::new(false));
    let mut wall_rotate_token: Option<RegistrationToken> =
        arm_wallpaper_timer(&handle, shell_cfg.wallpaper.auto_rotate_minutes, &wall_rotate_wakeup);

    let sigterm_cb = Rc::new(Cell::new(false));
    let sigterm_cb_inner = Rc::clone(&sigterm_cb);
    let _sigterm_tx = setup_signal_wakeup(
        &handle,
        SIGTERM_NUM,
        &SIGTERM_WRITE_FD,
        handle_sigterm,
        move |_wl| sigterm_cb_inner.set(true),
    );
    let sigint_cb_inner = Rc::clone(&sigterm_cb);
    let _sigint_tx = setup_signal_wakeup(
        &handle,
        SIGINT_NUM,
        &SIGTERM_WRITE_FD,
        handle_sigterm,
        move |_wl| sigint_cb_inner.set(true),
    );

    let ctl_path = control_socket_path();
    let _ctl_token = ctl_path.as_ref().and_then(|path| {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        let listener = UnixListener::bind(path).ok()?;
        let _ = listener.set_nonblocking(true);
        let ctl_launcher = Rc::clone(&launcher_wakeup);
        let ctl_settings = Rc::clone(&settings_wakeup);
        let ctl_wallpapers = Rc::clone(&wallpapers_wakeup);
        handle
            .insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                move |readiness, listener, _wl| {
                    if readiness.readable {
                        while let Ok((mut stream, _)) = (&**listener).accept() {
                            let mut buf = [0u8; 64];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            let cmd = String::from_utf8_lossy(&buf[..n]);
                            if cmd.contains("settings") {
                                ctl_settings.set(true);
                            } else if cmd.contains("wallpapers") {
                                ctl_wallpapers.set(true);
                            } else {
                                ctl_launcher.set(true);
                            }
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .ok()
    });

    let mut frame_clock = FrameClock::new();
    let mut draw_list = DrawList::new();
    let mut was_animating = false;

    loop {
        if wayland.exit || sigterm_cb.get() {
            break;
        }

        // Wait purely event-driven on epoll when no spring animation is active -> 0% CPU idle
        event_loop
            .dispatch(None, &mut wayland)
            .expect("Wayland/calloop dispatch error");

        if wayland.exit || sigterm_cb.get() {
            break;
        }

        // 1. Drain Wayland & input events
        let events: Vec<ShellInputEvent> = wayland.pending_events.drain(..).collect();
        let mut menubar_frame_ready = false;
        let mut dock_frame_ready = false;
        let mut launcher_frame_ready = false;
        let mut settings_frame_ready = false;
        let mut wallpaper_frame_ready = false;

        for ev in events {
            match ev {
                ShellInputEvent::Configured {
                    role,
                    width,
                    height,
                    scale,
                } => {
                    if let Some(s) = wayland.surface(role) {
                        unsafe {
                            renderer.configure_surface(
                                role,
                                s.raw_window_handle(),
                                width,
                                height,
                                scale,
                            );
                        }
                    }
                    match role {
                        SurfaceRole::MenuBar => menubar.on_configured(width, height, scale, &mut ipc),
                        SurfaceRole::Dock => {
                            dock.on_configured(width, height, scale);
                            dock.sync_regions(&wayland, &mut ipc);
                        }
                        SurfaceRole::Launcher => launcher.on_configured(width, height, scale, &mut ipc),
                        SurfaceRole::TrayMenu => tray_menu.on_configured(width, height, scale, &mut ipc),
                        SurfaceRole::Settings => settings_win.on_configured(width, height, scale, &mut ipc),
                        SurfaceRole::Wallpaper => wallpaper_picker.on_configured(width, height, scale, &mut ipc),
                        SurfaceRole::Widget(id) => widget_engine.on_configured(id, width, height, scale, &renderer, &mut ipc),
                    }
                }
                ShellInputEvent::ScaleChanged { role, scale } => {
                    if let Some((handle, w, h)) = wayland
                        .surface(role)
                        .map(|s| (s.raw_window_handle(), s.width, s.height))
                    {
                        unsafe {
                            renderer.configure_surface(role, handle, w, h, scale);
                        }
                        match role {
                            SurfaceRole::MenuBar => menubar.on_configured(w, h, scale, &mut ipc),
                            SurfaceRole::Dock => {
                                dock.on_configured(w, h, scale);
                                dock.sync_regions(&wayland, &mut ipc);
                            }
                            SurfaceRole::Launcher => launcher.on_configured(w, h, scale, &mut ipc),
                            SurfaceRole::TrayMenu => tray_menu.on_configured(w, h, scale, &mut ipc),
                            SurfaceRole::Settings => settings_win.on_configured(w, h, scale, &mut ipc),
                            SurfaceRole::Wallpaper => wallpaper_picker.on_configured(w, h, scale, &mut ipc),
                            SurfaceRole::Widget(id) => widget_engine.on_configured(id, w, h, scale, &renderer, &mut ipc),
                        }
                    }
                }
                ShellInputEvent::Frame { role } => match role {
                    SurfaceRole::MenuBar => menubar_frame_ready = true,
                    SurfaceRole::Dock => dock_frame_ready = true,
                    SurfaceRole::Launcher => launcher_frame_ready = true,
                    SurfaceRole::Settings => settings_frame_ready = true,
                    SurfaceRole::Wallpaper => wallpaper_frame_ready = true,
                    SurfaceRole::TrayMenu => {}
                    SurfaceRole::Widget(id) => widget_engine.on_frame(id),
                },
                ShellInputEvent::PointerEnter { role, x, y }
                | ShellInputEvent::PointerMotion { role, x, y } => match role {
                    SurfaceRole::MenuBar => menubar.on_pointer_motion(x, y),
                    SurfaceRole::Dock => dock.on_pointer_motion(x, y),
                    SurfaceRole::Launcher => launcher.on_pointer_motion(x, y),
                    SurfaceRole::TrayMenu => tray_menu.on_pointer_motion(x, y),
                    SurfaceRole::Wallpaper => wallpaper_picker.on_pointer_motion(x, y),
                    SurfaceRole::Widget(id) => widget_engine.on_pointer_motion(id, x, y, &mut wayland, &renderer, &mut ipc),
                    SurfaceRole::Settings => {
                        if let Some(action) = settings_win.on_pointer_motion(x, y) {
                            handle_settings_action(
                                action,
                                &mut shell_cfg,
                                &mut settings_win,
                                &mut wallpaper_picker,
                                &mut widget_engine,
                                &mut menubar,
                                &mut dock,
                                &mut launcher,
                                &mut wayland,
                                &mut renderer,
                                &mut ipc,
                                &handle,
                                &mut wall_rotate_token,
                                &wall_rotate_wakeup,
                            );
                        }
                    }
                },
                ShellInputEvent::PointerLeave { role } => match role {
                    SurfaceRole::MenuBar => menubar.on_pointer_leave(),
                    SurfaceRole::Dock => dock.on_pointer_leave(),
                    SurfaceRole::Launcher => launcher.on_pointer_leave(),
                    SurfaceRole::TrayMenu => tray_menu.on_pointer_leave(),
                    SurfaceRole::Settings => settings_win.on_pointer_leave(),
                    SurfaceRole::Wallpaper => wallpaper_picker.on_pointer_leave(),
                    SurfaceRole::Widget(id) => widget_engine.on_pointer_leave(id),
                },
                ShellInputEvent::PointerButton {
                    role,
                    x,
                    y,
                    button,
                    pressed,
                } => match role {
                    SurfaceRole::MenuBar => {
                        if pressed && tray_menu.open {
                            tray_menu.close(&mut wayland, &mut renderer);
                        }
                        if let Some(action) = menubar.on_pointer_button(x, y, button, pressed) {
                            match action {
                                MenuAction::ToggleLauncher => {
                                    settings_win.close(&mut wayland, &mut renderer);
                                    wallpaper_picker.close(&mut wayland, &mut renderer);
                                    launcher.toggle(&mut wayland, &mut renderer, &apps);
                                }
                                MenuAction::ToggleSettings => {
                                    launcher.close(&mut wayland, &mut renderer);
                                    wallpaper_picker.close(&mut wayland, &mut renderer);
                                    settings_win.toggle(&mut wayland, &mut renderer, &apps);
                                }
                                MenuAction::ExitWidgetEditMode => {
                                    widget_engine.set_edit_mode(false, &mut wayland);
                                    menubar.widget_edit_mode = false;
                                    menubar.dirty = true;
                                }
                                MenuAction::SwitchWorkspace(wx, wy) => {
                                    ipc.switch_workspace(wx, wy);
                                }
                                MenuAction::ToggleExpo => {
                                    ipc.toggle_expo();
                                }
                                MenuAction::ToggleGlass => {
                                    let next = !ipc.state.liquid_glass_enabled;
                                    ipc.set_glass_enabled(next);
                                    menubar.dirty = true;
                                }
                                MenuAction::TrayActivate { key, x, y } => {
                                    tray_client.activate(&key, x, y);
                                }
                                MenuAction::TraySecondaryActivate { key, x, y } => {
                                    tray_client.secondary_activate(&key, x, y);
                                }
                                MenuAction::TrayContextMenu {
                                    key,
                                    anchor_right_px,
                                    x,
                                    y,
                                } => {
                                    tray_client.open_menu_or_context(&key, anchor_right_px, x, y);
                                }
                            }
                        }
                    }
                    SurfaceRole::Dock => {
                        if pressed && tray_menu.open {
                            tray_menu.close(&mut wayland, &mut renderer);
                        }
                        if let Some(action) = dock.on_pointer_button(x, y, button, pressed) {
                            match action {
                                DockAction::FocusWindow(id) => ipc.focus_view(id),
                                DockAction::RestoreAndFocusWindow(id) => {
                                    ipc.set_minimized(id, false);
                                    ipc.focus_view(id);
                                }
                                DockAction::MinimizeWindow(id) => ipc.set_minimized(id, true),
                                DockAction::LaunchApp(app) => AppRegistry::launch_app(&app),
                                DockAction::ToggleLauncher => {
                                    settings_win.close(&mut wayland, &mut renderer);
                                    wallpaper_picker.close(&mut wayland, &mut renderer);
                                    launcher.toggle(&mut wayland, &mut renderer, &apps);
                                }
                                DockAction::OpenSettings => {
                                    launcher.close(&mut wayland, &mut renderer);
                                    wallpaper_picker.close(&mut wayland, &mut renderer);
                                    if !settings_win.open {
                                        settings_win.toggle(&mut wayland, &mut renderer, &apps);
                                    }
                                }
                            }
                        }
                    }
                    SurfaceRole::Launcher => {
                        if let Some(action) =
                            launcher.on_pointer_button(x, y, button, pressed, &apps)
                        {
                            match action {
                                LauncherAction::LaunchAndClose(app) => {
                                    AppRegistry::launch_app(&app);
                                    launcher.close(&mut wayland, &mut renderer);
                                }
                                LauncherAction::Close => {
                                    launcher.close(&mut wayland, &mut renderer);
                                }
                            }
                        }
                    }
                    SurfaceRole::TrayMenu => {
                        if pressed {
                            if button == 0x110 {
                                if let Some(item_id) =
                                    tray_menu.on_pointer_button(x, y, button, pressed)
                                {
                                    let bus = tray_menu.bus_name.clone();
                                    let path = tray_menu.menu_path.clone();
                                    tray_client.click_menu_item(&bus, &path, item_id);
                                    tray_menu.close(&mut wayland, &mut renderer);
                                }
                            } else if button == 0x111 {
                                tray_menu.close(&mut wayland, &mut renderer);
                            }
                        }
                    }
                    SurfaceRole::Settings => {
                        if let Some(action) =
                            settings_win.on_pointer_button(x, y, button, pressed, &apps)
                        {
                            handle_settings_action(
                                action,
                                &mut shell_cfg,
                                &mut settings_win,
                                &mut wallpaper_picker,
                                &mut widget_engine,
                                &mut menubar,
                                &mut dock,
                                &mut launcher,
                                &mut wayland,
                                &mut renderer,
                                &mut ipc,
                                &handle,
                                &mut wall_rotate_token,
                                &wall_rotate_wakeup,
                            );
                        }
                    }
                    SurfaceRole::Wallpaper => {
                        if let Some(action) = wallpaper_picker.on_pointer_button(x, y, button, pressed) {
                            match action {
                                WallpaperAction::Close => wallpaper_picker.close(&mut wayland, &mut renderer),
                                WallpaperAction::Applied(path) => {
                                    shell_cfg.wallpaper.current_path = Some(path.to_string_lossy().into_owned());
                                    let _ = save_shell_config(&shell_cfg);
                                    settings_win.reload_config();
                                    wallpaper_applier.apply(&path, true);
                                }
                            }
                        }
                    }
                    SurfaceRole::Widget(id) => {
                        if let Some(action) = widget_engine.on_pointer_button(id, x, y, button, pressed) {
                            match action {
                                WidgetAction::DisableWidget(wid) => {
                                    if let Some(w) = shell_cfg.widgets.iter_mut().find(|w| w.id == wid) {
                                        w.enabled = false;
                                    }
                                    let _ = save_shell_config(&shell_cfg);
                                    widget_engine.sync_configs(&shell_cfg.widgets, &mut wayland, &mut renderer, &mut ipc, &handle);
                                    settings_win.reload_config();
                                    settings_win.dirty = true;
                                }
                                WidgetAction::GeometryChanged => {
                                    widget_engine.apply_geometries(&mut shell_cfg.widgets);
                                    let _ = save_shell_config(&shell_cfg);
                                    settings_win.reload_config();
                                }
                                WidgetAction::ExitEditMode => {
                                    widget_engine.set_edit_mode(false, &mut wayland);
                                    menubar.widget_edit_mode = false;
                                    menubar.dirty = true;
                                }
                            }
                        }
                    }
                },
                ShellInputEvent::PointerAxis {
                    role,
                    delta_x: _,
                    delta_y,
                } => match role {
                    SurfaceRole::Wallpaper => wallpaper_picker.on_pointer_axis(delta_y),
                    SurfaceRole::Settings => settings_win.on_pointer_axis(delta_y),
                    _ => {}
                },
                ShellInputEvent::KeyPress {
                    role,
                    raw_code,
                    keysym,
                    utf8,
                    modifiers,
                } => match role {
                    SurfaceRole::Launcher => {
                        if let Some(action) =
                            launcher.on_key_press(keysym, utf8.as_deref(), modifiers, &apps)
                        {
                            match action {
                                LauncherAction::LaunchAndClose(app) => {
                                    AppRegistry::launch_app(&app);
                                    launcher.close(&mut wayland, &mut renderer);
                                }
                                LauncherAction::Close => {
                                    launcher.close(&mut wayland, &mut renderer);
                                }
                            }
                        }
                    }
                    SurfaceRole::TrayMenu => {
                        if tray_menu.on_key_press(keysym) {
                            tray_menu.close(&mut wayland, &mut renderer);
                        }
                    }
                    SurfaceRole::Settings => {
                        if let Some(action) = settings_win.on_key_press(
                            raw_code,
                            keysym,
                            utf8.as_deref(),
                            modifiers,
                            &apps,
                        ) {
                            handle_settings_action(
                                action,
                                &mut shell_cfg,
                                &mut settings_win,
                                &mut wallpaper_picker,
                                &mut widget_engine,
                                &mut menubar,
                                &mut dock,
                                &mut launcher,
                                &mut wayland,
                                &mut renderer,
                                &mut ipc,
                                &handle,
                                &mut wall_rotate_token,
                                &wall_rotate_wakeup,
                            );
                        }
                    }
                    SurfaceRole::Wallpaper => {
                        if let Some(action) = wallpaper_picker.on_key_press(keysym) {
                            match action {
                                WallpaperAction::Close => wallpaper_picker.close(&mut wayland, &mut renderer),
                                WallpaperAction::Applied(path) => {
                                    shell_cfg.wallpaper.current_path = Some(path.to_string_lossy().into_owned());
                                    let _ = save_shell_config(&shell_cfg);
                                    settings_win.reload_config();
                                    wallpaper_applier.apply(&path, true);
                                }
                            }
                        }
                    }
                    SurfaceRole::Widget(_) => {
                        if keysym == smithay_client_toolkit::seat::keyboard::Keysym::Escape
                            && widget_engine.is_edit_mode()
                        {
                            widget_engine.set_edit_mode(false, &mut wayland);
                            menubar.widget_edit_mode = false;
                            menubar.dirty = true;
                        }
                    }
                    SurfaceRole::MenuBar | SurfaceRole::Dock => {}
                },
            }
        }

        // 2. Process IPC / Tray / Worker / Clock / Modal wakeups & PTY output
        if ipc_wakeup.replace(false) {
            if ipc.refresh().is_ok() {
                menubar.sync_wayfire_state(&ipc.state, &apps);
                dock.sync_windows(&ipc.state, &apps);
                dock.sync_regions(&wayland, &mut ipc);
                let pause_widgets =
                    ipc.state.fullscreen_active && shell_cfg.performance.pause_on_fullscreen;
                widget_engine.set_fullscreen_paused(pause_widgets);
            }
        }

        if !widget_engine.fullscreen_paused {
            widget_engine.drain_pty_output();
        }

        {
            let drained_wall: Vec<WallpaperWorkerEvent> = wall_worker_events.borrow_mut().drain(..).collect();
            for wev in drained_wall {
                if let Some(picked) = wallpaper_picker.handle_worker_event(wev, &mut renderer) {
                    shell_cfg.wallpaper.current_path = Some(picked.to_string_lossy().into_owned());
                    let _ = save_shell_config(&shell_cfg);
                    settings_win.reload_config();
                    wallpaper_applier.apply(&picked, true);
                }
            }
        }

        {
            let drained_set: Vec<SettingsWorkerEvent> = settings_worker_events.borrow_mut().drain(..).collect();
            for sev in drained_set {
                if let Some(action) = settings_win.handle_worker_event(sev) {
                    handle_settings_action(
                        action,
                        &mut shell_cfg,
                        &mut settings_win,
                        &mut wallpaper_picker,
                        &mut widget_engine,
                        &mut menubar,
                        &mut dock,
                        &mut launcher,
                        &mut wayland,
                        &mut renderer,
                        &mut ipc,
                        &handle,
                        &mut wall_rotate_token,
                        &wall_rotate_wakeup,
                    );
                }
            }
        }

        if wall_rotate_wakeup.replace(false) && !ipc.state.fullscreen_active {
            let folder = expand_folder_path(std::path::Path::new(&shell_cfg.wallpaper.folder));
            let mut imgs = collect_image_files(&folder);
            imgs.sort();
            if !imgs.is_empty() {
                let next_idx = shell_cfg
                    .wallpaper
                    .current_path
                    .as_ref()
                    .and_then(|cur| imgs.iter().position(|p| p.to_string_lossy() == *cur))
                    .map(|i| (i + 1) % imgs.len())
                    .unwrap_or(0);
                let next = imgs[next_idx].clone();
                shell_cfg.wallpaper.current_path = Some(next.to_string_lossy().into_owned());
                let _ = save_shell_config(&shell_cfg);
                settings_win.reload_config();
                wallpaper_applier.apply(&next, true);
            }
        }

        {
            let drained_tray: Vec<TrayEvent> = tray_events.borrow_mut().drain(..).collect();
            for tev in drained_tray {
                match tev {
                    TrayEvent::ItemsUpdated(list) => {
                        tray_client.items = list;
                        menubar.dirty = true;
                    }
                    TrayEvent::MenuLoaded {
                        bus_name,
                        menu_path,
                        anchor_right_px,
                        items,
                        ..
                    } => {
                        tray_menu.show(
                            &mut wayland,
                            &mut renderer,
                            menubar.width,
                            bus_name,
                            menu_path,
                            anchor_right_px,
                            items,
                        );
                    }
                }
            }
        }

        if clock_wakeup.replace(false) {
            let _ = menubar.refresh_clock_and_battery();
        }

        if launcher_wakeup.replace(false) {
            if tray_menu.open {
                tray_menu.close(&mut wayland, &mut renderer);
            }
            settings_win.close(&mut wayland, &mut renderer);
            wallpaper_picker.close(&mut wayland, &mut renderer);
            launcher.toggle(&mut wayland, &mut renderer, &apps);
        }

        if settings_wakeup.replace(false) {
            if tray_menu.open {
                tray_menu.close(&mut wayland, &mut renderer);
            }
            launcher.close(&mut wayland, &mut renderer);
            wallpaper_picker.close(&mut wayland, &mut renderer);
            settings_win.toggle(&mut wayland, &mut renderer, &apps);
        }

        if wallpapers_wakeup.replace(false) {
            if tray_menu.open {
                tray_menu.close(&mut wayland, &mut renderer);
            }
            launcher.close(&mut wayland, &mut renderer);
            settings_win.close(&mut wayland, &mut renderer);
            wallpaper_picker.toggle(
                &mut wayland,
                &mut renderer,
                &shell_cfg.wallpaper.folder,
                shell_cfg.wallpaper.current_path.as_deref(),
            );
        }

        // 3. Fullscreen gaming bypass: suspend background dock/menubar/widget animations completely
        let pause_bg_animations =
            ipc.state.fullscreen_active && shell_cfg.performance.pause_on_fullscreen;
        let any_needs_anim = (!pause_bg_animations
            && (menubar.needs_animation() || dock.needs_animation()))
            || launcher.needs_animation()
            || wallpaper_picker.needs_animation()
            || settings_win.needs_animation();

        let dt = if any_needs_anim {
            if !was_animating {
                frame_clock.reset();
            }
            frame_clock.tick()
        } else {
            0.0
        };

        // Tick physics on frame arrival or discrete state change
        if !pause_bg_animations {
            if menubar_frame_ready || menubar.dirty {
                menubar.tick(dt);
            }
            if dock_frame_ready || dock.dirty {
                dock.tick(dt);
            }
        }
        if dock.dirty {
            dock.sync_regions(&wayland, &mut ipc);
        }

        if launcher.open && (launcher_frame_ready || launcher.dirty) {
            launcher.tick(dt);
        }

        if wallpaper_picker.open && (wallpaper_frame_ready || wallpaper_picker.dirty) {
            wallpaper_picker.tick(dt);
        }

        if settings_win.open && (settings_frame_ready || settings_win.dirty) {
            settings_win.tick(dt);
        }

        // 4. Present updated surfaces & schedule vsync frames ONLY while animating
        widget_engine.render_dirty(&mut wayland, &mut renderer, &mut draw_list);

        let menubar_pending = wayland
            .surface(SurfaceRole::MenuBar)
            .is_some_and(|s| s.frame_pending);
        if menubar.dirty && !menubar_pending {
            let vis_tray = tray_client.visible_items();
            menubar.build_draw_list(&mut renderer, &mut apps, &ipc.state, &vis_tray, &mut draw_list);
            if renderer.render_surface(SurfaceRole::MenuBar, &draw_list) {
                menubar.dirty = false;
                if !pause_bg_animations && menubar.needs_animation() {
                    wayland.request_frame(SurfaceRole::MenuBar);
                }
            }
        } else if !pause_bg_animations && menubar.needs_animation() && !menubar_pending {
            wayland.request_frame(SurfaceRole::MenuBar);
        }

        let dock_pending = wayland
            .surface(SurfaceRole::Dock)
            .is_some_and(|s| s.frame_pending);
        if dock.dirty && !dock_pending {
            dock.build_draw_list(&mut renderer, &mut apps, &mut draw_list);
            if renderer.render_surface(SurfaceRole::Dock, &draw_list) {
                dock.dirty = false;
                if !pause_bg_animations && dock.needs_animation() {
                    wayland.request_frame(SurfaceRole::Dock);
                }
            }
        } else if !pause_bg_animations && dock.needs_animation() && !dock_pending {
            wayland.request_frame(SurfaceRole::Dock);
        }

        if launcher.open {
            let launcher_pending = wayland
                .surface(SurfaceRole::Launcher)
                .is_some_and(|s| s.frame_pending);
            if launcher.dirty && !launcher_pending {
                launcher.build_draw_list(&mut renderer, &mut apps, &mut draw_list);
                if renderer.render_surface(SurfaceRole::Launcher, &draw_list) {
                    launcher.dirty = false;
                    if launcher.needs_animation() {
                        wayland.request_frame(SurfaceRole::Launcher);
                    }
                }
            } else if launcher.needs_animation() && !launcher_pending {
                wayland.request_frame(SurfaceRole::Launcher);
            }
        }

        if tray_menu.open && tray_menu.dirty {
            tray_menu.build_draw_list(&mut renderer, &mut draw_list);
            if renderer.render_surface(SurfaceRole::TrayMenu, &draw_list) {
                tray_menu.dirty = false;
            }
        }

        if wallpaper_picker.open {
            let wp_pending = wayland
                .surface(SurfaceRole::Wallpaper)
                .is_some_and(|s| s.frame_pending);
            if wallpaper_picker.dirty && !wp_pending {
                wallpaper_picker.build_draw_list(&mut renderer, &mut draw_list);
                if renderer.render_surface(SurfaceRole::Wallpaper, &draw_list) {
                    wallpaper_picker.dirty = false;
                    if wallpaper_picker.needs_animation() {
                        wayland.request_frame(SurfaceRole::Wallpaper);
                    }
                }
            } else if wallpaper_picker.needs_animation() && !wp_pending {
                wayland.request_frame(SurfaceRole::Wallpaper);
            }
        }

        if settings_win.open {
            let settings_pending = wayland
                .surface(SurfaceRole::Settings)
                .is_some_and(|s| s.frame_pending);
            if settings_win.dirty && !settings_pending {
                settings_win.build_draw_list(&mut renderer, &mut apps, &ipc.state, &mut draw_list);
                if renderer.render_surface(SurfaceRole::Settings, &draw_list) {
                    settings_win.dirty = false;
                    if settings_win.needs_animation() {
                        wayland.request_frame(SurfaceRole::Settings);
                    }
                }
            } else if settings_win.needs_animation() && !settings_pending {
                wayland.request_frame(SurfaceRole::Settings);
            }
        }

        was_animating = any_needs_anim;
    }

    widget_engine.shutdown(&handle);
    wallpaper_applier.shutdown();
    tray_client.shutdown();
    if let Some(path) = ctl_path {
        let _ = fs::remove_file(path);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_runtime_settings(
    cfg: &GlassShellConfig,
    menubar: &mut MenuBar,
    dock: &mut Dock,
    launcher: &mut Launcher,
    settings_win: &mut SettingsWindow,
    wallpaper_picker: &mut WallpaperPicker,
    widget_engine: &mut WidgetEngine,
    wayland: &mut WaylandAppState,
    ipc: &mut WayfireIpc,
) {
    ipc.set_global_glass_params(&cfg.appearance, Some(cfg.performance.direct_scanout));
    menubar.set_bar_height(cfg.appearance.menubar_height, wayland, ipc);
    widget_engine.set_menubar_height(cfg.appearance.menubar_height);
    dock.apply_appearance(
        cfg.appearance.dock_icon_size,
        cfg.appearance.dock_magnify,
        cfg.appearance.dock_autohide,
    );
    let k = cfg.animations.spring_stiffness;
    let d = cfg.animations.spring_damping;
    menubar.retune_springs(k, d);
    dock.retune_springs(k, d);
    launcher.retune_springs(k, d);
    settings_win.retune_springs(k, d);
    wallpaper_picker.retune_springs(k, d);
}

#[allow(clippy::too_many_arguments)]
fn handle_settings_action(
    action: SettingsAction,
    shell_cfg: &mut GlassShellConfig,
    settings_win: &mut SettingsWindow,
    wallpaper_picker: &mut WallpaperPicker,
    widget_engine: &mut WidgetEngine,
    menubar: &mut MenuBar,
    dock: &mut Dock,
    launcher: &mut Launcher,
    wayland: &mut WaylandAppState,
    renderer: &mut RenderContext,
    ipc: &mut WayfireIpc,
    handle: &LoopHandle<'static, WaylandAppState>,
    wall_rotate_token: &mut Option<RegistrationToken>,
    wall_rotate_wakeup: &Rc<Cell<bool>>,
) {
    match action {
        SettingsAction::Close => settings_win.close(wayland, renderer),
        SettingsAction::ToggleGlass => {
            let next = !ipc.state.liquid_glass_enabled;
            ipc.set_glass_enabled(next);
            menubar.dirty = true;
            settings_win.dirty = true;
        }
        SettingsAction::AppearanceChanged | SettingsAction::AnimationsChanged => {
            *shell_cfg = settings_win.config.clone();
            apply_runtime_settings(
                shell_cfg,
                menubar,
                dock,
                launcher,
                settings_win,
                wallpaper_picker,
                widget_engine,
                wayland,
                ipc,
            );
        }
        SettingsAction::WidgetsChanged => {
            *shell_cfg = settings_win.config.clone();
            widget_engine.sync_configs(&shell_cfg.widgets, wayland, renderer, ipc, handle);
        }
        SettingsAction::EnterWidgetEditMode => {
            settings_win.close(wayland, renderer);
            widget_engine.set_edit_mode(true, wayland);
            menubar.widget_edit_mode = true;
            menubar.dirty = true;
        }
        SettingsAction::WallpaperSettingsChanged => {
            *shell_cfg = settings_win.config.clone();
            if let Some(tok) = wall_rotate_token.take() {
                handle.remove(tok);
            }
            *wall_rotate_token = arm_wallpaper_timer(
                handle,
                shell_cfg.wallpaper.auto_rotate_minutes,
                wall_rotate_wakeup,
            );
        }
        SettingsAction::OpenWallpapers => {
            settings_win.close(wayland, renderer);
            wallpaper_picker.toggle(
                wayland,
                renderer,
                &shell_cfg.wallpaper.folder,
                shell_cfg.wallpaper.current_path.as_deref(),
            );
        }
        SettingsAction::PerformanceChanged => {
            *shell_cfg = settings_win.config.clone();
            let bypass = shell_cfg.performance.direct_scanout;
            ipc.set_global_glass_params(&shell_cfg.appearance, Some(bypass));
            let pause_widgets =
                ipc.state.fullscreen_active && shell_cfg.performance.pause_on_fullscreen;
            widget_engine.set_fullscreen_paused(pause_widgets);
        }
    }
}

fn arm_wallpaper_timer(
    handle: &LoopHandle<'static, WaylandAppState>,
    minutes: u32,
    wakeup: &Rc<Cell<bool>>,
) -> Option<RegistrationToken> {
    if minutes == 0 {
        return None;
    }
    let period = Duration::from_secs(minutes as u64 * 60);
    let cb = Rc::clone(wakeup);
    handle
        .insert_source(Timer::from_duration(period), move |_, _, _wl| {
            cb.set(true);
            TimeoutAction::ToDuration(period)
        })
        .ok()
}
