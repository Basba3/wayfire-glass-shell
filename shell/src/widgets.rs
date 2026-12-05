#![allow(dead_code)]

use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::{
    Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use vte::{Params, Parser, Perform};

use crate::config::WidgetConfig;
use crate::ipc::{GlassRegion, WayfireIpc};
use crate::render::{
    DrawList, FontWeight, RenderContext, GLASS_ACTIVE_CAPSULE, GLASS_BORDER, GLASS_FILL,
};
use crate::wayland::{SurfaceRole, WaylandAppState};

#[derive(Debug, Clone)]
pub struct WidgetPreset {
    pub slug: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub command: &'static str,
    pub width: u32,
    pub height: u32,
    pub font_size: f32,
}

pub fn widget_presets() -> &'static [WidgetPreset] {
    &[
        WidgetPreset {
            slug: "vis",
            name: "Аудио-визуализатор (cli-visualizer)",
            description: "Спектральный эквалайзер звука через PipeWire/Pulse (vis)",
            command: "vis",
            width: 480,
            height: 200,
            font_size: 12.0,
        },
        WidgetPreset {
            slug: "cava",
            name: "Спектр звука (Cava)",
            description: "Плавный бело-жемчужный аудио-спектр для Liquid Glass",
            command: "cava",
            width: 480,
            height: 180,
            font_size: 12.0,
        },
        WidgetPreset {
            slug: "tty-clock",
            name: "Минималистичные часы (tty-clock)",
            description: "Крупные цифровые часы и дата в стиле терминала",
            command: "tty-clock -c -s",
            width: 340,
            height: 145,
            font_size: 13.0,
        },
        WidgetPreset {
            slug: "btop",
            name: "Монитор системы (btop)",
            description: "CPU, RAM, диски, сеть и список процессов в реальном времени",
            command: "btop",
            width: 640,
            height: 390,
            font_size: 11.5,
        },
        WidgetPreset {
            slug: "fastfetch",
            name: "Информация о системе (fastfetch)",
            description: "Сводка о железе и системе на прозрачной стеклянной панели",
            command: "fastfetch --logo-type small --pipe false",
            width: 600,
            height: 295,
            font_size: 11.0,
        },
        WidgetPreset {
            slug: "calendar",
            name: "Календарь на 3 месяца (cal)",
            description: "Компактный календарь текущего месяца в моноширинном стекле",
            command: "cal -3",
            width: 290,
            height: 180,
            font_size: 12.0,
        },
        WidgetPreset {
            slug: "sensors",
            name: "Температуры и датчики (sensors)",
            description: "Монитор нагрева CPU, GPU и материнской платы в реальном времени",
            command: "watch -n 2 -c sensors",
            width: 440,
            height: 240,
            font_size: 11.5,
        },
        WidgetPreset {
            slug: "df",
            name: "Свободное место на дисках (df -h)",
            description: "Таблица заполнения разделов NVMe/SSD и файловых систем",
            command: "watch -n 5 -c df -h",
            width: 520,
            height: 200,
            font_size: 11.5,
        },
        WidgetPreset {
            slug: "htop",
            name: "Диспетчер задач (htop)",
            description: "Классический монитор загрузки ядер и процессов",
            command: "htop",
            width: 640,
            height: 360,
            font_size: 11.0,
        },
    ]
}

#[derive(Debug, Clone, Copy)]
struct TermCell {
    ch: char,
    fg: [f32; 4],
    bg: Option<[f32; 4]>,
    bold: bool,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: [0.95, 0.96, 0.98, 0.96],
            bg: None,
            bold: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CursorState {
    row: usize,
    col: usize,
    fg_idx: Option<u8>,
    fg_rgb: Option<[f32; 4]>,
    bg_idx: Option<u8>,
    bg_rgb: Option<[f32; 4]>,
    bold: bool,
    dim: bool,
    reverse: bool,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            row: 0,
            col: 0,
            fg_idx: None,
            fg_rgb: None,
            bg_idx: None,
            bg_rgb: None,
            bold: false,
            dim: false,
            reverse: false,
        }
    }
}

struct TermGrid {
    cols: usize,
    rows: usize,
    primary: Vec<TermCell>,
    alt: Vec<TermCell>,
    use_alt: bool,
    cur: CursorState,
    saved_cur: CursorState,
    scroll_top: usize,
    scroll_bottom: usize,
    autowrap: bool,
    palette: [[f32; 4]; 256],
}

impl TermGrid {
    fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(8);
        let rows = rows.max(4);
        let len = cols * rows;
        Self {
            cols,
            rows,
            primary: vec![TermCell::default(); len],
            alt: vec![TermCell::default(); len],
            use_alt: false,
            cur: CursorState::default(),
            saved_cur: CursorState::default(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            autowrap: true,
            palette: build_default_256_palette(),
        }
    }

    fn cells_mut(&mut self) -> &mut Vec<TermCell> {
        if self.use_alt {
            &mut self.alt
        } else {
            &mut self.primary
        }
    }

    fn cells(&self) -> &[TermCell] {
        if self.use_alt {
            &self.alt
        } else {
            &self.primary
        }
    }

    fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(8);
        let new_rows = new_rows.max(4);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        let resize_buf = |old: &[TermCell], old_c: usize, old_r: usize| -> Vec<TermCell> {
            let mut next = vec![TermCell::default(); new_cols * new_rows];
            let copy_r = old_r.min(new_rows);
            let copy_c = old_c.min(new_cols);
            for r in 0..copy_r {
                for c in 0..copy_c {
                    next[r * new_cols + c] = old[r * old_c + c];
                }
            }
            next
        };
        let next_p = resize_buf(&self.primary, self.cols, self.rows);
        let next_a = resize_buf(&self.alt, self.cols, self.rows);
        self.primary = next_p;
        self.alt = next_a;
        self.cols = new_cols;
        self.rows = new_rows;
        self.cur.row = self.cur.row.min(new_rows - 1);
        self.cur.col = self.cur.col.min(new_cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
    }

