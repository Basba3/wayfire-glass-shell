#![allow(dead_code)]

use std::collections::HashMap;
use std::env;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::{
    Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq)]
pub struct Geometry {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
pub struct WorkspaceInfo {
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub grid_width: i32,
    #[serde(default)]
    pub grid_height: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OutputInfo {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub geometry: Geometry,
    #[serde(default)]
    pub workarea: Geometry,
    #[serde(default)]
    pub workspace: WorkspaceInfo,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WindowInfo {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub pid: i64,
    #[serde(default)]
    pub title: String,
    #[serde(rename = "app-id", default)]
    pub app_id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub mapped: bool,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default)]
    pub activated: bool,
    #[serde(default)]
    pub sticky: bool,
    #[serde(rename = "output-id", default)]
    pub output_id: i64,
    #[serde(rename = "output-name", default)]
    pub output_name: String,
    #[serde(rename = "last-focus-timestamp", default)]
    pub last_focus_timestamp: u64,
    #[serde(default)]
    pub geometry: Geometry,
}

impl WindowInfo {
    pub fn is_user_toplevel(&self) -> bool {
        self.mapped
            && self.role == "toplevel"
            && self.layer != "desktop-environment"
            && !self.app_id.starts_with("wayfire-glass-")
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub corner_radius: f64,
}

impl GlassRegion {
    fn approx_eq(&self, other: &Self) -> bool {
        (self.x - other.x).abs() < 0.5
            && (self.y - other.y).abs() < 0.5
            && (self.width - other.width).abs() < 0.5
            && (self.height - other.height).abs() < 0.5
            && (self.corner_radius - other.corner_radius).abs() < 0.5
    }
}

#[derive(Debug, Clone, Default)]
pub struct WayfireStateSnapshot {
    pub focused_output: Option<OutputInfo>,
    pub focused_view: Option<WindowInfo>,
    pub windows: Vec<WindowInfo>,
    pub fullscreen_active: bool,
    pub game_active: bool,
    pub active_app_id: String,
    pub active_title: String,
    pub liquid_glass_available: bool,
    pub liquid_glass_enabled: bool,
    pub fullscreen_glass_outputs: Vec<String>,
}

pub fn is_game_window(w: &WindowInfo) -> bool {
    let aid = w.app_id.to_lowercase();
    let title = w.title.to_lowercase();
    aid == "dota2"
        || aid.contains("dota2")
        || title == "dota 2"
        || aid.starts_with("steam_app_")
        || aid == "cs2"
        || aid == "deadlock"
        || aid == "gamescope"
        || aid == "hl2_linux"
}

#[derive(Debug, Deserialize)]
struct FocusedOutputResponse {
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    info: Option<OutputInfo>,
}

#[derive(Debug, Deserialize)]
struct FocusedViewResponse {
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    info: Option<WindowInfo>,
}

#[derive(Debug, Deserialize)]
struct LiquidGlassStatusResponse {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    fullscreen_outputs: Vec<String>,
}

struct WatchStreamState {
    buf: Vec<u8>,
}

impl WatchStreamState {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    fn drain_frames(&mut self) -> Vec<Value> {
        let mut frames = Vec::new();
        loop {
            if self.buf.len() < 4 {
                break;
            }
            let len = u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                as usize;
            if len > 16 * 1024 * 1024 {
                // Corrupt frame guard
                self.buf.clear();
                break;
            }
            if self.buf.len() < 4 + len {
                break;
            }
            let payload: Vec<u8> = self.buf.drain(..4 + len).skip(4).collect();
            if let Ok(val) = serde_json::from_slice::<Value>(&payload) {
                frames.push(val);
            }
        }
        frames
    }
}

pub struct WayfireIpc {
    socket_path: Option<PathBuf>,
    rpc_stream: Option<UnixStream>,
    pub state: WayfireStateSnapshot,
    sent_regions: HashMap<String, GlassRegion>,
    pending_regions: HashMap<String, GlassRegion>,
    pub dirty: bool,
}

impl WayfireIpc {
    pub fn discover_socket() -> Option<PathBuf> {
        if let Ok(path) = env::var("WAYFIRE_SOCKET") {
            let p = PathBuf::from(path);
            if p.exists() {
                return Some(p);
            }
        }

        let runtime_dir = env::var("XDG_RUNTIME_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)?;

        if let Ok(display) = env::var("WAYLAND_DISPLAY") {
            let exact = runtime_dir.join(format!("wayfire-{display}-.socket"));
            if exact.exists() {
                return Some(exact);
            }
            if let Ok(entries) = std::fs::read_dir(&runtime_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with(&format!("wayfire-{display}")) && name.ends_with(".socket") {
                        return Some(entry.path());
                    }
                }
            }
        }

        if let Ok(entries) = std::fs::read_dir(&runtime_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("wayfire-") && name.ends_with(".socket") {
                    return Some(entry.path());
                }
            }
        }

