#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_lite::future::or;
use futures_lite::stream::StreamExt;
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel, Sender as CalloopSender};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use zbus::fdo::RequestNameFlags;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{connection, interface, Connection, MatchRule, MessageStream};

use crate::apps::{resample_premul, IconBitmap};
use crate::ipc::{GlassRegion, WayfireIpc};
use crate::render::{
    DrawList, FontWeight, RenderContext, GLASS_ACTIVE_CAPSULE, GLASS_BORDER, GLASS_FILL,
};
use crate::wayland::{SurfaceRole, WaylandAppState};

pub const TRAY_MENU_APP_ID: &str = "wayfire-glass-traymenu";

#[derive(Debug, Clone)]
pub struct TrayPixmap {
    pub width: u32,
    pub height: u32,
    pub premul_rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct TrayItemSnapshot {
    pub key: String,
    pub bus_name: String,
    pub object_path: String,
    pub interface_name: String,
    pub id: String,
    pub title: String,
    pub status: String,
    pub icon_name: String,
    pub icon_theme_path: Option<String>,
    pub pixmap: Option<TrayPixmap>,
    pub menu_path: Option<String>,
    pub revision: u64,
}

impl TrayItemSnapshot {
    pub fn display_title(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.id.is_empty() {
            &self.id
        } else {
            &self.bus_name
        }
    }