    fn resolve_fg_bg(&self) -> ([f32; 4], Option<[f32; 4]>) {
        let mut fg = self
            .cur
            .fg_rgb
            .or_else(|| self.cur.fg_idx.map(|i| self.palette[i as usize]))
            .unwrap_or([0.96, 0.97, 0.99, 0.96]);
        if self.cur.dim {
            fg[3] *= 0.65;
        }
        let mut bg = self
            .cur
            .bg_rgb
            .or_else(|| self.cur.bg_idx.map(|i| self.palette[i as usize]));
        if let Some(ref mut b) = bg {
            // Suppress opaque black rectangles inside transparent glass widgets
            if b[0] < 0.08 && b[1] < 0.08 && b[2] < 0.08 {
                bg = None;
            } else {
                b[3] = 0.62;
            }
        }
        if self.cur.reverse {
            let new_fg = bg.unwrap_or([0.08, 0.09, 0.11, 0.96]);
            let new_bg = Some([fg[0], fg[1], fg[2], 0.85]);
            return (new_fg, new_bg);
        }
        (fg, bg)
    }

    fn put_char(&mut self, ch: char) {
        if ch == '\x00' || ch == '\x7f' {
            return;
        }
        if self.cur.col >= self.cols {
            if self.autowrap {
                self.cur.col = 0;
                self.linefeed();
            } else {
                return;
            }
        }
        let (fg, bg) = self.resolve_fg_bg();
        let bold = self.cur.bold;
        let idx = self.cur.row * self.cols + self.cur.col;
        let buf = self.cells_mut();
        if idx < buf.len() {
            buf[idx] = TermCell { ch, fg, bg, bold };
        }
        self.cur.col += 1;
    }

    fn linefeed(&mut self) {
        if self.cur.row >= self.scroll_bottom {
            self.scroll_up(1);
        } else if self.cur.row + 1 < self.rows {
            self.cur.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.cur.row <= self.scroll_top {
            self.scroll_down(1);
        } else {
            self.cur.row = self.cur.row.saturating_sub(1);
        }
    }

    fn scroll_up(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top >= bottom {
            return;
        }
        let cols = self.cols;
        let count = count.min(bottom - top + 1);
        let buf = self.cells_mut();
        for r in top..=(bottom - count) {
            let src = (r + count) * cols;
            let dst = r * cols;
            buf.copy_within(src..src + cols, dst);
        }
        for r in (bottom + 1 - count)..=bottom {
            for c in 0..cols {
                buf[r * cols + c] = TermCell::default();
            }
        }
    }

    fn scroll_down(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top >= bottom {
            return;
        }
        let cols = self.cols;
        let count = count.min(bottom - top + 1);
        let buf = self.cells_mut();
        for r in (top + count..=bottom).rev() {
            let src = (r - count) * cols;
            let dst = r * cols;
            buf.copy_within(src..src + cols, dst);
        }
        for r in top..(top + count) {
            for c in 0..cols {
                buf[r * cols + c] = TermCell::default();
            }
        }
    }

    fn clear_region(&mut self, start_idx: usize, end_idx: usize) {
        let buf = self.cells_mut();
        let hi = end_idx.min(buf.len());
        let lo = start_idx.min(hi);
        for cell in &mut buf[lo..hi] {
            *cell = TermCell::default();
        }
    }

    fn visual_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let prime: u64 = 0x100000001b3;
        for c in self.cells() {
            h ^= c.ch as u64;
            h = h.wrapping_mul(prime);
            if c.ch != ' ' {
                for v in c.fg {
                    h ^= v.to_bits() as u64;
                    h = h.wrapping_mul(prime);
                }
                h ^= c.bold as u64;
                h = h.wrapping_mul(prime);
            }
            if let Some(bg) = c.bg {
                for v in bg {
                    h ^= v.to_bits() as u64;
                    h = h.wrapping_mul(prime);
                }
            }
        }
        h
    }
}

