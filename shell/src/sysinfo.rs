#![allow(dead_code)]

use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use serde_json::Value;
use smithay_client_toolkit::reexports::calloop::channel as calloop_channel;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub active: bool,
    pub ssid: String,
    pub signal: u8,
    pub security: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub mac: String,
    pub name: String,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaStatus {
    pub playing: bool,
    pub player: String,
    pub artist: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemSnapshot {
    pub wifi_available: bool,
    pub wifi_enabled: bool,
    pub wifi_ssid: String,
    pub wifi_signal: u8,
    pub wifi_networks: Vec<WifiNetwork>,
    pub bt_available: bool,
    pub bt_powered: bool,
    pub bt_devices: Vec<BluetoothDevice>,
    pub brightness_pct: u8,
    pub volume_pct: u8,
    pub volume_muted: bool,
    pub mic_muted: bool,
    pub night_light_on: bool,
    pub caffeine_on: bool,
    pub power_profile: String,
    pub kbd_led_level: String,
    pub battery_limit_pct: Option<u8>,
    pub display_name: String,
    pub display_mode: String,
    pub display_hz: u32,
    pub mode_60: Option<String>,
    pub mode_120: Option<String>,
    pub media: Option<MediaStatus>,
}

impl Default for SystemSnapshot {
    fn default() -> Self {
        Self {
            wifi_available: true,
            wifi_enabled: false,
            wifi_ssid: String::new(),
            wifi_signal: 0,
            wifi_networks: Vec::new(),
            bt_available: true,
            bt_powered: false,
            bt_devices: Vec::new(),
            brightness_pct: 100,
            volume_pct: 70,
            volume_muted: false,
            mic_muted: false,
            night_light_on: false,
            caffeine_on: false,
            power_profile: "Balanced".to_string(),
            kbd_led_level: "High".to_string(),
            battery_limit_pct: None,
            display_name: "eDP-1".to_string(),
            display_mode: "1920x1080".to_string(),
            display_hz: 120,
            mode_60: None,
            mode_120: None,
            media: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum SysEvent {
    Snapshot(SystemSnapshot),
    Banner(String),
}

#[derive(Debug, Clone)]
pub enum SysCmd {
    RefreshAll { scan_wifi: bool },
    RefreshQuick,
    ToggleWifi,
    ConnectWifi(String),
    ToggleBluetooth,
    ToggleBluetoothDevice { mac: String, currently_connected: bool },
    ToggleNightLight,
    ToggleCaffeine,
    ToggleMicMute,
    SetBrightness(u8),
    SetVolume(u8),
    SetPowerProfile(String),
    ToggleBatteryLimit80,
    CycleKbdLed,
    SetDisplayMode(String),
    MediaPlayPause,
    MediaNext,
    MediaPrev,
    Suspend,
    Reboot,
    Poweroff,
    Shutdown,
}

pub struct SystemController {
    cmd_tx: Sender<SysCmd>,
    pub snapshot: SystemSnapshot,
    rx: Option<calloop_channel::Channel<SysEvent>>,
}

impl SystemController {
    pub fn start() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<SysCmd>();
        let (ev_tx, ev_rx) = calloop_channel::channel::<SysEvent>();

        let _ = thread::Builder::new()
            .name("wayfire-sysinfo".into())
            .spawn(move || worker_loop(cmd_rx, ev_tx));

        let _ = cmd_tx.send(SysCmd::RefreshQuick);

        Self {
            cmd_tx,
            snapshot: SystemSnapshot::default(),
            rx: Some(ev_rx),
        }
    }

    pub fn take_rx(&mut self) -> Option<calloop_channel::Channel<SysEvent>> {
        self.rx.take()
    }

    pub fn send(&self, cmd: SysCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn refresh_all(&self, scan_wifi: bool) {
        self.send(SysCmd::RefreshAll { scan_wifi });
    }

    pub fn refresh_quick(&self) {
        self.send(SysCmd::RefreshQuick);
    }

    pub fn shutdown(&self) {
        self.send(SysCmd::Shutdown);
    }
}

fn worker_loop(cmd_rx: Receiver<SysCmd>, ev_tx: calloop_channel::Sender<SysEvent>) {
    let mut state = collect_snapshot(false, false);
    let _ = ev_tx.send(SysEvent::Snapshot(state.clone()));
    let mut caffeine_child: Option<Child> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        let mut need_full = false;
        let mut scan_wifi = false;
        match cmd {
            SysCmd::Shutdown => break,
            SysCmd::RefreshQuick => {
                refresh_quick_into(&mut state, caffeine_child.is_some());
                let _ = ev_tx.send(SysEvent::Snapshot(state.clone()));
                continue;
            }
            SysCmd::RefreshAll { scan_wifi: sw } => {
                need_full = true;
                scan_wifi = sw;
            }
            SysCmd::ToggleWifi => {
                let target = if state.wifi_enabled { "off" } else { "on" };
                let _ = run_cmd("nmcli", &["radio", "wifi", target]);
                state.wifi_enabled = !state.wifi_enabled;
                if !state.wifi_enabled {
                    state.wifi_ssid.clear();
                    state.wifi_signal = 0;
                    state.wifi_networks.clear();
                } else {
                    need_full = true;
                }
            }
            SysCmd::ConnectWifi(ssid) => {
                let _ = ev_tx.send(SysEvent::Banner(format!("Подключение к {ssid}...")));
                match run_cmd("nmcli", &["dev", "wifi", "connect", &ssid]) {
                    Some((true, _)) => {
                        let _ = ev_tx.send(SysEvent::Banner(format!("Wi-Fi подключен: {ssid}")));
                    }
                    _ => {
                        let _ = ev_tx.send(SysEvent::Banner(format!(
                            "Не удалось подключиться к {ssid} (требуется сохранённый пароль)"
                        )));
                    }
                }
                need_full = true;
            }
            SysCmd::ToggleBluetooth => {
                let target = if state.bt_powered { "off" } else { "on" };
                let _ = run_cmd("bluetoothctl", &["power", target]);
                state.bt_powered = !state.bt_powered;
                need_full = true;
            }
            SysCmd::ToggleBluetoothDevice {
                mac,
                currently_connected,
            } => {
                let verb = if currently_connected {
                    "disconnect"
                } else {
                    "connect"
                };
                let _ = ev_tx.send(SysEvent::Banner(if currently_connected {
                    "Отключение устройства Bluetooth...".to_string()
                } else {
                    "Подключение к Bluetooth...".to_string()
                }));
                let _ = run_cmd("bluetoothctl", &[verb, &mac]);
                need_full = true;
            }
            SysCmd::ToggleNightLight => {
                if is_process_running("wlsunset") {
                    let _ = run_cmd("pkill", &["-x", "wlsunset"]);
                    state.night_light_on = false;
                } else {
                    let _ = spawn_detached("wlsunset", &["-t", "4200", "-T", "6500"]);
                    state.night_light_on = true;
                }
            }
            SysCmd::ToggleCaffeine => {
                if let Some(mut ch) = caffeine_child.take() {
                    let _ = ch.kill();
                    let _ = ch.wait();
                    state.caffeine_on = false;
                } else if let Ok(child) = Command::new("systemd-inhibit")
                    .args([
                        "--what=idle:sleep",
                        "--who=Wayfire Glass",
                        "--why=Caffeine Mode",
                        "sleep",
                        "infinity",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    caffeine_child = Some(child);
                    state.caffeine_on = true;
                }
            }
            SysCmd::ToggleMicMute => {
                let _ = run_cmd("wpctl", &["set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"]);
                refresh_audio_into(&mut state);
            }
            SysCmd::SetBrightness(pct) => {
                let clamped = pct.clamp(5, 100);
                let _ = run_cmd("brightnessctl", &["set", &format!("{clamped}%")]);
                state.brightness_pct = clamped;
            }
            SysCmd::SetVolume(pct) => {
                let clamped = pct.clamp(0, 100);
                let _ = run_cmd("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{clamped}%")]);
                refresh_audio_into(&mut state);
            }
            SysCmd::SetPowerProfile(prof) => {
                if cmd_exists("asusctl") {
                    let _ = run_cmd("asusctl", &["profile", "set", &prof]);
                } else if cmd_exists("powerprofilesctl") {
                    let _ = run_cmd("powerprofilesctl", &["set", &prof.to_lowercase()]);
                }
                state.power_profile = prof;
            }
            SysCmd::ToggleBatteryLimit80 => {
                if cmd_exists("asusctl") {
                    let next = if state.battery_limit_pct == Some(80) {
                        100
                    } else {
                        80
                    };
                    let _ = run_cmd("asusctl", &["battery", "limit", &next.to_string()]);
                    state.battery_limit_pct = Some(next);
                }
            }
            SysCmd::CycleKbdLed => {
                if cmd_exists("asusctl") {
                    let _ = run_cmd("asusctl", &["leds", "next"]);
                    if let Some((true, out)) = run_cmd("asusctl", &["leds", "get"]) {
                        if let Some(lvl) = out.split_whitespace().last() {
                            state.kbd_led_level = lvl.to_string();
                        }
                    }
                }
            }
            SysCmd::SetDisplayMode(mode) => {
                if !state.display_name.is_empty() {
                    let _ = run_cmd("wlr-randr", &["--output", &state.display_name, "--mode", &mode]);
                    refresh_display_into(&mut state);
                }
            }
            SysCmd::MediaPlayPause => {
                let _ = run_cmd("playerctl", &["play-pause"]);
                state.media = read_media();
            }
            SysCmd::MediaNext => {
                let _ = run_cmd("playerctl", &["next"]);
                state.media = read_media();
            }
            SysCmd::MediaPrev => {
                let _ = run_cmd("playerctl", &["previous"]);
                state.media = read_media();
            }
            SysCmd::Suspend => {
                let _ = spawn_detached("systemctl", &["suspend"]);
            }
            SysCmd::Reboot => {
                let _ = spawn_detached("systemctl", &["reboot"]);
            }
            SysCmd::Poweroff => {
                let _ = spawn_detached("systemctl", &["poweroff"]);
            }
        }

        if need_full {
            state = collect_snapshot(scan_wifi, caffeine_child.is_some());
        }
        let _ = ev_tx.send(SysEvent::Snapshot(state.clone()));
    }

    if let Some(mut ch) = caffeine_child.take() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
}

fn collect_snapshot(scan_wifi: bool, caffeine_on: bool) -> SystemSnapshot {
    let mut s = SystemSnapshot {
        caffeine_on,
        ..Default::default()
    };

    refresh_quick_into(&mut s, caffeine_on);

    // Wi-Fi list
    if s.wifi_enabled {
        let args = if scan_wifi {
            vec!["-t", "-f", "ACTIVE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list", "--rescan", "yes"]
        } else {
            vec!["-t", "-f", "ACTIVE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list", "--rescan", "no"]
        };
        if let Some((true, out)) = run_cmd("nmcli", &args) {
            s.wifi_networks = parse_wifi_list(&out);
            if let Some(active) = s.wifi_networks.iter().find(|n| n.active) {
                s.wifi_ssid = active.ssid.clone();
                s.wifi_signal = active.signal;
            }
        }
    }

    // Bluetooth
    if let Some((ok, show_out)) = run_cmd("bluetoothctl", &["show"]) {
        s.bt_available = ok;
        s.bt_powered = show_out.lines().any(|l| l.trim() == "Powered: yes");
        if s.bt_powered {
            if let Some((true, dev_out)) = run_cmd("bluetoothctl", &["devices", "Paired"]) {
                let mut devices = Vec::new();
                for line in dev_out.lines() {
                    if let Some(rest) = line.strip_prefix("Device ") {
                        if let Some((mac, name)) = rest.split_once(' ') {
                            let connected = run_cmd("bluetoothctl", &["info", mac])
                                .is_some_and(|(iok, info)| {
                                    iok && info.lines().any(|il| il.trim() == "Connected: yes")
                                });
                            devices.push(BluetoothDevice {
                                mac: mac.to_string(),
                                name: name.trim().to_string(),
                                connected,
                            });
                        }
                    }
                }
                devices.sort_by(|a, b| b.connected.cmp(&a.connected).then_with(|| a.name.cmp(&b.name)));
                s.bt_devices = devices;
            }
        }
    } else {
        s.bt_available = false;
    }

    // Power profile & battery limit
    if cmd_exists("asusctl") {
        if let Some((true, out)) = run_cmd("asusctl", &["profile", "get"]) {
            if let Some(prof) = out
                .lines()
                .find(|l| l.contains("Active profile"))
                .and_then(|l| l.split_whitespace().last())
            {
                s.power_profile = prof.to_string();
            }
        }
        if let Some((true, out)) = run_cmd("asusctl", &["battery", "info"]) {
            for tok in out.split_whitespace() {
                if let Some(num) = tok.strip_suffix('%') {
                    if let Ok(v) = num.parse::<u8>() {
                        s.battery_limit_pct = Some(v);
                    }
                }
            }
        }
        if let Some((true, out)) = run_cmd("asusctl", &["leds", "get"]) {
            if let Some(lvl) = out.split_whitespace().last() {
                s.kbd_led_level = lvl.to_string();
            }
        }
    } else if cmd_exists("powerprofilesctl") {
        if let Some((true, out)) = run_cmd("powerprofilesctl", &["get"]) {
            let clean = out.trim();
            if !clean.is_empty() {
                s.power_profile = clean.to_string();
            }
        }
    }

    refresh_display_into(&mut s);
    s
}

fn refresh_quick_into(s: &mut SystemSnapshot, caffeine_on: bool) {
    s.caffeine_on = caffeine_on;
    s.night_light_on = is_process_running("wlsunset");

    if let Some((ok, out)) = run_cmd("nmcli", &["radio", "wifi"]) {
        s.wifi_available = ok;
        s.wifi_enabled = out.trim() == "enabled";
        if s.wifi_enabled {
            if let Some((true, active_out)) =
                run_cmd("nmcli", &["-t", "-f", "ACTIVE,SSID,SIGNAL", "dev", "wifi", "list", "--rescan", "no"])
            {
                let parsed = parse_wifi_list(&active_out);
                if let Some(act) = parsed.into_iter().find(|n| n.active) {
                    s.wifi_ssid = act.ssid;
                    s.wifi_signal = act.signal;
                } else {
                    s.wifi_ssid.clear();
                    s.wifi_signal = 0;
                }
            }
        } else {
            s.wifi_ssid.clear();
            s.wifi_signal = 0;
        }
    } else {
        s.wifi_available = false;
    }

    if let Some((true, b_out)) = run_cmd("brightnessctl", &["-m"]) {
        if let Some(pct) = parse_brightness_line(&b_out) {
            s.brightness_pct = pct;
        }
    }

    refresh_audio_into(s);
    s.media = read_media();
}

fn refresh_audio_into(s: &mut SystemSnapshot) {
    if let Some((true, out)) = run_cmd("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        s.volume_muted = out.contains("[MUTED]");
        if let Some(v) = out.split_whitespace().find_map(|t| t.parse::<f32>().ok()) {
            s.volume_pct = (v * 100.0).round().clamp(0.0, 150.0) as u8;
        }
    }
    if let Some((true, out)) = run_cmd("wpctl", &["get-volume", "@DEFAULT_AUDIO_SOURCE@"]) {
        s.mic_muted = out.contains("[MUTED]");
    }
}

fn refresh_display_into(s: &mut SystemSnapshot) {
    if let Some((true, json_str)) = run_cmd("wlr-randr", &["--json"]) {
        if let Some((name, mode_str, hz, m60, m120)) = parse_wlr_randr_json(&json_str) {
            s.display_name = name;
            s.display_mode = mode_str;
            s.display_hz = hz;
            s.mode_60 = m60;
            s.mode_120 = m120;
        }
    }
}

fn read_media() -> Option<MediaStatus> {
    let (ok, out) = run_cmd(
        "playerctl",
        &["metadata", "--format", "{{status}}|{{playerName}}|{{artist}}|{{title}}"],
    )?;
    if !ok {
        return None;
    }
    parse_playerctl_line(&out)
}

fn run_cmd(prog: &str, args: &[&str]) -> Option<(bool, String)> {
    let out = Command::new(prog)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    Some((out.status.success(), text))
}

fn spawn_detached(prog: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to spawn {prog}: {e}"))
}

fn is_process_running(name: &str) -> bool {
    Command::new("pgrep")
        .args(["-x", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn cmd_exists(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn parse_wifi_list(raw: &str) -> Vec<WifiNetwork> {
    let mut out: Vec<WifiNetwork> = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let parts: Vec<&str> = t.split(':').collect();
        if parts.len() < 3 {
            continue;
        }
        let active = parts[0].eq_ignore_ascii_case("yes") || parts[0].eq_ignore_ascii_case("да");
        let ssid = parts[1].trim().to_string();
        if ssid.is_empty() {
            continue;
        }
        let signal = parts[2].trim().parse::<u8>().unwrap_or(0).min(100);
        let security = parts.get(3).map(|s| s.trim().to_string()).unwrap_or_default();

        if let Some(existing) = out.iter_mut().find(|n| n.ssid == ssid) {
            if active || (!existing.active && signal > existing.signal) {
                existing.active = existing.active || active;
                existing.signal = existing.signal.max(signal);
            }
        } else {
            out.push(WifiNetwork {
                active,
                ssid,
                signal,
                security,
            });
        }
    }
    out.sort_by(|a, b| b.active.cmp(&a.active).then_with(|| b.signal.cmp(&a.signal)));
    out.truncate(10);
    out
}

pub fn parse_brightness_line(raw: &str) -> Option<u8> {
    let pct_field = raw.split(',').nth(3)?;
    pct_field.trim().strip_suffix('%')?.parse::<u8>().ok().map(|v| v.min(100))
}

pub fn parse_playerctl_line(raw: &str) -> Option<MediaStatus> {
    let line = raw.lines().next()?.trim();
    let mut parts = line.splitn(4, '|');
    let status = parts.next()?.trim();
    let player = parts.next().unwrap_or("").trim().to_string();
    let artist = parts.next().unwrap_or("").trim().to_string();
    let title = parts.next().unwrap_or("").trim().to_string();
    if title.is_empty() && artist.is_empty() {
        return None;
    }
    Some(MediaStatus {
        playing: status.eq_ignore_ascii_case("Playing"),
        player,
        artist,
        title,
    })
}

pub fn parse_wlr_randr_json(raw: &str) -> Option<(String, String, u32, Option<String>, Option<String>)> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let outputs = val.as_array()?;
    let out = outputs
        .iter()
        .find(|o| o.get("enabled").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| outputs.first())?;
    let name = out.get("name")?.as_str()?.to_string();
    let modes = out.get("modes")?.as_array()?;

    let mut cur_w = 1920u64;
    let mut cur_h = 1080u64;
    let mut cur_hz = 60u32;
    for m in modes {
        if m.get("current").and_then(|v| v.as_bool()) == Some(true) {
            cur_w = m.get("width").and_then(|v| v.as_u64()).unwrap_or(1920);
            cur_h = m.get("height").and_then(|v| v.as_u64()).unwrap_or(1080);
            cur_hz = m
                .get("refresh")
                .and_then(|v| v.as_f64())
                .map(|r| r.round() as u32)
                .unwrap_or(60);
            break;
        }
    }

    let mut mode_60 = None;
    let mut mode_120 = None;
    for m in modes {
        let w = m.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
        let h = m.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
        if w != cur_w || h != cur_h {
            continue;
        }
        if let Some(hz_f) = m.get("refresh").and_then(|v| v.as_f64()) {
            let hz_round = hz_f.round() as u32;
            let spec = format!("{w}x{h}@{hz_f:.6}Hz");
            if (58..=62).contains(&hz_round) && mode_60.is_none() {
                mode_60 = Some(spec);
            } else if hz_round >= 115 && mode_120.is_none() {
                mode_120 = Some(spec);
            }
        }
    }

    Some((name, format!("{cur_w}×{cur_h}"), cur_hz, mode_60, mode_120))
}

pub fn query_cliphist(filter: &str, limit: usize) -> Vec<(String, String)> {
    let Some((true, out)) = run_cmd("cliphist", &["list"]) else {
        return Vec::new();
    };
    let q = filter.trim().to_lowercase();
    let mut res = Vec::new();
    for line in out.lines() {
        let Some((id, preview)) = line.split_once('\t') else {
            continue;
        };
        let p = preview.trim();
        if p.is_empty() || (!q.is_empty() && !p.to_lowercase().contains(&q)) {
            continue;
        }
        res.push((id.trim().to_string(), p.to_string()));
        if res.len() >= limit {
            break;
        }
    }
    res
}

pub fn copy_cliphist_id(id: &str) {
    if let Ok(decoded) = Command::new("cliphist")
        .args(["decode", id])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if decoded.status.success() {
            if let Ok(mut child) = Command::new("wl-copy")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    use std::io::Write;
                    let _ = stdin.write_all(&decoded.stdout);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wifi_and_brightness_and_playerctl() {
        let wifi = parse_wifi_list("да:TPLink AH_5G:77:WPA2\nнет:Other:42:WPA2\nнет::60:WPA2\n");
        assert_eq!(wifi.len(), 2);
        assert!(wifi[0].active);
        assert_eq!(wifi[0].ssid, "TPLink AH_5G");
        assert_eq!(wifi[0].signal, 77);

        assert_eq!(parse_brightness_line("amdgpu_bl1,backlight,65535,84%,65535"), Some(84));

        let m = parse_playerctl_line("Playing|firefox|dem6nbaby|ARLEKIN 40 000").unwrap();
        assert!(m.playing);
        assert_eq!(m.artist, "dem6nbaby");
        assert_eq!(m.title, "ARLEKIN 40 000");
    }

    #[test]
    fn parses_wlr_randr_json() {
        let sample = r#"[{"name":"eDP-1","enabled":true,"modes":[{"width":1920,"height":1080,"refresh":120.001999,"current":true},{"width":1920,"height":1080,"refresh":60.007,"current":false}]}]"#;
        let (_, mode, hz, m60, m120) = parse_wlr_randr_json(sample).unwrap();
        assert_eq!(mode, "1920×1080");
        assert_eq!(hz, 120);
        assert!(m60.is_some());
        assert!(m120.is_some());
    }
}
