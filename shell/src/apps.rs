#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct DesktopApp {
    pub desktop_id: String,
    pub name: String,
    pub generic_name: String,
    pub exec: String,
    pub icon_name: String,
    pub wm_class: String,
    pub terminal: bool,
    pub categories: String,
}

#[derive(Debug, Clone)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8 pixel buffer ready for wgpu upload.
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
struct ThemeDir {
    rel_path: String,
    size: u32,
    scale: u32,
    scalable: bool,
    is_apps: bool,
}

#[derive(Debug, Clone)]
struct ParsedTheme {
    roots: Vec<PathBuf>,
    dirs: Vec<ThemeDir>,
    inherits: Vec<String>,
}

pub struct AppRegistry {
    pub apps: Vec<DesktopApp>,
    theme_chain: Vec<ParsedTheme>,
    icon_path_cache: HashMap<String, Option<PathBuf>>,
}

impl AppRegistry {
    pub fn load() -> Self {
        let apps = scan_desktop_apps();
        let active_theme = detect_user_icon_theme();
        let theme_chain = build_theme_chain(&active_theme);

        Self {
            apps,
            theme_chain,
            icon_path_cache: HashMap::new(),
        }
    }

    pub fn find_by_app_id(&self, app_id: &str) -> Option<&DesktopApp> {
        if app_id.is_empty() {
            return None;
        }
        let needle = app_id.to_lowercase();
        let needle_base = needle.rsplit('.').next().unwrap_or(&needle);

        self.apps
            .iter()
            .find(|a| a.desktop_id.eq_ignore_ascii_case(&needle))
            .or_else(|| {
                self.apps
                    .iter()
                    .find(|a| !a.wm_class.is_empty() && a.wm_class.eq_ignore_ascii_case(&needle))
            })
            .or_else(|| {
                self.apps.iter().find(|a| {
                    let id_base = a.desktop_id.rsplit('.').next().unwrap_or(&a.desktop_id);
                    id_base.eq_ignore_ascii_case(needle_base)
                        || exec_binary_name(&a.exec).eq_ignore_ascii_case(needle_base)
                })
            })
            .or_else(|| {
                self.apps.iter().find(|a| {
                    a.desktop_id.to_lowercase().contains(&needle)
                        || a.name.to_lowercase() == needle
                })
            })
    }

    /// Resolve the original icon file path from the active system icon theme using the
    /// exact `Icon=` field from `.desktop` without substituting macOS equivalents.
    pub fn resolve_icon_path(&mut self, icon_name: &str, target_px: u32) -> Option<PathBuf> {
        if icon_name.is_empty() {
            return None;
        }

        if let Some(cached) = self.icon_path_cache.get(icon_name) {
            return cached.clone();
        }

        let resolved = self.resolve_icon_path_uncached(icon_name, target_px);
        self.icon_path_cache
            .insert(icon_name.to_string(), resolved.clone());
        resolved
    }