impl Perform for TermGrid {
    fn print(&mut self, c: char) {
        self.put_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\r' => self.cur.col = 0,
            b'\n' | 0x0b | 0x0c => self.linefeed(),
            0x08 => self.cur.col = self.cur.col.saturating_sub(1),
            b'\t' => {
                let next = ((self.cur.col / 8) + 1) * 8;
                self.cur.col = next.min(self.cols.saturating_sub(1));
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, byte: u8) {
        match byte {
            b'7' => self.saved_cur = self.cur,
            b'8' => self.cur = self.saved_cur,
            b'M' => self.reverse_index(),
            b'D' => self.linefeed(),
            b'E' => {
                self.cur.col = 0;
                self.linefeed();
            }
            b'c' => {
                let cols = self.cols;
                let rows = self.rows;
                *self = TermGrid::new(cols, rows);
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        // Parse OSC 4 palette redefinitions (used by cli-visualizer / vis for custom gradients)
        if params.len() >= 3 && params[0] == b"4" {
            let mut i = 1;
            while i + 1 < params.len() {
                if let (Ok(idx_s), Ok(col_s)) = (
                    std::str::from_utf8(params[i]),
                    std::str::from_utf8(params[i + 1]),
                ) {
                    if let (Ok(idx), Some(rgba)) = (idx_s.parse::<usize>(), parse_osc_color(col_s))
                    {
                        if idx < self.palette.len() {
                            self.palette[idx] = rgba;
                        }
                    }
                }
                i += 2;
            }
        }
    }

    fn csi_dispatch(
        &mut self,
        params: &Params,
        intermediates: &[u8],
        _ignore: bool,
        action: char,
    ) {
        let is_private = intermediates.contains(&b'?');
        let list: Vec<u16> = params
            .iter()
            .map(|slice| slice.first().copied().unwrap_or(0))
            .collect();
        let p0 = list.first().copied().unwrap_or(0);
        let p1 = list.get(1).copied().unwrap_or(0);

        if is_private {
            for &mode in &list {
                match (mode, action) {
                    (1049 | 1047 | 47, 'h') => {
                        self.use_alt = true;
                        let len = self.alt.len();
                        self.clear_region(0, len);
                        self.cur.row = 0;
                        self.cur.col = 0;
                    }
                    (1049 | 1047 | 47, 'l') => {
                        self.use_alt = false;
                    }
                    (7, 'h') => {
                        self.autowrap = true;
                    }
                    (7, 'l') => {
                        self.autowrap = false;
                    }
                    _ => {}
                }
            }
            return;
        }

        let cols = self.cols;
        let rows = self.rows;
        match action {
            'A' => self.cur.row = self.cur.row.saturating_sub(p0.max(1) as usize),
            'B' => self.cur.row = (self.cur.row + p0.max(1) as usize).min(rows - 1),
            'C' => self.cur.col = (self.cur.col + p0.max(1) as usize).min(cols - 1),
            'D' => self.cur.col = self.cur.col.saturating_sub(p0.max(1) as usize),
            'E' => {
                self.cur.col = 0;
                self.cur.row = (self.cur.row + p0.max(1) as usize).min(rows - 1);
            }
            'F' => {
                self.cur.col = 0;
                self.cur.row = self.cur.row.saturating_sub(p0.max(1) as usize);
            }
            'G' | '`' => self.cur.col = (p0.max(1) as usize - 1).min(cols - 1),
            'd' => self.cur.row = (p0.max(1) as usize - 1).min(rows - 1),
            'H' | 'f' => {
                self.cur.row = (p0.max(1) as usize - 1).min(rows - 1);
                self.cur.col = (p1.max(1) as usize - 1).min(cols - 1);
            }
            'J' => {
                let pos = self.cur.row * cols + self.cur.col.min(cols - 1);
                match p0 {
                    0 => self.clear_region(pos, cols * rows),
                    1 => self.clear_region(0, pos + 1),
                    2 | 3 => self.clear_region(0, cols * rows),
                    _ => {}
                }
            }
            'K' => {
                let row_start = self.cur.row * cols;
                let pos = row_start + self.cur.col.min(cols - 1);
                let row_end = row_start + cols;
                match p0 {
                    0 => self.clear_region(pos, row_end),
                    1 => self.clear_region(row_start, pos + 1),
                    2 => self.clear_region(row_start, row_end),
                    _ => {}
                }
            }
            'X' => {
                let start = self.cur.row * cols + self.cur.col.min(cols - 1);
                let end = (start + p0.max(1) as usize).min((self.cur.row + 1) * cols);
                self.clear_region(start, end);
            }
            'S' => self.scroll_up(p0.max(1) as usize),
            'T' => self.scroll_down(p0.max(1) as usize),
            'L' => {
                let prev_top = self.scroll_top;
                self.scroll_top = self.cur.row;
                self.scroll_down(p0.max(1) as usize);
                self.scroll_top = prev_top;
            }
            'M' => {
                let prev_top = self.scroll_top;
                self.scroll_top = self.cur.row;
                self.scroll_up(p0.max(1) as usize);
                self.scroll_top = prev_top;
            }
            'r' => {
                let top = if p0 == 0 { 0 } else { (p0 as usize - 1).min(rows - 1) };
                let bot = if p1 == 0 {
                    rows - 1
                } else {
                    (p1 as usize - 1).min(rows - 1)
                };
                if top < bot {
                    self.scroll_top = top;
                    self.scroll_bottom = bot;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = rows - 1;
                }
                self.cur.row = 0;
                self.cur.col = 0;
            }
            's' => self.saved_cur = self.cur,
            'u' => self.cur = self.saved_cur,
            'm' => self.apply_sgr(params),
            _ => {}
        }
    }
}

impl TermGrid {
    fn apply_sgr(&mut self, params: &Params) {
        let mut iter = params.iter();
        let mut any = false;
        while let Some(chunk) = iter.next() {
            any = true;
            let code = chunk.first().copied().unwrap_or(0);
            match code {
                0 => {
                    self.cur.fg_idx = None;
                    self.cur.fg_rgb = None;
                    self.cur.bg_idx = None;
                    self.cur.bg_rgb = None;
                    self.cur.bold = false;
                    self.cur.dim = false;
                    self.cur.reverse = false;
                }
                1 => self.cur.bold = true,
                2 => self.cur.dim = true,
                7 => self.cur.reverse = true,
                22 => {
                    self.cur.bold = false;
                    self.cur.dim = false;
                }
                27 => self.cur.reverse = false,
                30..=37 => {
                    self.cur.fg_rgb = None;
                    self.cur.fg_idx = Some((code - 30) as u8);
                }
                38 => {
                    if let Some(rgba) = parse_extended_sgr(chunk, &mut iter, &self.palette) {
                        self.cur.fg_idx = None;
                        self.cur.fg_rgb = Some(rgba);
                    }
                }
                39 => {
                    self.cur.fg_idx = None;
                    self.cur.fg_rgb = None;
                }
                40..=47 => {
                    self.cur.bg_rgb = None;
                    self.cur.bg_idx = Some((code - 40) as u8);
                }
                48 => {
                    if let Some(rgba) = parse_extended_sgr(chunk, &mut iter, &self.palette) {
                        self.cur.bg_idx = None;
                        self.cur.bg_rgb = Some(rgba);
                    }
                }
                49 => {
                    self.cur.bg_idx = None;
                    self.cur.bg_rgb = None;
                }
                90..=97 => {
                    self.cur.fg_rgb = None;
                    self.cur.fg_idx = Some((code - 90 + 8) as u8);
                }
                100..=107 => {
                    self.cur.bg_rgb = None;
                    self.cur.bg_idx = Some((code - 100 + 8) as u8);
                }
                _ => {}
            }
        }
        if !any {
            self.cur.fg_idx = None;
            self.cur.fg_rgb = None;
            self.cur.bg_idx = None;
            self.cur.bg_rgb = None;
            self.cur.bold = false;
            self.cur.dim = false;
            self.cur.reverse = false;
        }
    }
}

fn parse_extended_sgr<'a>(
    first: &[u16],
    iter: &mut vte::ParamsIter<'a>,
    palette: &[[f32; 4]; 256],
) -> Option<[f32; 4]> {
    // Handles both semicolon-separated `38;5;N` / `38;2;R;G;B` and colon subparams `38:2::R:G:B`
    if first.len() >= 3 {
        match first[1] {
            5 => return Some(palette[first[2].min(255) as usize]),
            2 => {
                let offset = if first.len() >= 6 { 3 } else { 2 };
                if first.len() >= offset + 3 {
                    return Some([
                        (first[offset].min(255) as f32) / 255.0,
                        (first[offset + 1].min(255) as f32) / 255.0,
                        (first[offset + 2].min(255) as f32) / 255.0,
                        0.96,
                    ]);
                }
            }
            _ => {}
        }
    }

    let kind = iter.next()?.first().copied().unwrap_or(0);
    match kind {
        5 => {
            let idx = iter.next()?.first().copied().unwrap_or(0).min(255) as usize;
            Some(palette[idx])
        }
        2 => {
            let r = iter.next()?.first().copied().unwrap_or(255).min(255) as f32 / 255.0;
            let g = iter.next()?.first().copied().unwrap_or(255).min(255) as f32 / 255.0;
            let b = iter.next()?.first().copied().unwrap_or(255).min(255) as f32 / 255.0;
            Some([r, g, b, 0.96])
        }
        _ => None,
    }
}

fn parse_osc_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f32 / 255.0;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f32 / 255.0;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f32 / 255.0;
            return Some([r, g, b, 0.96]);
        }
    }
    if let Some(rgb) = s.strip_prefix("rgb:") {
        let mut parts = rgb.split('/');
        let parse_comp = |part: &str| -> Option<f32> {
            let v = u16::from_str_radix(part, 16).ok()? as f32;
            let denom = match part.len() {
                1 => 15.0,
                2 => 255.0,
                3 => 4095.0,
                4 => 65535.0,
                _ => 255.0,
            };
            Some((v / denom).clamp(0.0, 1.0))
        };
        let r = parse_comp(parts.next()?)?;
        let g = parse_comp(parts.next()?)?;
        let b = parse_comp(parts.next()?)?;
        return Some([r, g, b, 0.96]);
    }
    None
}