    pub fn is_visible(&self) -> bool {
        !self.status.eq_ignore_ascii_case("Passive")
    }
}

#[derive(Debug, Clone)]
pub struct TrayMenuNode {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub is_separator: bool,
    pub checked: Option<bool>,
    pub depth: u8,
}

#[derive(Debug)]
pub enum TrayEvent {
    ItemsUpdated(Vec<TrayItemSnapshot>),
    MenuLoaded {
        key: String,
        bus_name: String,
        menu_path: String,
        anchor_right_px: i32,
        items: Vec<TrayMenuNode>,
    },
}

#[derive(Debug)]
enum TrayCommand {
    Activate {
        key: String,
        x: i32,
        y: i32,
    },
    SecondaryActivate {
        key: String,
        x: i32,
        y: i32,
    },
    OpenMenuOrContext {
        key: String,
        anchor_right_px: i32,
        x: i32,
        y: i32,
    },
    ClickMenuItem {
        bus_name: String,
        menu_path: String,
        id: i32,
    },
    Shutdown,
}

enum InternalEvent {
    RegisterItem(String),
    UnregisterItem(String),
    RefreshByBus(String),
    OwnerLost(String),
}

struct WatcherShared {
    items: HashMap<String, TrayItemSnapshot>,
    order: Vec<String>,
    hosts: HashSet<String>,
    internal_tx: async_channel::Sender<InternalEvent>,
}

#[derive(Clone)]
struct KdeWatcher {
    shared: Arc<Mutex<WatcherShared>>,
}

#[derive(Clone)]
struct AyatanaWatcher {
    shared: Arc<Mutex<WatcherShared>>,
}

fn handle_register_item(
    shared: &Arc<Mutex<WatcherShared>>,
    service: &str,
    hdr: &Header<'_>,
) -> Option<String> {
    let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
    let (bus, path) = parse_sni_service(service, &sender)?;
    let key = format!("{bus}{path}");

    let tx = {
        let guard = shared.lock().ok()?;
        guard.internal_tx.clone()
    };
    let _ = tx.try_send(InternalEvent::RegisterItem(key.clone()));
    Some(key)
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl KdeWatcher {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        if let Some(key) = handle_register_item(&self.shared, service, &hdr) {
            let _ = Self::status_notifier_item_registered(&emitter, &key).await;
        }
    }

    async fn register_status_notifier_host(
        &self,
        service: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        let inserted = {
            let mut guard = self.shared.lock().unwrap();
            guard.hosts.insert(service.to_string())
        };
        if inserted {
            let _ = Self::status_notifier_host_registered(&emitter).await;
        }
    }

    #[zbus(property)]
    async fn registered_status_notifier_items(&self) -> Vec<String> {
        let guard = self.shared.lock().unwrap();
        guard.order.clone()
    }

    #[zbus(property)]
    async fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[interface(name = "org.ayatana.StatusNotifierWatcher")]
impl AyatanaWatcher {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        if let Some(key) = handle_register_item(&self.shared, service, &hdr) {
            let _ = Self::status_notifier_item_registered(&emitter, &key).await;
        }
    }

    async fn register_status_notifier_host(
        &self,
        service: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        let inserted = {
            let mut guard = self.shared.lock().unwrap();
            guard.hosts.insert(service.to_string())
        };
        if inserted {
            let _ = Self::status_notifier_host_registered(&emitter).await;
        }
    }

    #[zbus(property)]
    async fn registered_status_notifier_items(&self) -> Vec<String> {
        let guard = self.shared.lock().unwrap();
        guard.order.clone()
    }

    #[zbus(property)]
    async fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

pub struct TrayClient {
    cmd_tx: async_channel::Sender<TrayCommand>,
    pub items: Vec<TrayItemSnapshot>,
}

impl TrayClient {
    pub fn start() -> (Self, Channel<TrayEvent>) {
        let (event_tx, event_rx) = channel::channel::<TrayEvent>();
        let (cmd_tx, cmd_rx) = async_channel::unbounded::<TrayCommand>();

        let _ = thread::Builder::new()
            .name("wayfire-tray-dbus".into())
            .spawn(move || {
                let _ = zbus::block_on(run_dbus_worker(event_tx, cmd_rx));
            });

        (
            Self {
                cmd_tx,
                items: Vec::new(),
            },
            event_rx,
        )
    }

    pub fn visible_items(&self) -> Vec<&TrayItemSnapshot> {
        self.items.iter().filter(|i| i.is_visible()).collect()
    }

    pub fn activate(&self, key: &str, x: i32, y: i32) {
        let _ = self.cmd_tx.try_send(TrayCommand::Activate {
            key: key.to_string(),
            x,
            y,
        });
    }

    pub fn secondary_activate(&self, key: &str, x: i32, y: i32) {
        let _ = self.cmd_tx.try_send(TrayCommand::SecondaryActivate {
            key: key.to_string(),
            x,
            y,
        });
    }

    pub fn open_menu_or_context(&self, key: &str, anchor_right_px: i32, x: i32, y: i32) {
        let _ = self.cmd_tx.try_send(TrayCommand::OpenMenuOrContext {
            key: key.to_string(),
            anchor_right_px,
            x,
            y,
        });
    }

    pub fn click_menu_item(&self, bus_name: &str, menu_path: &str, id: i32) {
        let _ = self.cmd_tx.try_send(TrayCommand::ClickMenuItem {
            bus_name: bus_name.to_string(),
            menu_path: menu_path.to_string(),
            id,
        });
    }

    pub fn shutdown(&self) {
        let _ = self.cmd_tx.try_send(TrayCommand::Shutdown);
    }
}

pub struct TrayMenuPopup {
    pub open: bool,
    pub bus_name: String,
    pub menu_path: String,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub dirty: bool,
    anchor_right_px: i32,
    items: Vec<TrayMenuNode>,
    hovered_idx: Option<usize>,
}

const MENU_ROW_H: f32 = 30.0;
const MENU_SEP_H: f32 = 9.0;
const MENU_PAD_Y: f32 = 8.0;
const MENU_PAD_X: f32 = 8.0;

impl TrayMenuPopup {
    pub fn new() -> Self {
        Self {
            open: false,
            bus_name: String::new(),
            menu_path: String::new(),
            width: 240,
            height: 120,
            scale: 1,
            dirty: false,
            anchor_right_px: 180,
            items: Vec::new(),
            hovered_idx: None,
        }
    }

    pub fn show(
        &mut self,
        wayland: &mut WaylandAppState,
        renderer: &mut RenderContext,
        ctx_width: u32,
        bus_name: String,
        menu_path: String,
        anchor_right_px: i32,
        items: Vec<TrayMenuNode>,
    ) {
        if self.open {
            self.close(wayland, renderer);
        }
        if items.is_empty() {
            return;
        }

        let mut max_label_w = 150.0f32;
        for item in &items {
            if !item.is_separator {
                let indent = item.depth as f32 * 14.0;
                let w = renderer
                    .measure_text(&item.label, FontWeight::Regular, 13.0, 1.0)
                    .width
                    + indent
                    + 44.0;
                if w > max_label_w {
                    max_label_w = w;
                }
            }
        }
        let width = (max_label_w + MENU_PAD_X * 2.0 + 16.0).clamp(190.0, 360.0) as u32;
        let mut total_h = MENU_PAD_Y * 2.0;
        for item in &items {
            total_h += if item.is_separator { MENU_SEP_H } else { MENU_ROW_H };
        }
        let height = (total_h + 12.0).clamp(48.0, 520.0) as u32;

        let right_margin = (ctx_width.saturating_sub(width) as i32)
            .min(anchor_right_px.max(8))
            .max(8);

        self.open = true;
        self.bus_name = bus_name;
        self.menu_path = menu_path;
        self.width = width;
        self.height = height;
        self.anchor_right_px = anchor_right_px;
        self.items = items;
        self.hovered_idx = None;
        self.dirty = true;

        wayland.create_layer_surface(
            SurfaceRole::TrayMenu,
            Layer::Overlay,
            TRAY_MENU_APP_ID,
            Anchor::TOP | Anchor::RIGHT,
            (width, height),
            -1,
            (34, right_margin, 0, 0),
            KeyboardInteractivity::Exclusive,
        );
    }

    pub fn close(&mut self, wayland: &mut WaylandAppState, renderer: &mut RenderContext) {
        if !self.open {
            return;
        }
        self.open = false;
        self.dirty = false;
        self.hovered_idx = None;
        renderer.destroy_surface(SurfaceRole::TrayMenu);
        wayland.destroy_layer_surface(SurfaceRole::TrayMenu);
    }

    pub fn on_configured(&mut self, width: u32, height: u32, scale: i32, ipc: &mut WayfireIpc) {
        if !self.open {
            return;
        }
        self.width = width.max(120);
        self.height = height.max(40);
        self.scale = scale.max(1);
        self.dirty = true;

        ipc.set_glass_region(
            TRAY_MENU_APP_ID,
            GlassRegion {
                x: 6.0,
                y: 4.0,
                width: (self.width as f64 - 12.0).max(40.0),
                height: (self.height as f64 - 10.0).max(20.0),
                corner_radius: 14.0,
            },
        );
    }

    pub fn on_pointer_motion(&mut self, _x: f64, y: f64) {
        let next = self.row_at(y as f32);
        if next != self.hovered_idx {
            self.hovered_idx = next;
            self.dirty = true;
        }
    }

    pub fn on_pointer_leave(&mut self) {
        if self.hovered_idx.is_some() {
            self.hovered_idx = None;
            self.dirty = true;
        }
    }

    pub fn on_pointer_button(
        &mut self,
        _x: f64,
        y: f64,
        button: u32,
        pressed: bool,
    ) -> Option<i32> {
        if !self.open || !pressed || button != 0x110 {
            return None;
        }
        let idx = self.row_at(y as f32)?;
        let item = self.items.get(idx)?;
        if item.enabled && !item.is_separator {
            Some(item.id)
        } else {
            None
        }
    }

    pub fn on_key_press(&mut self, keysym: Keysym) -> bool {
        self.open && keysym == Keysym::Escape
    }

    fn row_at(&self, py: f32) -> Option<usize> {
        let mut cy = 4.0 + MENU_PAD_Y;
        for (i, item) in self.items.iter().enumerate() {
            let h = if item.is_separator { MENU_SEP_H } else { MENU_ROW_H };
            if py >= cy && py <= cy + h {
                if !item.is_separator && item.enabled {
                    return Some(i);
                }
                return None;
            }
            cy += h;
        }
        None
    }

    pub fn build_draw_list(&self, ctx: &mut RenderContext, draw: &mut DrawList) {
        draw.clear();
        if !self.open || self.width == 0 || self.height == 0 {
            return;
        }
        let scale = self.scale as f32;
        let card_x = 6.0;
        let card_y = 4.0;
        let card_w = self.width as f32 - 12.0;
        let card_h = self.height as f32 - 10.0;

        draw.push_soft_shadow(
            card_x + 2.0,
            card_y + 4.0,
            card_w - 4.0,
            card_h - 2.0,
            14.0,
            10.0,
            [0.0, 0.0, 0.0, 0.32],
        );
        draw.push_rounded_rect_bordered(
            card_x,
            card_y,
            card_w,
            card_h,
            14.0,
            GLASS_FILL,
            GLASS_BORDER,
            1.0,
        );

        let mut cy = card_y + MENU_PAD_Y;
        for (i, item) in self.items.iter().enumerate() {
            if item.is_separator {
                draw.push_rounded_rect(
                    card_x + 12.0,
                    cy + MENU_SEP_H * 0.5,
                    card_w - 24.0,
                    1.0,
                    0.5,
                    [1.0, 1.0, 1.0, 0.14],
                );
                cy += MENU_SEP_H;
                continue;
            }

            if self.hovered_idx == Some(i) && item.enabled {
                draw.push_rounded_rect_bordered(
                    card_x + 6.0,
                    cy + 2.0,
                    card_w - 12.0,
                    MENU_ROW_H - 4.0,
                    8.0,
                    GLASS_ACTIVE_CAPSULE,
                    [1.0, 1.0, 1.0, 0.22],
                    1.0,
                );
            }

            let indent = item.depth as f32 * 14.0;
            if let Some(checked) = item.checked {
                let cx = card_x + 16.0 + indent;
                let cy_dot = cy + MENU_ROW_H * 0.5;
                if checked {
                    draw.push_circle(cx, cy_dot, 3.2, [1.0, 1.0, 1.0, 0.94]);
                } else {
                    draw.push_rounded_rect_bordered(
                        cx - 3.5,
                        cy_dot - 3.5,
                        7.0,
                        7.0,
                        3.5,
                        [0.0, 0.0, 0.0, 0.0],
                        [1.0, 1.0, 1.0, 0.40],
                        1.0,
                    );
                }
            }

            let text_x = card_x + 26.0 + indent;
            let text_max = (card_w - 36.0 - indent).max(40.0);
            let label = ctx.truncate_text(&item.label, text_max, FontWeight::Regular, 13.0, scale);
            let col = if item.enabled {
                [1.0, 1.0, 1.0, 0.96]
            } else {
                [1.0, 1.0, 1.0, 0.42]
            };
            draw.push_text_shadowed(
                ctx,
                &label,
                text_x,
                cy + 20.0,
                FontWeight::Regular,
                13.0,
                scale,
                col,
            );
            cy += MENU_ROW_H;
        }
    }
}

async fn run_dbus_worker(
    event_tx: CalloopSender<TrayEvent>,
    cmd_rx: async_channel::Receiver<TrayCommand>,
) -> zbus::Result<()> {
    let (internal_tx, internal_rx) = async_channel::unbounded::<InternalEvent>();
    let shared = Arc::new(Mutex::new(WatcherShared {
        items: HashMap::new(),
        order: Vec::new(),
        hosts: HashSet::new(),
        internal_tx: internal_tx.clone(),
    }));

    let kde_iface = KdeWatcher {
        shared: Arc::clone(&shared),
    };
    let ayatana_iface = AyatanaWatcher {
        shared: Arc::clone(&shared),
    };

    let conn = connection::Builder::session()?
        .serve_at("/StatusNotifierWatcher", kde_iface)?
        .serve_at("/StatusNotifierWatcher", ayatana_iface)?
        .build()
        .await?;

    let flags = RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue;
    let kde_reply = conn
        .request_name_with_flags("org.kde.StatusNotifierWatcher", flags)
        .await;
    let _ = conn
        .request_name_with_flags("org.ayatana.StatusNotifierWatcher", flags)
        .await;

    // If another watcher already owns the bus name (e.g. nested debug run), seed items from it.
    if matches!(
        kde_reply,
        Ok(zbus::fdo::RequestNameReply::Exists | zbus::fdo::RequestNameReply::AlreadyOwner)
    ) {
        if let Some(existing) = fetch_existing_watcher_items(&conn).await {
            for svc in existing {
                let _ = internal_tx.send(InternalEvent::RegisterItem(svc)).await;
            }
        }
    }

    let name_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .build();
    let mut name_stream = MessageStream::for_match_rule(name_rule, &conn, Some(64)).await?;

    let sni_kde_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.kde.StatusNotifierItem")?
        .build();
    let mut sni_kde_stream =
        MessageStream::for_match_rule(sni_kde_rule, &conn, Some(64)).await?;

    let sni_ay_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.ayatana.StatusNotifierItem")?
        .build();
    let mut sni_ay_stream = MessageStream::for_match_rule(sni_ay_rule, &conn, Some(64)).await?;

    enum LoopMsg {
        Cmd(TrayCommand),
        Internal(InternalEvent),
        OwnerLost(String),
        ItemSignal(String),
        Quit,
    }

    loop {
        let next_msg = or(
            or(
                async {
                    match cmd_rx.recv().await {
                        Ok(c) => LoopMsg::Cmd(c),
                        Err(_) => LoopMsg::Quit,
                    }
                },
                async {
                    match internal_rx.recv().await {
                        Ok(i) => LoopMsg::Internal(i),
                        Err(_) => LoopMsg::Quit,
                    }
                },
            ),
            or(
                async {
                    while let Some(msg) = name_stream.next().await {
                        if let Ok(msg) = msg {
                            if let Ok((_name, old_owner, new_owner)) =
                                msg.body().deserialize::<(String, String, String)>()
                            {
                                if new_owner.is_empty() && !old_owner.is_empty() {
                                    return LoopMsg::OwnerLost(old_owner);
                                }
                            }
                        }
                    }
                    LoopMsg::Quit
                },
                or(
                    async {
                        while let Some(msg) = sni_kde_stream.next().await {
                            if let Ok(msg) = msg {
                                if let Some(sender) = msg.header().sender() {
                                    return LoopMsg::ItemSignal(sender.to_string());
                                }
                            }
                        }
                        LoopMsg::Quit
                    },
                    async {
                        while let Some(msg) = sni_ay_stream.next().await {
                            if let Ok(msg) = msg {
                                if let Some(sender) = msg.header().sender() {
                                    return LoopMsg::ItemSignal(sender.to_string());
                                }
                            }
                        }
                        LoopMsg::Quit
                    },
                ),
            ),
        )
        .await;

        match next_msg {
            LoopMsg::Quit => break,
            LoopMsg::Cmd(TrayCommand::Shutdown) => break,
            LoopMsg::Cmd(TrayCommand::Activate { key, x, y }) => {
                let item = {
                    let guard = shared.lock().unwrap();
                    guard.items.get(&key).cloned()
                };
                if let Some(it) = item {
                    let _ = conn
                        .call_method(
                            Some(it.bus_name.as_str()),
                            it.object_path.as_str(),
                            Some(it.interface_name.as_str()),
                            "Activate",
                            &(x, y),
                        )
                        .await;
                }
            }
            LoopMsg::Cmd(TrayCommand::SecondaryActivate { key, x, y }) => {
                let item = {
                    let guard = shared.lock().unwrap();
                    guard.items.get(&key).cloned()
                };
                if let Some(it) = item {
                    let _ = conn
                        .call_method(
                            Some(it.bus_name.as_str()),
                            it.object_path.as_str(),
                            Some(it.interface_name.as_str()),
                            "SecondaryActivate",
                            &(x, y),
                        )
                        .await;
                }
            }
            LoopMsg::Cmd(TrayCommand::OpenMenuOrContext {
                key,
                anchor_right_px,
                x,
                y,
            }) => {
                let item = {
                    let guard = shared.lock().unwrap();
                    guard.items.get(&key).cloned()
                };
                if let Some(it) = item {
                    let mut opened_dbusmenu = false;
                    if let Some(menu_path) = &it.menu_path {
                        if let Some(nodes) =
                            fetch_dbusmenu_layout(&conn, &it.bus_name, menu_path).await
                        {
                            if !nodes.is_empty() {
                                let _ = event_tx.send(TrayEvent::MenuLoaded {
                                    key: it.key.clone(),
                                    bus_name: it.bus_name.clone(),
                                    menu_path: menu_path.to_string(),
                                    anchor_right_px,
                                    items: nodes,
                                });
                                opened_dbusmenu = true;
                            }
                        }
                    }
                    if !opened_dbusmenu {
                        let _ = conn
                            .call_method(
                                Some(it.bus_name.as_str()),
                                it.object_path.as_str(),
                                Some(it.interface_name.as_str()),
                                "ContextMenu",
                                &(x, y),
                            )
                            .await;
                    }
                }
            }
            LoopMsg::Cmd(TrayCommand::ClickMenuItem {
                bus_name,
                menu_path,
                id,
            }) => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as u32)
                    .unwrap_or(0);
                let _ = conn
                    .call_method(
                        Some(bus_name.as_str()),
                        menu_path.as_str(),
                        Some("com.canonical.dbusmenu"),
                        "Event",
                        &(id, "clicked", Value::I32(0), ts),
                    )
                    .await;
            }
            LoopMsg::Internal(InternalEvent::RegisterItem(key)) => {
                if let Some((bus, path)) = split_key(&key) {
                    if let Some(mut snap) = fetch_sni_item(&conn, bus, path, 1).await {
                        {
                            let mut guard = shared.lock().unwrap();
                            let next_rev = guard
                                .items
                                .get(&key)
                                .map(|old| old.revision + 1)
                                .unwrap_or(1);
                            snap.revision = next_rev;
                            if !guard.order.contains(&key) {
                                guard.order.push(key.clone());
                            }
                            guard.items.insert(key, snap);
                        }
                        emit_snapshot(&shared, &event_tx);
                    }
                }
            }
            LoopMsg::Internal(InternalEvent::UnregisterItem(key)) => {
                let removed = {
                    let mut guard = shared.lock().unwrap();
                    guard.order.retain(|k| k != &key);
                    guard.items.remove(&key).is_some()
                };
                if removed {
                    emit_snapshot(&shared, &event_tx);
                }
            }
            LoopMsg::OwnerLost(lost_bus) | LoopMsg::Internal(InternalEvent::OwnerLost(lost_bus)) => {
                let removed_keys: Vec<String> = {
                    let mut guard = shared.lock().unwrap();
                    let matching: Vec<String> = guard
                        .items
                        .iter()
                        .filter(|(_, v)| v.bus_name == lost_bus)
                        .map(|(k, _)| k.clone())
                        .collect();
                    for k in &matching {
                        guard.items.remove(k);
                        guard.order.retain(|x| x != k);
                    }
                    matching
                };
                if !removed_keys.is_empty() {
                    if let Ok(iface_ref) = conn
                        .object_server()
                        .interface::<_, KdeWatcher>("/StatusNotifierWatcher")
                        .await
                    {
                        for k in &removed_keys {
                            let _ = KdeWatcher::status_notifier_item_unregistered(
                                iface_ref.signal_emitter(),
                                k,
                            )
                            .await;
                        }
                    }
                    emit_snapshot(&shared, &event_tx);
                }
            }
            LoopMsg::ItemSignal(sender_bus)
            | LoopMsg::Internal(InternalEvent::RefreshByBus(sender_bus)) => {
                let targets: Vec<(String, String, u64)> = {
                    let guard = shared.lock().unwrap();
                    guard
                        .items
                        .values()
                        .filter(|it| it.bus_name == sender_bus)
                        .map(|it| (it.key.clone(), it.object_path.clone(), it.revision))
                        .collect()
                };
                let mut any_changed = false;
                for (key, path, rev) in targets {
                    if let Some(snap) = fetch_sni_item(&conn, &sender_bus, &path, rev + 1).await {
                        let mut guard = shared.lock().unwrap();
                        guard.items.insert(key, snap);
                        any_changed = true;
                    }
                }
                if any_changed {
                    emit_snapshot(&shared, &event_tx);
                }
            }
        }
    }

