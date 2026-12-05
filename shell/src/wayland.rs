use std::ptr::NonNull;

use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat,
    output::{OutputHandler, OutputState},
    reexports::calloop::LoopHandle,
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
    Connection, Proxy, QueueHandle,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurfaceRole {
    MenuBar,
    Dock,
    Launcher,
    TrayMenu,
    ControlCenter,
    Wallpaper,
    Settings,
    Widget(u32),
}

#[derive(Debug, Clone)]
pub enum ShellInputEvent {
    Configured {
        role: SurfaceRole,
        width: u32,
        height: u32,
        scale: i32,
    },
    Frame {
        role: SurfaceRole,
    },
    PointerEnter {
        role: SurfaceRole,
        x: f64,
        y: f64,
    },
    PointerMotion {
        role: SurfaceRole,
        x: f64,
        y: f64,
    },
    PointerLeave {
        role: SurfaceRole,
    },
    PointerButton {
        role: SurfaceRole,
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        role: SurfaceRole,
        #[allow(dead_code)]
        delta_x: f64,
        delta_y: f64,
    },
    KeyPress {
        role: SurfaceRole,
        raw_code: u32,
        keysym: Keysym,
        utf8: Option<String>,
        modifiers: Modifiers,
    },
    ScaleChanged {
        role: SurfaceRole,
        scale: i32,
    },
}

pub struct ManagedLayerSurface {
    pub role: SurfaceRole,
    pub layer: LayerSurface,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub configured: bool,
    pub frame_pending: bool,
}

impl ManagedLayerSurface {
    pub fn wl_surface(&self) -> &wl_surface::WlSurface {
        self.layer.wl_surface()
    }

    pub fn raw_window_handle(&self) -> RawWindowHandle {
        RawWindowHandle::Wayland(WaylandWindowHandle::new(
            NonNull::new(self.layer.wl_surface().id().as_ptr() as *mut _)
                .expect("wl_surface pointer must be non-null"),
        ))
    }
}

pub struct WaylandAppState {
    pub conn: Connection,
    pub qh: QueueHandle<Self>,
    pub registry_state: RegistryState,
    pub seat_state: SeatState,
    pub output_state: OutputState,
    pub compositor_state: CompositorState,
    pub layer_shell: LayerShell,

    pub surfaces: Vec<ManagedLayerSurface>,
    pub pending_events: Vec<ShellInputEvent>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub pointer_focus_role: Option<SurfaceRole>,
    pub keyboard_focus_role: Option<SurfaceRole>,
    pub modifiers: Modifiers,
    pub exit: bool,
}

impl WaylandAppState {
    pub fn connect(loop_handle: LoopHandle<'static, Self>) -> Self {
        let conn = Connection::connect_to_env().expect("Failed to connect to Wayland display");
        let (globals, event_queue) =
            registry_queue_init(&conn).expect("Failed to initialize Wayland registry");
        let qh = event_queue.handle();

        WaylandSource::new(conn.clone(), event_queue)
            .insert(loop_handle)
            .expect("Failed to insert WaylandSource into calloop");

        let compositor_state =
            CompositorState::bind(&globals, &qh).expect("wl_compositor not available");
        let layer_shell =
            LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1 not available");

        Self {
            conn,
            registry_state: RegistryState::new(&globals),
            seat_state: SeatState::new(&globals, &qh),
            output_state: OutputState::new(&globals, &qh),
            compositor_state,
            layer_shell,
            qh,
            surfaces: Vec::new(),
            pending_events: Vec::new(),
            keyboard: None,
            pointer: None,
            pointer_focus_role: None,
            keyboard_focus_role: None,
            modifiers: Modifiers::default(),
            exit: false,
        }
    }