fn build_default_256_palette() -> [[f32; 4]; 256] {
    let mut p = [[1.0, 1.0, 1.0, 0.96]; 256];
    let base16: [[u8; 3]; 16] = [
        [24, 26, 32],
        [232, 110, 117],
        [148, 212, 148],
        [235, 206, 132],
        [136, 180, 236],
        [198, 158, 236],
        [142, 216, 224],
        [230, 234, 240],
        [118, 124, 136],
        [245, 138, 142],
        [174, 228, 174],
        [245, 220, 155],
        [164, 200, 246],
        [216, 182, 246],
        [168, 230, 238],
        [255, 255, 255],
    ];
    for (i, rgb) in base16.iter().enumerate() {
        p[i] = [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0, 0.96];
    }
    let levels = [0u8, 95, 135, 175, 215, 255];
    for idx in 16..232 {
        let n = idx - 16;
        let r = levels[(n / 36) % 6] as f32 / 255.0;
        let g = levels[(n / 6) % 6] as f32 / 255.0;
        let b = levels[n % 6] as f32 / 255.0;
        p[idx] = [r, g, b, 0.96];
    }
    for idx in 232..256 {
        let v = (8 + (idx - 232) * 10) as f32 / 255.0;
        p[idx] = [v, v, v, 0.96];
    }
    p
}

#[derive(Debug, Clone, Copy)]
enum DragAction {
    Move { start_x: f64, start_y: f64 },
    Resize { start_x: f64, start_y: f64, orig_w: u32, orig_h: u32 },
}

struct DesktopWidgetRuntime {
    config: WidgetConfig,
    scale: i32,
    configured: bool,
    frame_pending: bool,
    dirty: bool,
    paused: bool,
    exited: bool,
    master_raw_fd: RawFd,
    child_pid: i32,
    watch_token: Option<RegistrationToken>,
    parser: Parser,
    grid: TermGrid,
    drag: Option<DragAction>,
    hovered: bool,
}

impl DesktopWidgetRuntime {
    fn app_id(&self) -> String {
        format!("wayfire-glass-widget-{}", self.config.id)
    }

    fn grid_dims_for(&self, ctx: &RenderContext) -> (usize, usize, f32, f32, f32) {
        let scale = self.scale.max(1) as f32;
        let (cw, lh, asc) = ctx.mono_cell_metrics(self.config.font_size, scale);
        let pad_x = 12.0;
        let pad_top = 12.0;
        let pad_bot = 10.0;
        let usable_w = (self.config.width as f32 - pad_x * 2.0).max(40.0);
        let usable_h = (self.config.height as f32 - pad_top - pad_bot).max(30.0);
        let cols = (usable_w / cw).floor().max(10.0) as usize;
        let rows = (usable_h / lh).floor().max(4.0) as usize;
        (cols, rows, cw, lh, asc)
    }

    fn sync_pty_winsize(&mut self, ctx: &RenderContext) {
        let (cols, rows, _, _, _) = self.grid_dims_for(ctx);
        if cols != self.grid.cols || rows != self.grid.rows {
            self.grid.resize(cols, rows);
            if self.master_raw_fd >= 0 {
                let ws = libc::winsize {
                    ws_row: rows as u16,
                    ws_col: cols as u16,
                    ws_xpixel: self.config.width as u16,
                    ws_ypixel: self.config.height as u16,
                };
                unsafe {
                    libc::ioctl(self.master_raw_fd, libc::TIOCSWINSZ, &ws);
                }
            }
        }
    }

