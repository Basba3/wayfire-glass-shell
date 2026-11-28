#![allow(dead_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CustomHotkeyConfig {
    pub id: String,
    pub label: String,
    pub command: String,
    #[serde(default)]
    pub icon_name: String,
    pub binding: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetConfig {
    pub id: u32,
    pub name: String,
    pub command: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub font_size: f32,
    pub glass_alpha: f32,
    pub enabled: bool,
}

impl Default for WidgetConfig {
    fn default() -> Self {
        Self {
            id: 1,
            name: "Widget".to_string(),
            command: String::new(),
            x: 40,
            y: 64,
            width: 380,
            height: 220,
            font_size: 13.0,
            glass_alpha: 0.08,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WallpaperConfig {
    pub current_path: Option<String>,
    pub folder: String,
    pub auto_rotate_minutes: u32,
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        let default_folder = home_dir().join("Pictures/Wallpapers");
        Self {
            current_path: None,
            folder: default_folder.to_string_lossy().into_owned(),
            auto_rotate_minutes: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub blur_iterations: i32,
    pub blur_offset: f32,
    pub refraction_strength: f32,
    pub chromatic_aberration: f32,
    pub corner_radius: f32,
    pub tint_alpha: f32,
    pub menubar_height: u32,
    pub dock_icon_size: f32,
    pub dock_magnify: f32,
    pub dock_autohide: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            blur_iterations: 3,
            blur_offset: 2.0,
            refraction_strength: 34.0,
            chromatic_aberration: 0.20,
            corner_radius: 18.0,
            tint_alpha: 0.10,
            menubar_height: 30,
            dock_icon_size: 44.0,
            dock_magnify: 1.46,
            dock_autohide: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimationConfig {
    pub spring_stiffness: f32,
    pub spring_damping: f32,
    pub wayfire_anim_ms: u32,
    pub vswitch_ms: u32,
}

impl Default for AnimationConfig {
    fn default() -> Self {
        Self {
            spring_stiffness: 440.0,
            spring_damping: 34.0,
            wayfire_anim_ms: 250,
            vswitch_ms: 260,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceConfig {
    pub pause_on_fullscreen: bool,
    pub direct_scanout: bool,
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            pause_on_fullscreen: true,
            direct_scanout: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GlassShellConfig {
    pub widgets: Vec<WidgetConfig>,
    pub wallpaper: WallpaperConfig,
    pub appearance: AppearanceConfig,
    pub animations: AnimationConfig,
    pub performance: PerformanceConfig,
    pub system_hotkeys: BTreeMap<String, String>,
    pub custom_hotkeys: Vec<CustomHotkeyConfig>,
}

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn wayfire_ini_path() -> PathBuf {
    env::var_os("WAYFIRE_CONFIG_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config/wayfire.ini"))
}

pub fn shell_config_path() -> PathBuf {
    if let Some(p) = env::var_os("GLASS_SHELL_CONFIG") {
        return PathBuf::from(p);
    }
    home_dir().join(".config/glass-shell/config.toml")
}

pub fn load_shell_config() -> GlassShellConfig {
    let path = shell_config_path();
    let Ok(raw) = fs::read_to_string(path) else {
        return GlassShellConfig::default();
    };
    toml::from_str(&raw).unwrap_or_default()
}

pub fn save_shell_config(cfg: &GlassShellConfig) -> std::io::Result<()> {
    let path = shell_config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = toml::to_string_pretty(cfg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, &body)?;
    fs::rename(&tmp, &path)
}

/// Comment-preserving reader/editor for ~/.config/wayfire.ini.
pub struct IniEditor {
    lines: Vec<String>,
}

impl IniEditor {
    pub fn load(path: &Path) -> Self {
        let content = fs::read_to_string(path).unwrap_or_default();
        let lines = if content.is_empty() {
            Vec::new()
        } else {
            content.lines().map(|l| l.to_string()).collect()
        };
        Self { lines }
    }

    fn section_bounds(&self, section: &str) -> Option<(usize, usize)> {
        let header = format!("[{section}]");
        let start = self.lines.iter().position(|l| l.trim() == header)?;
        let mut end = self.lines.len();
        for (i, line) in self.lines.iter().enumerate().skip(start + 1) {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                end = i;
                break;
            }
        }
        Some((start, end))
    }

    pub fn get(&self, section: &str, key: &str) -> Option<String> {
        let (start, end) = self.section_bounds(section)?;
        for line in &self.lines[start + 1..end] {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                if k.trim() == key {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    }

    pub fn section_pairs(&self, section: &str) -> Vec<(String, String)> {
        let Some((start, end)) = self.section_bounds(section) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for line in &self.lines[start + 1..end] {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                out.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        out
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        let entry = format!("{key} = {value}");
        if let Some((start, end)) = self.section_bounds(section) {
            for i in (start + 1)..end {
                let t = self.lines[i].trim();
                if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
                    continue;
                }
                if let Some((k, _)) = t.split_once('=') {
                    if k.trim() == key {
                        self.lines[i] = entry;
                        return;
                    }
                }
            }
            let mut insert_at = end;
            while insert_at > start + 1 && self.lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            self.lines.insert(insert_at, entry);
        } else {
            if !self.lines.is_empty() && !self.lines.last().is_some_and(|l| l.trim().is_empty()) {
                self.lines.push(String::new());
            }
            self.lines.push(format!("[{section}]"));
            self.lines.push(entry);
        }
    }

    pub fn remove(&mut self, section: &str, key: &str) {
        let Some((start, end)) = self.section_bounds(section) else {
            return;
        };
        for i in ((start + 1)..end).rev() {
            let t = self.lines[i].trim();
            if let Some((k, _)) = t.split_once('=') {
                if k.trim() == key {
                    self.lines.remove(i);
                }
            }
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut body = self.lines.join("\n");
        if !body.ends_with('\n') {
            body.push('\n');
        }
        let tmp = path.with_extension("ini.tmp");
        fs::write(&tmp, body)?;
        fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_defaults_and_widgets() {
        let mut cfg = GlassShellConfig::default();
        cfg.widgets.push(WidgetConfig {
            id: 7,
            name: "Cava".to_string(),
            command: "cava".to_string(),
            x: 60,
            y: 80,
            width: 420,
            height: 200,
            font_size: 13.0,
            glass_alpha: 0.08,
            enabled: true,
        });
        cfg.wallpaper.auto_rotate_minutes = 30;
        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: GlassShellConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.widgets.len(), 1);
        assert_eq!(decoded.widgets[0].command, "cava");
        assert_eq!(decoded.wallpaper.auto_rotate_minutes, 30);
        assert_eq!(decoded.appearance.menubar_height, 30);
    }
}