    Ok(())
}

fn emit_snapshot(shared: &Arc<Mutex<WatcherShared>>, event_tx: &CalloopSender<TrayEvent>) {
    let list: Vec<TrayItemSnapshot> = {
        let guard = shared.lock().unwrap();
        guard
            .order
            .iter()
            .filter_map(|k| guard.items.get(k).cloned())
            .collect()
    };
    let _ = event_tx.send(TrayEvent::ItemsUpdated(list));
}

async fn fetch_existing_watcher_items(conn: &Connection) -> Option<Vec<String>> {
    let msg = conn
        .call_method(
            Some("org.kde.StatusNotifierWatcher"),
            "/StatusNotifierWatcher",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.kde.StatusNotifierWatcher", "RegisteredStatusNotifierItems"),
        )
        .await
        .ok()?;
    let val: OwnedValue = msg.body().deserialize().ok()?;
    Vec::<String>::try_from(val).ok()
}

async fn fetch_sni_item(
    conn: &Connection,
    bus_name: &str,
    object_path: &str,
    revision: u64,
) -> Option<TrayItemSnapshot> {
    let (iface, props) = match conn
        .call_method(
            Some(bus_name),
            object_path,
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &"org.kde.StatusNotifierItem",
        )
        .await
    {
        Ok(reply) => {
            let map = reply
                .body()
                .deserialize::<HashMap<String, OwnedValue>>()
                .ok()?;
            ("org.kde.StatusNotifierItem", map)
        }
        Err(_) => {
            let reply = conn
                .call_method(
                    Some(bus_name),
                    object_path,
                    Some("org.freedesktop.DBus.Properties"),
                    "GetAll",
                    &"org.ayatana.StatusNotifierItem",
                )
                .await
                .ok()?;
            let map = reply
                .body()
                .deserialize::<HashMap<String, OwnedValue>>()
                .ok()?;
            ("org.ayatana.StatusNotifierItem", map)
        }
    };

    let id = get_str(&props, "Id").unwrap_or_default();
    let status = get_str(&props, "Status").unwrap_or_else(|| "Active".to_string());
    let mut title = get_str(&props, "Title").unwrap_or_default();
    if title.is_empty() {
        if let Some(tt_val) = props.get("ToolTip") {
            if let Ok((_, _, tt_title, _)) =
                <(String, Vec<(i32, i32, Vec<u8>)>, String, String)>::try_from(tt_val.clone())
            {
                title = tt_title;
            }
        }
    }

    let attention = status.eq_ignore_ascii_case("NeedsAttention");
    let mut icon_name = if attention {
        get_str(&props, "AttentionIconName").unwrap_or_default()
    } else {
        String::new()
    };
    if icon_name.is_empty() {
        icon_name = get_str(&props, "IconName").unwrap_or_default();
    }
    let icon_theme_path = get_str(&props, "IconThemePath").filter(|s| !s.is_empty());

    let mut pixmap = if attention {
        extract_best_pixmap(props.get("AttentionIconPixmap"))
    } else {
        None
    };
    if pixmap.is_none() {
        pixmap = extract_best_pixmap(props.get("IconPixmap"));
    }

    let menu_path = props
        .get("Menu")
        .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
        .map(|p| p.to_string())
        .filter(|s| !s.is_empty() && s != "/");

    Some(TrayItemSnapshot {
        key: format!("{bus_name}{object_path}"),
        bus_name: bus_name.to_string(),
        object_path: object_path.to_string(),
        interface_name: iface.to_string(),
        id,
        title,
        status,
        icon_name,
        icon_theme_path,
        pixmap,
        menu_path,
        revision,
    })
}