    fn terminate_child(&mut self) {
        if self.child_pid > 0 {
            unsafe {
                if self.paused {
                    libc::kill(-self.child_pid, libc::SIGCONT);
                }
                libc::kill(-self.child_pid, libc::SIGTERM);
                let mut status: i32 = 0;
                if libc::waitpid(self.child_pid, &mut status, libc::WNOHANG) == 0 {
                    libc::kill(-self.child_pid, libc::SIGKILL);
                    libc::waitpid(self.child_pid, &mut status, 0);
                }
            }
            self.child_pid = -1;
        }
        self.master_raw_fd = -1;
    }
}

pub enum WidgetAction {
    DisableWidget(u32),
    GeometryChanged,
    ExitEditMode,
}

pub struct WidgetEngine {
    widgets: HashMap<u32, DesktopWidgetRuntime>,
    order: Vec<u32>,
    pub edit_mode: bool,
    pub fullscreen_paused: bool,
    pending_pty_events: std::rc::Rc<std::cell::RefCell<Vec<(u32, Vec<u8>, bool)>>>,
    menubar_height: u32,
}

impl WidgetEngine {
    pub fn new(menubar_height: u32) -> Self {
        Self {
            widgets: HashMap::new(),
            order: Vec::new(),
            edit_mode: false,
            fullscreen_paused: false,
            pending_pty_events: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            menubar_height,
        }
    }

    pub fn set_menubar_height(&mut self, h: u32) {
        self.menubar_height = h;
    }

    pub fn is_edit_mode(&self) -> bool {
        self.edit_mode
    }

    pub fn set_edit_mode(
        &mut self,
        edit: bool,
        wayland: &mut WaylandAppState,
    ) {
        if self.edit_mode == edit {
            return;
        }
        self.edit_mode = edit;
        for &id in &self.order {
            let role = SurfaceRole::Widget(id);
            if let Some(rt) = self.widgets.get_mut(&id) {
                rt.dirty = true;
                rt.drag = None;
                if edit {
                    wayland.set_input_region(role, None);
                    wayland.update_layer_surface(
                        role,
                        None,
                        None,
                        None,
                        Some(KeyboardInteractivity::OnDemand),
                    );
                } else {
                    wayland.set_input_region(role, Some((0, 0, 0, 0)));
                    wayland.update_layer_surface(
                        role,
                        None,
                        None,
                        None,
                        Some(KeyboardInteractivity::None),
                    );
                }
            }
        }
    }

    pub fn sync_configs(
        &mut self,
        configs: &[WidgetConfig],
        wayland: &mut WaylandAppState,
        renderer: &mut RenderContext,
        ipc: &mut WayfireIpc,
        loop_handle: &LoopHandle<'static, WaylandAppState>,
    ) {
        let mut desired: HashMap<u32, WidgetConfig> = HashMap::new();
        let mut next_order = Vec::new();
        for cfg in configs {
            if cfg.enabled && !cfg.command.trim().is_empty() {
                desired.insert(cfg.id, cfg.clone());
                next_order.push(cfg.id);
            }
        }

        // Remove disabled or deleted widgets (or command changed -> respawn cleanly)
        let existing_ids: Vec<u32> = self.order.clone();
        for id in existing_ids {
            let should_keep = desired
                .get(&id)
                .and_then(|d| {
                    self.widgets
                        .get(&id)
                        .map(|r| r.config.command == d.command && !r.exited)
                })
                .unwrap_or(false);
            if !should_keep {
                self.remove_runtime(id, wayland, renderer, loop_handle);
            }
        }

        // Update remaining or spawn newly enabled widgets
        for id in &next_order {
            let cfg = &desired[id];
            if let Some(rt) = self.widgets.get_mut(id) {
                let pos_changed = rt.config.x != cfg.x || rt.config.y != cfg.y;
                let size_changed = rt.config.width != cfg.width || rt.config.height != cfg.height;
                rt.config = cfg.clone();
                if pos_changed || size_changed {
                    let role = SurfaceRole::Widget(*id);
                    let app_id = rt.app_id();
                    wayland.update_layer_surface(
                        role,
                        size_changed.then_some((cfg.width.max(160), cfg.height.max(96))),
                        None,
                        pos_changed.then_some((cfg.y, 0, 0, cfg.x)),
                        None,
                    );
                    if size_changed {
                        rt.sync_pty_winsize(renderer);
                        ipc.set_glass_region(
                            &app_id,
                            GlassRegion {
                                x: 0.0,
                                y: 0.0,
                                width: cfg.width as f64,
                                height: cfg.height as f64,
                                corner_radius: 16.0,
                            },
                        );
                    }
                }
                rt.dirty = true;
            } else {
                self.spawn_widget(cfg.clone(), wayland, renderer, loop_handle);
            }
        }

        self.order = next_order;
    }

    fn remove_runtime(
        &mut self,
        id: u32,
        wayland: &mut WaylandAppState,
        renderer: &mut RenderContext,
        loop_handle: &LoopHandle<'static, WaylandAppState>,
    ) {
        if let Some(mut rt) = self.widgets.remove(&id) {
            if let Some(tok) = rt.watch_token.take() {
                loop_handle.remove(tok);
            }
            rt.terminate_child();
            renderer.destroy_surface(SurfaceRole::Widget(id));
            wayland.destroy_layer_surface(SurfaceRole::Widget(id));
        }
    }