        None
    }

    pub fn new() -> Self {
        let socket_path = Self::discover_socket();
        let mut ipc = Self {
            socket_path,
            rpc_stream: None,
            state: WayfireStateSnapshot::default(),
            sent_regions: HashMap::new(),
            pending_regions: HashMap::new(),
            dirty: false,
        };
        ipc.probe_liquid_glass();
        let _ = ipc.refresh();
        ipc
    }

    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    fn ensure_rpc_stream(&mut self) -> Result<&mut UnixStream, String> {
        if self.rpc_stream.is_none() {
            let path = self
                .socket_path
                .as_ref()
                .ok_or_else(|| "WAYFIRE_SOCKET not found".to_string())?;
            let stream = UnixStream::connect(path)
                .map_err(|e| format!("Failed to connect Wayfire IPC {}: {e}", path.display()))?;
            let timeout = Some(Duration::from_millis(250));
            let _ = stream.set_read_timeout(timeout);
            let _ = stream.set_write_timeout(timeout);
            self.rpc_stream = Some(stream);
        }
        self.rpc_stream
            .as_mut()
            .ok_or_else(|| "Missing Wayfire RPC stream".to_string())
    }

    fn send_packet(stream: &mut UnixStream, payload: &[u8]) -> Result<(), String> {
        let len = u32::try_from(payload.len())
            .map_err(|_| "Wayfire IPC payload exceeds u32".to_string())?;
        stream
            .write_all(&len.to_le_bytes())
            .and_then(|_| stream.write_all(payload))
            .map_err(|e| format!("Wayfire IPC write error: {e}"))
    }

    fn read_packet(stream: &mut UnixStream) -> Result<Value, String> {
        let mut hdr = [0u8; 4];
        stream
            .read_exact(&mut hdr)
            .map_err(|e| format!("Wayfire IPC header read error: {e}"))?;
        let len = u32::from_le_bytes(hdr) as usize;
        if len > 16 * 1024 * 1024 {
            return Err(format!("Wayfire IPC response too large: {len} bytes"));
        }
        let mut buf = vec![0u8; len];
        stream
            .read_exact(&mut buf)
            .map_err(|e| format!("Wayfire IPC body read error: {e}"))?;
        serde_json::from_slice(&buf).map_err(|e| format!("Wayfire IPC JSON decode error: {e}"))
    }

    pub fn call_raw(&mut self, method: &str, data: Value) -> Result<Value, String> {
        let request = json!({
            "method": method,
            "data": data,
        });
        let encoded =
            serde_json::to_vec(&request).map_err(|e| format!("IPC JSON encode error: {e}"))?;

        for attempt in 0..2 {
            let res = {
                let stream = self.ensure_rpc_stream()?;
                Self::send_packet(stream, &encoded).and_then(|()| Self::read_packet(stream))
            };
            match res {
                Ok(val) => {
                    if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
                        return Err(err.to_string());
                    }
                    return Ok(val);
                }
                Err(err) => {
                    self.rpc_stream = None;
                    if attempt == 1 {
                        return Err(err);
                    }
                }
            }
        }
        Err("Unreachable IPC retry".to_string())
    }

    pub fn probe_liquid_glass(&mut self) {
        match self.call_raw("liquid-glass/status", json!({})) {
            Ok(val) => {
                self.state.liquid_glass_available = true;
                if let Ok(parsed) = serde_json::from_value::<LiquidGlassStatusResponse>(val) {
                    self.state.liquid_glass_enabled = parsed.enabled;
                    self.state.fullscreen_glass_outputs = parsed.fullscreen_outputs;
                }
            }
            Err(_) => {
                self.state.liquid_glass_available = false;
                self.state.liquid_glass_enabled = false;
            }
        }
    }