fn get_str(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = props.get(key)?;
    String::try_from(val.clone()).ok()
}

fn extract_best_pixmap(val: Option<&OwnedValue>) -> Option<TrayPixmap> {
    let val = val?;
    let list = Vec::<(i32, i32, Vec<u8>)>::try_from(val.clone()).ok()?;
    let (w, h, data) = list
        .into_iter()
        .filter(|(w, h, bytes)| *w > 0 && *h > 0 && bytes.len() >= (*w * *h * 4) as usize)
        .max_by_key(|(w, h, _)| (*w).min(*h))?;

    let w_u = w as u32;
    let h_u = h as u32;
    let total = (w_u * h_u) as usize;
    let mut premul = Vec::with_capacity(total * 4);

    // SNI IconPixmap uses network byte order ARGB32: [A, R, G, B]
    for px in data[..total * 4].chunks_exact(4) {
        let a = px[0];
        let af = a as f32 / 255.0;
        premul.push((px[1] as f32 * af + 0.5) as u8);
        premul.push((px[2] as f32 * af + 0.5) as u8);
        premul.push((px[3] as f32 * af + 0.5) as u8);
        premul.push(a);
    }

    if w_u != 36 && w_u > 0 && h_u > 0 {
        let bmp: IconBitmap = resample_premul(&premul, w_u, h_u, 36, 36);
        return Some(TrayPixmap {
            width: bmp.width,
            height: bmp.height,
            premul_rgba: bmp.rgba,
        });
    }

    Some(TrayPixmap {
        width: w_u,
        height: h_u,
        premul_rgba: premul,
    })
}