    fn spawn_widget(
        &mut self,
        cfg: WidgetConfig,
        wayland: &mut WaylandAppState,
        renderer: &RenderContext,
        loop_handle: &LoopHandle<'static, WaylandAppState>,
    ) {
        let id = cfg.id;
        let role = SurfaceRole::Widget(id);
        let app_id = format!("wayfire-glass-widget-{id}");
        let kb = if self.edit_mode {
            KeyboardInteractivity::OnDemand
        } else {
            KeyboardInteractivity::None
        };
        let w = cfg.width.max(160);
        let h = cfg.height.max(96);
        let y = cfg.y.max(self.menubar_height as i32 + 6);

        wayland.create_layer_surface(
            role,
            Layer::Bottom,
            &app_id,
            Anchor::TOP | Anchor::LEFT,
            (w, h),
            -1,
            (y, 0, 0, cfg.x.max(0)),
            kb,
        );
        if !self.edit_mode {
            wayland.set_input_region(role, Some((0, 0, 0, 0)));
        }

        let mut rt = DesktopWidgetRuntime {
            config: WidgetConfig { y, width: w, height: h, ..cfg },
            scale: 1,
            configured: false,
            frame_pending: false,
            dirty: true,
            paused: self.fullscreen_paused,
            exited: false,
            master_raw_fd: -1,
            child_pid: -1,
            watch_token: None,
            parser: Parser::new(),
            grid: TermGrid::new(40, 12),
            drag: None,
            hovered: false,
        };

        let (cols, rows, _, _, _) = rt.grid_dims_for(renderer);
        rt.grid.resize(cols, rows);

        if let Some((owned_fd, pid)) = spawn_pty_command(&rt.config.command, cols, rows, w, h) {
            rt.master_raw_fd = owned_fd.as_raw_fd();
            rt.child_pid = pid;
            if self.fullscreen_paused {
                unsafe {
                    libc::kill(-pid, libc::SIGSTOP);
                }
            }
            let sink = self.pending_pty_events.clone();
            let source = Generic::new(owned_fd, Interest::READ, Mode::Level);
            if let Ok(tok) = loop_handle.insert_source(source, move |readiness, file, _| {
                if !readiness.readable {
                    return Ok(PostAction::Continue);
                }
                let raw = file.as_raw_fd();
                let mut tmp = [0u8; 4096];
                let mut acc = Vec::new();
                let mut eof = false;
                loop {
                    let n = unsafe { libc::read(raw, tmp.as_mut_ptr().cast(), tmp.len()) };
                    if n == 0 {
                        eof = true;
                        break;
                    } else if n > 0 {
                        acc.extend_from_slice(&tmp[..n as usize]);
                    } else {
                        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                        if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                            break;
                        }
                        if err == libc::EINTR {
                            continue;
                        }
                        eof = true;
                        break;
                    }
                }
                if !acc.is_empty() || eof {
                    sink.borrow_mut().push((id, acc, eof));
                }
                if eof {
                    Ok(PostAction::Remove)
                } else {
                    Ok(PostAction::Continue)
                }
            }) {
                rt.watch_token = Some(tok);
            }
        } else {
            rt.exited = true;
            for ch in format!("Failed to start: {}", rt.config.command).chars() {
                rt.grid.put_char(ch);
            }
        }