    pub fn raw_display_handle(&self) -> RawDisplayHandle {
        RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(self.conn.backend().display_ptr() as *mut _)
                .expect("wl_display pointer must be non-null"),
        ))
    }

    pub fn create_layer_surface(
        &mut self,
        role: SurfaceRole,
        layer: Layer,
        namespace: &str,
        anchor: Anchor,
        size: (u32, u32),
        exclusive_zone: i32,
        margin: (i32, i32, i32, i32),
        keyboard: KeyboardInteractivity,
    ) -> usize {
        let wl_surface = self.compositor_state.create_surface(&self.qh);
        let layer_surface = self.layer_shell.create_layer_surface(
            &self.qh,
            wl_surface,
            layer,
            Some(namespace),
            None,
        );
        layer_surface.set_anchor(anchor);
        layer_surface.set_size(size.0, size.1);
        layer_surface.set_exclusive_zone(exclusive_zone);
        layer_surface.set_margin(margin.0, margin.1, margin.2, margin.3);
        layer_surface.set_keyboard_interactivity(keyboard);
        // Leave opaque region empty so Wayfire Liquid Glass blends background refraction cleanly.
        layer_surface.wl_surface().set_opaque_region(None);
        layer_surface.commit();

        let idx = self.surfaces.len();
        self.surfaces.push(ManagedLayerSurface {
            role,
            layer: layer_surface,
            width: size.0,
            height: size.1,
            scale: 1,
            configured: false,
            frame_pending: false,
        });
        idx
    }

    pub fn destroy_layer_surface(&mut self, role: SurfaceRole) {
        self.surfaces.retain(|s| s.role != role);
    }

    pub fn update_layer_surface(
        &mut self,
        role: SurfaceRole,
        size: Option<(u32, u32)>,
        exclusive_zone: Option<i32>,
        margin: Option<(i32, i32, i32, i32)>,
        keyboard: Option<KeyboardInteractivity>,
    ) {
        let Some(entry) = self.surfaces.iter_mut().find(|s| s.role == role) else {
            return;
        };
        if let Some((w, h)) = size {
            entry.layer.set_size(w, h);
        }
        if let Some(zone) = exclusive_zone {
            entry.layer.set_exclusive_zone(zone);
        }
        if let Some((t, r, b, l)) = margin {
            entry.layer.set_margin(t, r, b, l);
        }
        if let Some(kb) = keyboard {
            entry.layer.set_keyboard_interactivity(kb);
        }
        entry.layer.wl_surface().commit();
    }

    pub fn set_input_region(&self, role: SurfaceRole, rect: Option<(i32, i32, i32, i32)>) {
        let Some(entry) = self.surfaces.iter().find(|s| s.role == role) else {
            return;
        };
        match rect {
            Some((x, y, w, h)) => {
                if let Ok(region) = Region::new(&self.compositor_state) {
                    if w > 0 && h > 0 {
                        region.add(x, y, w, h);
                    }
                    entry
                        .layer
                        .wl_surface()
                        .set_input_region(Some(region.wl_region()));
                    entry.layer.wl_surface().commit();
                }
            }
            None => {
                entry.layer.wl_surface().set_input_region(None);
                entry.layer.wl_surface().commit();
            }
        }
    }

    pub fn primary_output_size(&self) -> (u32, u32) {
        self.output_state
            .outputs()
            .next()
            .and_then(|o| self.output_state.info(&o))
            .and_then(|info| info.logical_size)
            .map(|(w, h)| (w.max(640) as u32, h.max(480) as u32))
            .unwrap_or((1920, 1080))
    }

    pub fn request_frame(&mut self, role: SurfaceRole) {
        let qh = self.qh.clone();
        if let Some(s) = self.surfaces.iter_mut().find(|s| s.role == role) {
            if !s.frame_pending && s.configured {
                let surf = s.layer.wl_surface();
                surf.frame(&qh, surf.clone());
                surf.commit();
                s.frame_pending = true;
            }
        }
    }

    pub fn surface(&self, role: SurfaceRole) -> Option<&ManagedLayerSurface> {
        self.surfaces.iter().find(|s| s.role == role)
    }

    fn role_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<SurfaceRole> {
        self.surfaces
            .iter()
            .find(|s| s.layer.wl_surface() == surface)
            .map(|s| s.role)
    }
}