    fn resolve_icon_path_uncached(&self, icon_name: &str, target_px: u32) -> Option<PathBuf> {
        let direct = Path::new(icon_name);
        if direct.is_absolute() && direct.is_file() {
            return Some(direct.to_path_buf());
        }

        // Strip trailing .png/.svg/.xpm if a desktop file specifies an extension in theme lookup.
        let stem = icon_name
            .strip_suffix(".svg")
            .or_else(|| icon_name.strip_suffix(".png"))
            .or_else(|| icon_name.strip_suffix(".xpm"))
            .unwrap_or(icon_name);

        for theme in &self.theme_chain {
            if let Some(found) = find_best_in_theme(theme, stem, target_px) {
                return Some(found);
            }
        }

        // Standard fallback in /usr/share/pixmaps and ~/.local/share/pixmaps
        for base in pixmap_roots() {
            for ext in ["svg", "png"] {
                let candidate = base.join(format!("{stem}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            if direct.is_file() {
                return Some(direct.to_path_buf());
            }
        }

        None
    }

    /// Load and rasterize/resize the original icon at high resolution (`target_px` x `target_px`).
    /// GPU texture caching happens inside RenderContext so no duplicate CPU pixel buffers are retained.
    pub fn get_icon_bitmap(&mut self, icon_name: &str, app_label: &str, target_px: u32) -> IconBitmap {
        self.resolve_icon_path(icon_name, target_px)
            .and_then(|path| load_icon_from_path(&path, target_px))
            .unwrap_or_else(|| fallback_monogram_icon(app_label, target_px))
    }

    /// Resolve an icon for StatusNotifierItem tray entries, checking a custom `IconThemePath` first
    /// (used by Electron, Steam, Discord, Qt) before falling back to the user's system icon theme.
    pub fn get_tray_icon_bitmap(
        &mut self,
        icon_name: &str,
        theme_path: Option<&str>,
        fallback_label: &str,
        target_px: u32,
    ) -> IconBitmap {
        if !icon_name.is_empty() {
            if let Some(dir) = theme_path.filter(|s| !s.is_empty()) {
                if let Some(path) = find_icon_in_dir(Path::new(dir), icon_name, 0) {
                    if let Some(bmp) = load_icon_from_path(&path, target_px) {
                        return bmp;
                    }
                }
            }
            if let Some(path) = self.resolve_icon_path(icon_name, target_px) {
                if let Some(bmp) = load_icon_from_path(&path, target_px) {
                    return bmp;
                }
            }
        }
        fallback_monogram_icon(fallback_label, target_px)
    }

    pub fn launch_app(app: &DesktopApp) {
        let mut tokens = split_exec_tokens(&app.exec);
        if tokens.is_empty() {
            return;
        }

        // Remove freedesktop Exec field codes (%f, %F, %u, %U, %i, %c, %k, etc.).
        tokens.retain(|t| !matches!(t.as_str(), "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%i" | "%c" | "%k" | "%v" | "%m"));
        if tokens.is_empty() {
            return;
        }

        let (prog, args): (String, Vec<String>) = if app.terminal {
            ("kitty".to_string(), tokens)
        } else {
            let p = tokens.remove(0);
            (p, tokens)
        };

        let mut cmd = Command::new(&prog);
        cmd.args(&args)
            .env_remove("VK_ICD_FILENAMES")
            .env_remove("VK_DRIVER_FILES")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        unsafe {
            cmd.pre_exec(|| {
                // Start in its own session so shell exit never terminates launched apps.
                let _ = set_new_session();
                Ok(())
            });
        }

        let _ = cmd.spawn();
    }
}

unsafe fn set_new_session() -> i32 {
    extern "C" {
        fn setsid() -> i32;
    }
    setsid()
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn desktop_search_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    vec![
        home.join(".local/share/applications"),
        home.join(".local/share/flatpak/exports/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
    ]
}

fn icon_search_roots() -> Vec<PathBuf> {
    let home = home_dir();
    vec![
        home.join(".local/share/icons"),
        home.join(".icons"),
        PathBuf::from("/usr/local/share/icons"),
        PathBuf::from("/usr/share/icons"),
    ]
}

fn pixmap_roots() -> Vec<PathBuf> {
    let home = home_dir();
    vec![
        home.join(".local/share/pixmaps"),
        PathBuf::from("/usr/local/share/pixmaps"),
        PathBuf::from("/usr/share/pixmaps"),
    ]
}

fn detect_user_icon_theme() -> String {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));

    for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
        if let Ok(text) = fs::read_to_string(config.join(rel)) {
            for line in text.lines() {
                let line = line.trim();
                if let Some(val) = line.strip_prefix("gtk-icon-theme-name=") {
                    let clean = val.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        return clean.to_string();
                    }
                }
            }
        }
    }

    if let Ok(text) = fs::read_to_string(config.join("kdeglobals")) {
        let mut in_icons = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_icons = line == "[Icons]";
                continue;
            }
            if in_icons {
                if let Some(val) = line.strip_prefix("Theme=") {
                    let clean = val.trim();
                    if !clean.is_empty() {
                        return clean.to_string();
                    }
                }
            }
        }
    }

    "hicolor".to_string()
}