        self.widgets.insert(id, rt);
    }

    pub fn drain_pty_output(&mut self) {
        let events: Vec<(u32, Vec<u8>, bool)> = self.pending_pty_events.borrow_mut().drain(..).collect();
        for (id, bytes, eof) in events {
            if let Some(rt) = self.widgets.get_mut(&id) {
                if !bytes.is_empty() {
                    let prev_hash = rt.grid.visual_hash();
                    rt.parser.advance(&mut rt.grid, &bytes);
                    if rt.grid.visual_hash() != prev_hash {
                        rt.dirty = true;
                    }
                }
                if eof {
                    // Keep last rendered frame visible (ideal for one-shot fastfetch!)
                    rt.watch_token = None;
                    rt.master_raw_fd = -1;
                    if rt.child_pid > 0 {
                        let mut st = 0;
                        unsafe {
                            libc::waitpid(rt.child_pid, &mut st, libc::WNOHANG);
                        }
                        rt.child_pid = -1;
                    }
                    rt.dirty = true;
                }
            }
        }
    }

    pub fn set_fullscreen_paused(&mut self, pause: bool) {
        if self.fullscreen_paused == pause {
            return;
        }
        self.fullscreen_paused = pause;
        for rt in self.widgets.values_mut() {
            if rt.child_pid > 0 {
                unsafe {
                    libc::kill(-rt.child_pid, if pause { libc::SIGSTOP } else { libc::SIGCONT });
                }
            }
            rt.paused = pause;
            if !pause {
                rt.dirty = true;
            }
        }
    }

    pub fn on_configured(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        scale: i32,
        renderer: &RenderContext,
        ipc: &mut WayfireIpc,
    ) {
        let Some(rt) = self.widgets.get_mut(&id) else {
            return;
        };
        rt.config.width = width.max(160);
        rt.config.height = height.max(96);
        rt.scale = scale.max(1);
        rt.configured = true;
        rt.dirty = true;
        rt.sync_pty_winsize(renderer);
        let app_id = rt.app_id();
        ipc.set_glass_region(
            &app_id,
            GlassRegion {
                x: 0.0,
                y: 0.0,
                width: rt.config.width as f64,
                height: rt.config.height as f64,
                corner_radius: 16.0,
            },
        );
    }

    pub fn on_frame(&mut self, id: u32) {
        if let Some(rt) = self.widgets.get_mut(&id) {
            rt.frame_pending = false;
        }
    }

    pub fn on_pointer_motion(
        &mut self,
        id: u32,
        x: f64,
        y: f64,
        wayland: &mut WaylandAppState,
        renderer: &RenderContext,
        ipc: &mut WayfireIpc,
    ) {
        if !self.edit_mode {
            return;
        }
        let (max_w, max_h) = wayland.primary_output_size();
        let menubar_h = self.menubar_height as i32;
        let Some(rt) = self.widgets.get_mut(&id) else {
            return;
        };
        rt.hovered = true;
        match rt.drag {
            Some(DragAction::Move { start_x, start_y }) => {
                let dx = (x - start_x).round() as i32;
                let dy = (y - start_y).round() as i32;
                if dx != 0 || dy != 0 {
                    let nx = (rt.config.x + dx).clamp(4, max_w as i32 - rt.config.width as i32 - 4);
                    let ny = (rt.config.y + dy).clamp(menubar_h + 6, max_h as i32 - rt.config.height as i32 - 6);
                    if nx != rt.config.x || ny != rt.config.y {
                        rt.config.x = nx;
                        rt.config.y = ny;
                        wayland.update_layer_surface(
                            SurfaceRole::Widget(id),
                            None,
                            None,
                            Some((ny, 0, 0, nx)),
                            None,
                        );
                        rt.dirty = true;
                    }
                }
            }
            Some(DragAction::Resize {
                start_x,
                start_y,
                orig_w,
                orig_h,
            }) => {
                let nw = (orig_w as f64 + (x - start_x))
                    .round()
                    .clamp(180.0, (max_w as i32 - rt.config.x - 8).max(180) as f64)
                    as u32;
                let nh = (orig_h as f64 + (y - start_y))
                    .round()
                    .clamp(100.0, (max_h as i32 - rt.config.y - 8).max(100) as f64)
                    as u32;
                if nw != rt.config.width || nh != rt.config.height {
                    rt.config.width = nw;
                    rt.config.height = nh;
                    wayland.update_layer_surface(
                        SurfaceRole::Widget(id),
                        Some((nw, nh)),
                        None,
                        None,
                        None,
                    );
                    rt.sync_pty_winsize(renderer);
                    let app_id = rt.app_id();
                    ipc.set_glass_region(
                        &app_id,
                        GlassRegion {
                            x: 0.0,
                            y: 0.0,
                            width: nw as f64,
                            height: nh as f64,
                            corner_radius: 16.0,
                        },
                    );
                    rt.dirty = true;
                }
            }
            None => {}
        }
    }

    pub fn on_pointer_leave(&mut self, id: u32) {
        if let Some(rt) = self.widgets.get_mut(&id) {
            rt.hovered = false;
            if self.edit_mode {
                rt.dirty = true;
            }
        }
    }

    pub fn on_pointer_button(
        &mut self,
        id: u32,
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
    ) -> Option<WidgetAction> {
        if !self.edit_mode {
            return None;
        }
        let rt = self.widgets.get_mut(&id)?;
        if button != 0x110 {
            return None;
        }
        let w = rt.config.width as f64;
        let h = rt.config.height as f64;
        if pressed {
            // Top-right close badge
            if x >= w - 28.0 && x <= w - 4.0 && y >= 4.0 && y <= 26.0 {
                return Some(WidgetAction::DisableWidget(id));
            }
            // Bottom-right resize corner handle
            if x >= w - 24.0 && y >= h - 24.0 {
                rt.drag = Some(DragAction::Resize {
                    start_x: x,
                    start_y: y,
                    orig_w: rt.config.width,
                    orig_h: rt.config.height,
                });
            } else {
                rt.drag = Some(DragAction::Move {
                    start_x: x,
                    start_y: y,
                });
            }
            rt.dirty = true;
            None
        } else {
            let had_drag = rt.drag.take().is_some();
            rt.dirty = true;
            if had_drag {
                Some(WidgetAction::GeometryChanged)
            } else {
                None
            }
        }
    }

    pub fn apply_geometries(&self, configs: &mut [WidgetConfig]) {
        for cfg in configs.iter_mut() {
            if let Some(rt) = self.widgets.get(&cfg.id) {
                cfg.x = rt.config.x;
                cfg.y = rt.config.y;
                cfg.width = rt.config.width;
                cfg.height = rt.config.height;
            }
        }
    }

    pub fn render_dirty(
        &mut self,
        wayland: &mut WaylandAppState,
        renderer: &mut RenderContext,
        draw: &mut DrawList,
    ) {
        if self.fullscreen_paused {
            return;
        }
        for &id in &self.order {
            let role = SurfaceRole::Widget(id);
            let pending = wayland.surface(role).is_some_and(|s| s.frame_pending);
            let Some(rt) = self.widgets.get_mut(&id) else {
                continue;
            };
            if !rt.configured || !rt.dirty || pending {
                continue;
            }
            build_widget_draw_list(rt, self.edit_mode, renderer, draw);
            if renderer.render_surface(role, draw) {
                rt.dirty = false;
                rt.frame_pending = true;
                wayland.request_frame(role);
                if let Some(rt2) = self.widgets.get_mut(&id) {
                    rt2.frame_pending = wayland.surface(role).is_some_and(|s| s.frame_pending);
                }
            }
        }
    }

    pub fn shutdown(&mut self, loop_handle: &LoopHandle<'static, WaylandAppState>) {
        for (_, mut rt) in self.widgets.drain() {
            if let Some(tok) = rt.watch_token.take() {
                loop_handle.remove(tok);
            }
            rt.terminate_child();
        }
        self.order.clear();
    }
}