    pub fn refresh(&mut self) -> Result<bool, String> {
        let focused_output = self
            .call_raw("window-rules/get-focused-output", json!({}))
            .ok()
            .and_then(|v| serde_json::from_value::<FocusedOutputResponse>(v).ok())
            .and_then(|r| if r.result.as_deref() == Some("ok") { r.info } else { None });

        let focused_view = self
            .call_raw("window-rules/get-focused-view", json!({}))
            .ok()
            .and_then(|v| serde_json::from_value::<FocusedViewResponse>(v).ok())
            .and_then(|r| if r.result.as_deref() == Some("ok") { r.info } else { None });

        let raw_views = self.call_raw("window-rules/list-views", json!({}))?;
        let mut windows: Vec<WindowInfo> = serde_json::from_value::<Vec<WindowInfo>>(raw_views)
            .map_err(|e| format!("Failed to parse list-views: {e}"))?
            .into_iter()
            .filter(|w| w.is_user_toplevel())
            .collect();
        windows.sort_by_key(|w| w.id);

        if self.state.liquid_glass_available {
            if let Ok(val) = self.call_raw("liquid-glass/status", json!({})) {
                if let Ok(parsed) = serde_json::from_value::<LiquidGlassStatusResponse>(val) {
                    self.state.liquid_glass_enabled = parsed.enabled;
                    self.state.fullscreen_glass_outputs = parsed.fullscreen_outputs;
                }
            }
        }

        let focused_output_id = focused_output.as_ref().map(|o| o.id as i64);
        let focused_output_name = focused_output.as_ref().map(|o| o.name.as_str());

        let fs_from_view = focused_view
            .as_ref()
            .filter(|v| v.is_user_toplevel())
            .is_some_and(|v| v.fullscreen && !v.minimized);
        let fs_from_list = windows.iter().any(|w| {
            w.fullscreen
                && !w.minimized
                && focused_output_id.map_or(true, |oid| w.output_id == oid)
        });
        let fs_from_plugin = focused_output_name.is_some_and(|name| {
            self.state
                .fullscreen_glass_outputs
                .iter()
                .any(|o| o == name)
        });
        let game_from_focused = focused_view
            .as_ref()
            .filter(|v| v.is_user_toplevel() && !v.minimized)
            .is_some_and(is_game_window);

        let active_app_id = focused_view
            .as_ref()
            .filter(|v| v.is_user_toplevel())
            .map(|v| v.app_id.clone())
            .unwrap_or_default();
        let active_title = focused_view
            .as_ref()
            .filter(|v| v.is_user_toplevel())
            .map(|v| v.title.clone())
            .unwrap_or_default();

        self.state.focused_output = focused_output;
        self.state.focused_view = focused_view;
        self.state.windows = windows;
        self.state.fullscreen_active = fs_from_view || fs_from_list || fs_from_plugin;
        self.state.game_active = self.state.fullscreen_active || game_from_focused;
        self.state.active_app_id = active_app_id;
        self.state.active_title = active_title;
        self.dirty = true;
        Ok(true)
    }

    pub fn set_glass_region(&mut self, app_id: &str, region: GlassRegion) {
        if !self.state.liquid_glass_available {
            return;
        }
        let is_persistent = matches!(app_id, "wayfire-glass-menubar" | "wayfire-glass-dock");
        if is_persistent {
            if let Some(prev) = self.sent_regions.get(app_id) {
                if prev.approx_eq(&region) && !self.pending_regions.contains_key(app_id) {
                    return;
                }
            }
        }
        if !self.send_glass_region_now(app_id, &region) {
            self.pending_regions.insert(app_id.to_string(), region);
        }
    }