fn build_theme_chain(start_theme: &str) -> Vec<ParsedTheme> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut result = Vec::new();

    queue.push_back(start_theme.to_string());
    while let Some(name) = queue.pop_front() {
        if name.is_empty() || !visited.insert(name.clone()) {
            continue;
        }
        if let Some(parsed) = parse_theme(&name) {
            for parent in &parsed.inherits {
                if !visited.contains(parent) {
                    queue.push_back(parent.clone());
                }
            }
            result.push(parsed);
        }
    }

    if !visited.contains("hicolor") {
        if let Some(hicolor) = parse_theme("hicolor") {
            result.push(hicolor);
        }
    }

    // Extra system icon theme fallbacks after hicolor so original icons still resolve
    // cleanly if the user's primary theme omits system or third-party app icons.
    for fallback in ["breeze", "Papirus", "Adwaita"] {
        if !visited.contains(fallback) && visited.insert(fallback.to_string()) {
            if let Some(parsed) = parse_theme(fallback) {
                result.push(parsed);
            }
        }
    }

    result
}

fn parse_theme(theme_name: &str) -> Option<ParsedTheme> {
    let mut roots = Vec::new();
    for base in icon_search_roots() {
        let candidate = base.join(theme_name);
        if candidate.is_dir() {
            roots.push(candidate);
        }
    }
    if roots.is_empty() {
        return None;
    }

    let mut inherits = Vec::new();
    let mut dirs = Vec::new();

    for root in &roots {
        let index = root.join("index.theme");
        let Ok(content) = fs::read_to_string(index) else {
            continue;
        };

        let mut current_section = String::new();
        let mut dir_order: Vec<String> = Vec::new();
        let mut dir_props: HashMap<String, ThemeDir> = HashMap::new();

        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                current_section = line[1..line.len() - 1].to_string();
                if current_section != "Icon Theme" && !dir_props.contains_key(&current_section) {
                    dir_props.insert(
                        current_section.clone(),
                        ThemeDir {
                            rel_path: current_section.clone(),
                            size: 48,
                            scale: 1,
                            scalable: false,
                            is_apps: current_section.contains("apps")
                                || current_section.contains("categories"),
                        },
                    );
                }
                continue;
            }

            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();

            if current_section == "Icon Theme" {
                if key == "Inherits" {
                    for parent in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if !inherits.iter().any(|p| p == parent) {
                            inherits.push(parent.to_string());
                        }
                    }
                } else if key == "Directories" || key == "ScaledDirectories" {
                    for d in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        dir_order.push(d.to_string());
                    }
                }
            } else if let Some(entry) = dir_props.get_mut(&current_section) {
                match key {
                    "Size" => {
                        if let Ok(sz) = val.parse::<u32>() {
                            entry.size = sz;
                        }
                    }
                    "Scale" => {
                        if let Ok(sc) = val.parse::<u32>() {
                            entry.scale = sc.max(1);
                        }
                    }
                    "Type" => {
                        entry.scalable = val.eq_ignore_ascii_case("Scalable");
                    }
                    "Context" => {
                        if val.eq_ignore_ascii_case("Applications") {
                            entry.is_apps = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        for d in dir_order {
            if let Some(entry) = dir_props.remove(&d) {
                dirs.push(entry);
            }
        }
        for (_, entry) in dir_props {
            dirs.push(entry);
        }
        if !dirs.is_empty() {
            break;
        }
    }

    if dirs.is_empty() {
        for (rel, size, scale, scalable) in [
            ("scalable/apps", 128, 1, true),
            ("apps/scalable", 128, 1, true),
            ("256x256/apps", 256, 1, false),
            ("128x128/apps", 128, 1, false),
            ("96x96/apps", 96, 1, false),
            ("64x64/apps", 64, 1, false),
            ("48x48/apps", 48, 1, false),
        ] {
            dirs.push(ThemeDir {
                rel_path: rel.to_string(),
                size,
                scale,
                scalable,
                is_apps: true,
            });
        }
    }

    Some(ParsedTheme {
        roots,
        dirs,
        inherits,
    })
}

fn find_best_in_theme(theme: &ParsedTheme, icon_stem: &str, target_px: u32) -> Option<PathBuf> {
    let mut ranked: Vec<(i32, &ThemeDir)> = theme
        .dirs
        .iter()
        .map(|d| {
            let eff = d.size * d.scale;
            let apps_bonus = if d.is_apps { 10_000 } else { 0 };
            let score = if d.scalable {
                apps_bonus + 5_000 + eff as i32
            } else if eff >= target_px {
                apps_bonus + 4_000 - (eff as i32 - target_px as i32)
            } else {
                apps_bonus + eff as i32
            };
            (score, d)
        })
        .collect();

    ranked.sort_by(|a, b| b.0.cmp(&a.0));

    for (_, dir) in ranked {
        for root in &theme.roots {
            let folder = root.join(&dir.rel_path);
            if !folder.is_dir() {
                continue;
            }
            for ext in ["svg", "png"] {
                let path = folder.join(format!("{icon_stem}.{ext}"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }

    None
}

fn scan_desktop_apps() -> Vec<DesktopApp> {
    let mut seen_ids = HashSet::new();
    let mut apps = Vec::new();

    for dir in desktop_search_dirs() {
        if !dir.is_dir() {
            continue;
        }
        collect_desktop_dir(&dir, &dir, &mut seen_ids, &mut apps);
    }

    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

fn collect_desktop_dir(
    root: &Path,
    cur: &Path,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<DesktopApp>,
) {
    let Ok(entries) = fs::read_dir(cur) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_desktop_dir(root, &path, seen_ids, out);
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("desktop") {
            continue;
        }

        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let desktop_id = rel
            .to_string_lossy()
            .trim_end_matches(".desktop")
            .replace('/', "-");
        if !seen_ids.insert(desktop_id.clone()) {
            continue;
        }

        if let Some(app) = parse_desktop_file(&desktop_id, &path) {
            out.push(app);
        }
    }
}

fn parse_desktop_file(desktop_id: &str, path: &Path) -> Option<DesktopApp> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;

    let mut entry_type = String::new();
    let mut name = String::new();
    let mut generic_name = String::new();
    let mut exec = String::new();
    let mut icon_name = String::new();
    let mut wm_class = String::new();
    let mut categories = String::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut terminal = false;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }

        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();

        match key {
            "Type" => entry_type = val.to_string(),
            "Name" => name = val.to_string(),
            "GenericName" => generic_name = val.to_string(),
            "Exec" => exec = val.to_string(),
            "Icon" => icon_name = val.to_string(),
            "StartupWMClass" => wm_class = val.to_string(),
            "Categories" => categories = val.to_string(),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = val.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if entry_type != "Application" || no_display || hidden || name.is_empty() || exec.is_empty() {
        return None;
    }

    Some(DesktopApp {
        desktop_id: desktop_id.to_string(),
        name,
        generic_name,
        exec,
        icon_name,
        wm_class,
        terminal,
        categories,
    })
}

fn exec_binary_name(exec: &str) -> String {
    for tok in split_exec_tokens(exec) {
        if tok.contains('=') || tok == "env" {
            continue;
        }
        return Path::new(&tok)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&tok)
            .to_string();
    }
    String::new()
}

fn split_exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in exec.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn load_icon_from_path(path: &Path, target_px: u32) -> Option<IconBitmap> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();

    if ext == "svg" {
        load_svg_premultiplied(path, target_px)
    } else if ext == "png" {
        load_png_premultiplied(path, target_px)
    } else {
        None
    }
}

fn load_svg_premultiplied(path: &Path, target_px: u32) -> Option<IconBitmap> {
    let bytes = fs::read(path).ok()?;
    let opt = resvg::usvg::Options {
        resources_dir: path.parent().map(Path::to_path_buf),
        ..Default::default()
    };
    let tree = resvg::usvg::Tree::from_data(&bytes, &opt).ok()?;

    let svg_size = tree.size();
    let w = svg_size.width().max(1.0);
    let h = svg_size.height().max(1.0);
    let scale = (target_px as f32 / w).min(target_px as f32 / h);
    let draw_w = w * scale;
    let draw_h = h * scale;
    let tx = (target_px as f32 - draw_w) * 0.5;
    let ty = (target_px as f32 - draw_h) * 0.5;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(target_px, target_px)?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    Some(IconBitmap {
        width: target_px,
        height: target_px,
        rgba: pixmap.take(),
    })
}

fn load_png_premultiplied(path: &Path, target_px: u32) -> Option<IconBitmap> {
    let file = fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(
        png::Transformations::EXPAND
            | png::Transformations::STRIP_16
            | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let src_w = info.width;
    let src_h = info.height;
    let src_len = info.buffer_size();
    let bytes = &buf[..src_len];

    let mut premul = Vec::with_capacity((src_w * src_h * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => {
            for px in bytes.chunks_exact(4) {
                let a = px[3] as f32 / 255.0;
                premul.push((px[0] as f32 * a + 0.5) as u8);
                premul.push((px[1] as f32 * a + 0.5) as u8);
                premul.push((px[2] as f32 * a + 0.5) as u8);
                premul.push(px[3]);
            }
        }
        png::ColorType::Rgb => {
            for px in bytes.chunks_exact(3) {
                premul.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in bytes.chunks_exact(2) {
                let a = px[1] as f32 / 255.0;
                let g = (px[0] as f32 * a + 0.5) as u8;
                premul.extend_from_slice(&[g, g, g, px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in bytes {
                premul.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return load_image_fallback(path, target_px),
    }

    if src_w == target_px && src_h == target_px {
        return Some(IconBitmap {
            width: target_px,
            height: target_px,
            rgba: premul,
        });
    }

    Some(resample_bilinear_premul(
        &premul, src_w, src_h, target_px, target_px,
    ))
}

fn load_image_fallback(path: &Path, target_px: u32) -> Option<IconBitmap> {
    let img = image::open(path).ok()?.into_rgba8();
    let (src_w, src_h) = img.dimensions();
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let raw = img.into_raw();
    let mut premul = Vec::with_capacity(raw.len());
    for px in raw.chunks_exact(4) {
        let a = px[3] as f32 / 255.0;
        premul.push((px[0] as f32 * a + 0.5) as u8);
        premul.push((px[1] as f32 * a + 0.5) as u8);
        premul.push((px[2] as f32 * a + 0.5) as u8);
        premul.push(px[3]);
    }
    if src_w == target_px && src_h == target_px {
        return Some(IconBitmap {
            width: target_px,
            height: target_px,
            rgba: premul,
        });
    }
    Some(resample_bilinear_premul(
        &premul, src_w, src_h, target_px, target_px,
    ))
}

fn find_icon_in_dir(dir: &Path, icon_name: &str, depth: u8) -> Option<PathBuf> {
    if !dir.is_dir() || depth > 3 {
        return None;
    }
    let stem = icon_name
        .strip_suffix(".svg")
        .or_else(|| icon_name.strip_suffix(".png"))
        .unwrap_or(icon_name);
    for ext in ["svg", "png"] {
        let p = dir.join(format!("{stem}.{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(found) = find_icon_in_dir(&p, icon_name, depth + 1) {
                    return Some(found);
                }
            }
        }
    }
    None
}

pub fn resample_premul(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> IconBitmap {
    resample_bilinear_premul(src, src_w, src_h, dst_w, dst_h)
}

fn resample_bilinear_premul(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> IconBitmap {
    let mut dst = vec![0u8; (dst_w * dst_h * 4) as usize];
    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * src_h as f32 / dst_h as f32) - 0.5;
        let y0 = sy.floor().clamp(0.0, (src_h - 1) as f32) as u32;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = (sy - y0 as f32).clamp(0.0, 1.0);

        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * src_w as f32 / dst_w as f32) - 0.5;
            let x0 = sx.floor().clamp(0.0, (src_w - 1) as f32) as u32;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = (sx - x0 as f32).clamp(0.0, 1.0);

            let idx00 = ((y0 * src_w + x0) * 4) as usize;
            let idx10 = ((y0 * src_w + x1) * 4) as usize;
            let idx01 = ((y1 * src_w + x0) * 4) as usize;
            let idx11 = ((y1 * src_w + x1) * 4) as usize;

            let out_idx = ((dy * dst_w + dx) * 4) as usize;
            for c in 0..4 {
                let top = src[idx00 + c] as f32 * (1.0 - fx) + src[idx10 + c] as f32 * fx;
                let bot = src[idx01 + c] as f32 * (1.0 - fx) + src[idx11 + c] as f32 * fx;
                dst[out_idx + c] = (top * (1.0 - fy) + bot * fy + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }

    IconBitmap {
        width: dst_w,
        height: dst_h,
        rgba: dst,
    }
}

fn fallback_monogram_icon(label: &str, size: u32) -> IconBitmap {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let hash = label.bytes().fold(5381u32, |acc, b| acc.wrapping_mul(33).wrapping_add(b as u32));
    let r = 70.0 + (hash & 0x7F) as f32 * 0.9;
    let g = 110.0 + ((hash >> 7) & 0x7F) as f32 * 0.9;
    let b = 175.0 + ((hash >> 14) & 0x3F) as f32;

    let half = size as f32 * 0.5;
    let radius = size as f32 * 0.22;
    let box_half = size as f32 * 0.44 - radius;

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5 - half;
            let fy = y as f32 + 0.5 - half;
            let px = fx.abs() - box_half;
            let py = fy.abs() - box_half;
            let dist = (px.max(0.0).hypot(py.max(0.0))) + px.max(py).min(0.0) - radius;
            let alpha = (0.75 - dist).clamp(0.0, 1.0);
            let shade = 1.0 - (y as f32 / size as f32) * 0.25;

            // Crisp translucent inner diamond emblem & rim so missing icons still look sleek
            let diamond_dist = (fx.abs() + fy.abs()) - size as f32 * 0.22;
            let emblem = (0.75 - diamond_dist).clamp(0.0, 1.0) * 0.72;
            let rim = (1.0 - (dist + 0.9).abs().clamp(0.0, 1.0)) * 0.42;
            let boost = (emblem + rim).min(0.90);

            let cr = (r * shade * (1.0 - boost) + 255.0 * boost) * alpha;
            let cg = (g * shade * (1.0 - boost) + 255.0 * boost) * alpha;
            let cb = (b * shade * (1.0 - boost) + 255.0 * boost) * alpha;

            let idx = ((y * size + x) * 4) as usize;
            rgba[idx] = cr.clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = cg.clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = cb.clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = (255.0 * alpha).clamp(0.0, 255.0) as u8;
        }
    }

    IconBitmap {
        width: size,
        height: size,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_breeze_and_indexed_png_icons() {
        let mut reg = AppRegistry::load();
        let net = reg.resolve_icon_path("preferences-system-network", 34);
        assert!(net.is_some(), "Expected preferences-system-network icon to resolve");
        let path = net.unwrap();
        let bmp = load_icon_from_path(&path, 34);
        assert!(bmp.is_some(), "Expected icon {} to rasterize cleanly", path.display());

        let indexed = Path::new("/usr/share/pixmaps/archlinux-logo.png");
        if indexed.is_file() {
            let png_bmp = load_icon_from_path(indexed, 48);
            assert!(png_bmp.is_some(), "Expected indexed PNG icon to decode cleanly");
        }
    }
}