fn build_widget_draw_list(
    rt: &DesktopWidgetRuntime,
    edit_mode: bool,
    ctx: &mut RenderContext,
    draw: &mut DrawList,
) {
    draw.clear();
    let w = rt.config.width as f32;
    let h = rt.config.height as f32;
    if w <= 8.0 || h <= 8.0 {
        return;
    }

    let bg_alpha = rt.config.glass_alpha.clamp(0.0, 0.45);
    let border_col = if edit_mode {
        [1.0, 1.0, 1.0, if rt.hovered || rt.drag.is_some() { 0.65 } else { 0.38 }]
    } else {
        [GLASS_BORDER[0], GLASS_BORDER[1], GLASS_BORDER[2], GLASS_BORDER[3] * 0.78]
    };
    draw.push_rounded_rect_glass(
        0.5,
        0.5,
        w - 1.0,
        h - 1.0,
        16.0,
        [GLASS_FILL[0], GLASS_FILL[1], GLASS_FILL[2], bg_alpha],
        border_col,
        if edit_mode { 1.4 } else { 1.0 },
        0.045,
    );

    let scale = rt.scale.max(1) as f32;
    let size_px = (rt.config.font_size * scale).round().clamp(6.0, 128.0) as u16;
    let (_, _, cw, lh, asc) = rt.grid_dims_for(ctx);
    let origin_x = 12.0;
    let origin_y = if edit_mode { 28.0 } else { 12.0 };
    let cells = rt.grid.cells();
    let max_rows = ((h - origin_y - 8.0) / lh).floor().max(1.0) as usize;
    let render_rows = rt.grid.rows.min(max_rows);

    for r in 0..render_rows {
        let cell_y = origin_y + r as f32 * lh;
        let baseline_y = cell_y + asc;
        for c in 0..rt.grid.cols {
            let cell = cells[r * rt.grid.cols + c];
            let cell_x = origin_x + c as f32 * cw;
            if cell_x + cw > w - 8.0 {
                break;
            }
            if let Some(bg) = cell.bg {
                draw.push_rect(cell_x, cell_y, cw + 0.4, lh + 0.4, bg);
            }
            if cell.ch == ' ' {
                continue;
            }
            if draw_block_element(draw, cell.ch, cell_x, cell_y, cw, lh, cell.fg) {
                continue;
            }
            let fg = if cell.bold {
                [
                    (cell.fg[0] * 1.12).min(1.0),
                    (cell.fg[1] * 1.12).min(1.0),
                    (cell.fg[2] * 1.12).min(1.0),
                    cell.fg[3],
                ]
            } else {
                cell.fg
            };
            draw.push_glyph_char(ctx, cell.ch, cell_x, baseline_y, FontWeight::Mono, size_px, scale, fg);
        }
    }

    if edit_mode {
        // Header strip with name, coordinates, and remove button
        draw.push_rounded_rect(4.0, 4.0, w - 8.0, 22.0, 10.0, GLASS_ACTIVE_CAPSULE);
        let title = ctx.truncate_text(&rt.config.name, (w - 130.0).max(40.0), FontWeight::Semibold, 11.0, scale);
        draw.push_text_shadowed(
            ctx,
            &title,
            12.0,
            18.5,
            FontWeight::Semibold,
            11.0,
            scale,
            [0.97, 0.98, 1.0, 0.96],
        );
        let geo = format!("{}×{}", rt.config.width, rt.config.height);
        let gm = ctx.measure_text(&geo, FontWeight::Mono, 10.0, scale);
        draw.push_text_shadowed(
            ctx,
            &geo,
            w - 34.0 - gm.width,
            18.2,
            FontWeight::Mono,
            10.0,
            scale,
            [0.86, 0.88, 0.92, 0.85],
        );
        draw.push_rounded_rect(w - 26.0, 6.0, 18.0, 18.0, 9.0, [1.0, 1.0, 1.0, 0.16]);
        draw.push_text(ctx, "×", w - 21.0, 18.5, FontWeight::Semibold, 12.0, scale, [1.0, 1.0, 1.0, 0.95]);

        // Resize corner grip lines
        draw.push_rounded_rect(w - 14.0, h - 7.0, 8.0, 2.0, 1.0, [1.0, 1.0, 1.0, 0.72]);
        draw.push_rounded_rect(w - 7.0, h - 14.0, 2.0, 8.0, 1.0, [1.0, 1.0, 1.0, 0.72]);
    }
}

/// Draw crisp pixel-exact Unicode block bars (`█`, `▀`, `▄`, `▁..▇`, `▌`, `▐`)
/// without anti-aliased glyph seams between adjacent spectrum bars.
fn draw_block_element(
    draw: &mut DrawList,
    ch: char,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: [f32; 4],
) -> bool {
    let fw = w + 0.35;
    let fh = h + 0.35;
    match ch {
        '\u{2588}' => draw.push_rect(x, y, fw, fh, color),
        '\u{2580}' => draw.push_rect(x, y, fw, h * 0.5 + 0.2, color),
        '\u{2584}' => draw.push_rect(x, y + h * 0.5, fw, h * 0.5 + 0.2, color),
        '\u{258C}' => draw.push_rect(x, y, w * 0.5 + 0.2, fh, color),
        '\u{2590}' => draw.push_rect(x + w * 0.5, y, w * 0.5 + 0.2, fh, color),
        '\u{2581}'..='\u{2587}' => {
            let frac = ((ch as u32) - 0x2580) as f32 / 8.0;
            let bar_h = h * frac + 0.25;
            draw.push_rect(x, y + h - bar_h, fw, bar_h, color);
        }
        _ => return false,
    }
    true
}

fn spawn_pty_command(
    command: &str,
    cols: usize,
    rows: usize,
    width_px: u32,
    height_px: u32,
) -> Option<(OwnedFd, i32)> {
    let mut master: RawFd = -1;
    let mut slave: RawFd = -1;
    let mut ws = libc::winsize {
        ws_row: rows as u16,
        ws_col: cols as u16,
        ws_xpixel: width_px as u16,
        ws_ypixel: height_px as u16,
    };

    unsafe {
        if libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &mut ws,
        ) != 0
        {
            return None;
        }
        libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
    }

    let c_sh = CString::new("sh").ok()?;
    let c_flag = CString::new("-c").ok()?;
    let c_cmd = CString::new(command).ok()?;
    let c_term = CString::new("TERM=xterm-256color").ok()?;
    let c_colorterm = CString::new("COLORTERM=truecolor").ok()?;

    let pid = unsafe { libc::fork() };
    if pid < 0 {
        unsafe {
            libc::close(master);
            libc::close(slave);
        }
        return None;
    }

    if pid == 0 {
        unsafe {
            libc::setsid();
            libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave, 0);
            libc::dup2(slave, 1);
            libc::dup2(slave, 2);
            if slave > 2 {
                libc::close(slave);
            }
            if master > 2 {
                libc::close(master);
            }
            libc::putenv(c_term.into_raw());
            libc::putenv(c_colorterm.into_raw());
            let argv = [
                c_sh.as_ptr(),
                c_flag.as_ptr(),
                c_cmd.as_ptr(),
                std::ptr::null(),
            ];
            libc::execvp(c_sh.as_ptr(), argv.as_ptr());
            libc::_exit(127);
        }
    }

    unsafe {
        libc::close(slave);
        let flags = libc::fcntl(master, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let owned = OwnedFd::from_raw_fd(master);
        Some((owned, pid))
    }
}