    pub fn flush_pending_regions(&mut self) {
        if !self.state.liquid_glass_available || self.pending_regions.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_regions);
        for (app_id, region) in pending {
            if !self.send_glass_region_now(&app_id, &region) {
                self.pending_regions.insert(app_id, region);
            }
        }
    }

    pub fn clear_glass_region_cache(&mut self, app_id: &str) {
        self.sent_regions.remove(app_id);
        self.pending_regions.remove(app_id);
    }

    fn send_glass_region_now(&mut self, app_id: &str, region: &GlassRegion) -> bool {
        let payload = json!({
            "app-id": app_id,
            "x": region.x,
            "y": region.y,
            "width": region.width,
            "height": region.height,
            "corner-radius": region.corner_radius,
        });
        if self.call_raw("liquid-glass/set-region", payload).is_ok() {
            self.pending_regions.remove(app_id);
            self.sent_regions.insert(app_id.to_string(), region.clone());
            true
        } else {
            false
        }
    }

    pub fn focus_view(&mut self, view_id: u64) {
        let _ = self.call_raw("window-rules/focus-view", json!({ "id": view_id }));
    }

    pub fn close_view(&mut self, view_id: u64) {
        let _ = self.call_raw("window-rules/close-view", json!({ "id": view_id }));
    }

    pub fn set_minimized(&mut self, view_id: u64, state: bool) {
        let _ = self.call_raw(
            "wm-actions/set-minimized",
            json!({ "id": view_id, "state": state }),
        );
    }

    pub fn switch_workspace(&mut self, x: i32, y: i32) {
        let mut data = json!({ "x": x, "y": y });
        if let Some(out) = &self.state.focused_output {
            data["output-id"] = json!(out.id);
        }
        let _ = self.call_raw("vswitch/set-workspace", data);
    }

    pub fn toggle_expo(&mut self) {
        let mut data = json!({});
        if let Some(out) = &self.state.focused_output {
            data["output-id"] = json!(out.id as i64);
        }
        let _ = self.call_raw("expo/toggle", data);
    }

    pub fn set_glass_enabled(&mut self, enabled: bool) {
        if self
            .call_raw("liquid-glass/set-enabled", json!({ "enabled": enabled }))
            .is_ok()
        {
            self.state.liquid_glass_enabled = enabled;
        }
    }

    pub fn set_global_glass_params(
        &mut self,
        app: &crate::config::AppearanceConfig,
        bypass_on_fullscreen: Option<bool>,
    ) {
        if !self.state.liquid_glass_available {
            return;
        }
        let mut data = json!({
            "blur-iterations": app.blur_iterations,
            "blur-offset": app.blur_offset,
            "refraction-strength": app.refraction_strength,
            "dispersion": app.chromatic_aberration,
            "corner-radius": app.corner_radius,
            "tint-alpha": app.tint_alpha,
        });
        if let Some(bypass) = bypass_on_fullscreen {
            data["bypass-on-fullscreen"] = json!(bypass);
        }
        let _ = self.call_raw("liquid-glass/set-global-params", data);
    }

    /// Attach a non-blocking `window-rules/events/watch` socket to a `calloop` event loop.
    /// High-frequency geometry-only events are ignored so dragging windows stays zero-overhead.
    pub fn attach_watch_source<D, F>(
        &self,
        loop_handle: &LoopHandle<'static, D>,
        mut on_events: F,
    ) -> Result<RegistrationToken, String>
    where
        D: 'static,
        F: FnMut(&mut D, bool) + 'static,
    {
        let path = self
            .socket_path
            .as_ref()
            .ok_or_else(|| "WAYFIRE_SOCKET not found".to_string())?;
        let mut stream = UnixStream::connect(path)
            .map_err(|e| format!("Failed to connect watch socket {}: {e}", path.display()))?;
        let timeout = Some(Duration::from_millis(500));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);

        let subscribe = serde_json::to_vec(&json!({
            "method": "window-rules/events/watch",
            "data": {}
        }))
        .map_err(|e| format!("Watch JSON encode error: {e}"))?;
        Self::send_packet(&mut stream, &subscribe)?;
        let ack = Self::read_packet(&mut stream)?;
        if let Some(err) = ack.get("error").and_then(|v| v.as_str()) {
            return Err(format!("Watch subscribe rejected: {err}"));
        }

        stream
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set nonblocking watch socket: {e}"))?;

        let source = Generic::new(stream, Interest::READ, Mode::Level);
        let mut state = WatchStreamState::new();
        let mut tmp = [0u8; 4096];
        let mut last_geo_refresh = Instant::now() - Duration::from_secs(1);

        loop_handle
            .insert_source(source, move |readiness, file, data| {
                if !readiness.readable {
                    return Ok(PostAction::Continue);
                }

                let mut disconnected = false;
                loop {
                    match (&**file).read(&mut tmp) {
                        Ok(0) => {
                            disconnected = true;
                            break;
                        }
                        Ok(n) => state.buf.extend_from_slice(&tmp[..n]),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => {
                            disconnected = true;
                            break;
                        }
                    }
                }

                let frames = state.drain_frames();
                let mut meaningful = false;
                let mut saw_geo = false;
                for ev in &frames {
                    let kind = ev.get("event").and_then(|v| v.as_str()).unwrap_or("");
                    if kind == "view-geometry-changed" {
                        saw_geo = true;
                    } else if !kind.is_empty() {
                        meaningful = true;
                    }
                }
                if !meaningful && saw_geo && last_geo_refresh.elapsed() >= Duration::from_millis(120) {
                    meaningful = true;
                }
                if meaningful || disconnected {
                    if meaningful {
                        last_geo_refresh = Instant::now();
                    }
                    on_events(data, disconnected);
                }

                if disconnected {
                    Ok(PostAction::Remove)
                } else {
                    Ok(PostAction::Continue)
                }
            })
            .map_err(|e| format!("Failed to insert Wayfire IPC watch source: {e}"))
    }
}