impl CompositorHandler for WaylandAppState {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if let Some(entry) = self
            .surfaces
            .iter_mut()
            .find(|s| s.layer.wl_surface() == surface)
        {
            entry.scale = new_factor.max(1);
            self.pending_events.push(ShellInputEvent::ScaleChanged {
                role: entry.role,
                scale: entry.scale,
            });
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wayland_client::protocol::wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if let Some(entry) = self
            .surfaces
            .iter_mut()
            .find(|s| s.layer.wl_surface() == surface)
        {
            entry.frame_pending = false;
            self.pending_events
                .push(ShellInputEvent::Frame { role: entry.role });
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandAppState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _c: &Connection, _q: &QueueHandle<Self>, _o: wl_output::WlOutput) {}
    fn update_output(&mut self, _c: &Connection, _q: &QueueHandle<Self>, _o: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _c: &Connection, _q: &QueueHandle<Self>, _o: wl_output::WlOutput) {
    }
}

impl LayerShellHandler for WaylandAppState {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(role) = self.role_for_surface(layer.wl_surface()) {
            if role == SurfaceRole::MenuBar || role == SurfaceRole::Dock {
                self.exit = true;
            }
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if let Some(entry) = self
            .surfaces
            .iter_mut()
            .find(|s| s.layer.wl_surface() == layer.wl_surface())
        {
            if configure.new_size.0 > 0 {
                entry.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                entry.height = configure.new_size.1;
            }
            entry.configured = true;
            self.pending_events.push(ShellInputEvent::Configured {
                role: entry.role,
                width: entry.width,
                height: entry.height,
                scale: entry.scale,
            });
        }
    }
}

impl SeatHandler for WaylandAppState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kb);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(ptr);
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for WaylandAppState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.keyboard_focus_role = self.role_for_surface(surface);
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.keyboard_focus_role = None;
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if let Some(role) = self.keyboard_focus_role {
            self.pending_events.push(ShellInputEvent::KeyPress {
                role,
                raw_code: event.raw_code,
                keysym: event.keysym,
                utf8: event.utf8,
                modifiers: self.modifiers,
            });
        }
    }

    fn repeat_key(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.press_key(conn, qh, keyboard, serial, event);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _raw: RawModifiers,
        _layout: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for WaylandAppState {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let Some(role) = self.role_for_surface(&ev.surface) else {
                continue;
            };
            match ev.kind {
                PointerEventKind::Enter { .. } => {
                    self.pointer_focus_role = Some(role);
                    self.pending_events.push(ShellInputEvent::PointerEnter {
                        role,
                        x: ev.position.0,
                        y: ev.position.1,
                    });
                }
                PointerEventKind::Motion { .. } => {
                    self.pending_events.push(ShellInputEvent::PointerMotion {
                        role,
                        x: ev.position.0,
                        y: ev.position.1,
                    });
                }
                PointerEventKind::Leave { .. } => {
                    if self.pointer_focus_role == Some(role) {
                        self.pointer_focus_role = None;
                    }
                    self.pending_events
                        .push(ShellInputEvent::PointerLeave { role });
                }
                PointerEventKind::Press { button, .. } => {
                    self.pending_events.push(ShellInputEvent::PointerButton {
                        role,
                        x: ev.position.0,
                        y: ev.position.1,
                        button,
                        pressed: true,
                    });
                }
                PointerEventKind::Release { button, .. } => {
                    self.pending_events.push(ShellInputEvent::PointerButton {
                        role,
                        x: ev.position.0,
                        y: ev.position.1,
                        button,
                        pressed: false,
                    });
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let dx = if horizontal.discrete != 0 {
                        horizontal.discrete as f64 * 18.0
                    } else {
                        horizontal.absolute
                    };
                    let dy = if vertical.discrete != 0 {
                        vertical.discrete as f64 * 18.0
                    } else {
                        vertical.absolute
                    };
                    if dx.abs() > 0.01 || dy.abs() > 0.01 {
                        self.pending_events.push(ShellInputEvent::PointerAxis {
                            role,
                            delta_x: dx,
                            delta_y: dy,
                        });
                    }
                }
            }
        }
    }
}

delegate_compositor!(WaylandAppState);
delegate_output!(WaylandAppState);
delegate_layer!(WaylandAppState);
delegate_seat!(WaylandAppState);
delegate_keyboard!(WaylandAppState);
delegate_pointer!(WaylandAppState);
delegate_registry!(WaylandAppState);

impl ProvidesRegistryState for WaylandAppState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