async fn fetch_dbusmenu_layout(
    conn: &Connection,
    bus_name: &str,
    menu_path: &str,
) -> Option<Vec<TrayMenuNode>> {
    let _ = conn
        .call_method(
            Some(bus_name),
            menu_path,
            Some("com.canonical.dbusmenu"),
            "AboutToShow",
            &0i32,
        )
        .await;

    let reply = conn
        .call_method(
            Some(bus_name),
            menu_path,
            Some("com.canonical.dbusmenu"),
            "GetLayout",
            &(0i32, 3i32, Vec::<&str>::new()),
        )
        .await
        .ok()?;

    let (_, root_val): (u32, OwnedValue) = reply.body().deserialize().ok()?;
    let mut out = Vec::new();
    flatten_menu_value(&root_val, 0, true, &mut out);
    Some(out)
}

fn flatten_menu_value(val: &Value<'_>, depth: u8, is_root: bool, out: &mut Vec<TrayMenuNode>) {
    let Ok(struct_ref) = <&zbus::zvariant::Structure<'_>>::try_from(val) else {
        return;
    };
    let fields = struct_ref.fields();
    if fields.len() < 3 {
        return;
    }
    let id = i32::try_from(&fields[0]).unwrap_or(0);
    let props = <HashMap<String, Value<'_>>>::try_from(fields[1].clone()).unwrap_or_default();

    let visible = props
        .get("visible")
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(true);
    if !is_root && !visible {
        return;
    }

    let enabled = props
        .get("enabled")
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(true);
    let item_type = props
        .get("type")
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or("");
    let raw_label = props
        .get("label")
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or("");
    let is_separator = item_type == "separator";

    let toggle_type = props
        .get("toggle-type")
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or("");
    let toggle_state = props
        .get("toggle-state")
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    let checked = if toggle_type == "checkmark" || toggle_type == "radio" {
        Some(toggle_state == 1)
    } else {
        None
    };

    if !is_root && (is_separator || !raw_label.is_empty()) {
        out.push(TrayMenuNode {
            id,
            label: clean_mnemonic(raw_label),
            enabled,
            is_separator,
            checked,
            depth: depth.saturating_sub(1),
        });
    }

    if let Value::Array(children) = &fields[2] {
        for child in children.iter() {
            flatten_menu_value(child, depth + if is_root { 0 } else { 1 }, false, out);
        }
    }
}

fn clean_mnemonic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                out.push('_');
                let _ = chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_sni_service(service: &str, sender: &str) -> Option<(String, String)> {
    let trimmed = service.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        if sender.is_empty() {
            return None;
        }
        return Some((sender.to_string(), trimmed.to_string()));
    }
    if let Some((bus, rest)) = trimmed.split_once('/') {
        return Some((bus.to_string(), format!("/{rest}")));
    }
    Some((trimmed.to_string(), "/StatusNotifierItem".to_string()))
}

fn split_key(key: &str) -> Option<(&str, &str)> {
    let idx = key.find('/')?;
    Some((&key[..idx], &key[idx..]))
}
