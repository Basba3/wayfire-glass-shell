# Wayfire Glass Shell — Architecture & Implementation Plan

## 1. Design Goals & Hard Invariants

1. **Full Isolation:**
   - All project source code, build artifacts, launchers, and documentation live inside `~/wayfire-glass-shell`.
   - Separate Wayland session entry `/usr/share/wayland-sessions/wayfire-glass.desktop` launches `~/wayfire-glass-shell/start-wayfire-glass.sh`.
   - Existing configurations for other WM/DEs (`Hyprland`, `KDE/Plasma`, `Niri`, `labwc`, etc.) remain completely untouched.
   - Dedicated Wayfire config at `~/.config/wayfire.ini` and Fontconfig profile at `~/.config/fontconfig/fonts.conf`.

2. **Verified Wayfire 0.11.0 API Compliance:**
   - Target compositor: `wayfire 0.11.0` (`WAYFIRE_API_ABI_VERSION = 2026'07'26`), `wf-config 0.11.0`, `wlroots-0.20 0.20.2`.
   - Every C++ plugin hook, scenegraph class, and config option is strictly derived from `/usr/include/wayfire/` and `/usr/share/wayfire/metadata/*.xml`.

3. **Zero FPS Impact on Fullscreen Games:**
   - **Wayfire level:** Native direct scanout (`render_instance_t::try_scanout`) remains active; custom Liquid Glass transformers return `wf::scene::direct_scanout::SKIP` when bypassed or non-occluding, and listen to `wf::fullscreen_layer_focused_signal` to suspend glass passes whenever a fullscreen window is promoted.
   - **Shell level:** Pure Rust (`smithay-client-toolkit` + `wgpu`) with zero Electron/GTK4/Qt runtime. Event-driven Wayland loop (`0%` idle CPU) and lean GPU texture/atlas budget (`<= 40 MB` RSS). Shell surfaces suspend redraws/animations when a fullscreen window is focused.

4. **Strict Preservation of Original Application Icons:**
   - Application launcher, Dock, and window switcher parse the exact `Icon=` field from XDG `.desktop` files (`~/.local/share/applications`, `/usr/local/share/applications`, `/usr/share/applications`, Flatpak exports).
   - Icons are resolved directly from the active user icon theme (e.g., `WhiteSur` / `Papirus` / `breeze` / `Adwaita`) and `hicolor` / `/usr/share/pixmaps` in high resolution (SVG rasterized via `resvg`, PNG/XPM decoded natively) — **never** replaced or remapped to macOS substitutes.

---

## 2. Target System Baseline (CachyOS Linux)

- **OS / Kernel:** CachyOS Linux (`x86_64`)
- **GPUs:** Hybrid AMD Radeon Vega (Picasso/Raven 2 iGPU) + NVIDIA GeForce GTX 1650 Mobile (`TU117M`)
- **Compositor Stack:** `wayfire 0.11.0`, `wf-config 0.11.0`, `wlroots0.20 0.20.2`, `wayland-protocols 1.50`
- **Build Toolchains:** `meson`, `ninja`, `pkgconf`, `glm 1.0.3`, `nlohmann-json 3.12.0`, `rust`/`cargo 1.100.0`
- **Typography:** `apple-fonts` (`SF Pro Text`, `SF Pro Display`, `SF Mono`) with `inter-font` + `ttf-jetbrains-mono` fallback; Fontconfig configured for macOS-like rendering (`antialias=true`, `hinting=true`, `hintstyle=hintslight`, `rgba=rgb`, `lcdfilter=lcddefault`).

---

## 3. Repository Structure (`~/wayfire-glass-shell`)

```text
~/wayfire-glass-shell/
├── ARCHITECTURE.md                  # This architecture & step-by-step build plan
├── start-wayfire-glass.sh           # Production Wayland session launcher
├── test-nested.sh                   # Nested Wayfire debug launcher (inside current Wayland session)
├── plugin/                          # Stage 2: Wayfire 0.11.0 C++20 Liquid Glass plugin
│   ├── meson.build                  # Builds libliquid-glass.so + installs metadata XML
│   ├── metadata/
│   │   └── liquid-glass.xml         # Plugin config schema (blur, IOR, dispersion, corner radius)
│   └── src/
│       ├── plugin_main.cpp          # wayfire::plugin_interface_t + IPC method registration
│       ├── surface_matcher.hpp/.cpp # Identifies wlr-layer-shell (shell surfaces) & target views
│       ├── kawase_blur.hpp/.cpp     # Multi-pass Dual-Kawase downsample/upsample in GLES3
│       ├── glass_shader.hpp/.cpp    # Refraction (Snell/lens), chromatic dispersion, Fresnel rim, squircle SDF
│       └── glass_transformer.hpp/.cpp # wf::scene::transformer_base_node_t + padded damage + scanout bypass
└── shell/                           # Stage 3: Rust macOS-style Desktop Shell (SCTK + wgpu)
    ├── Cargo.toml
    └── src/
        ├── main.rs                  # Event loop (calloop), zero-idle-CPU dispatch, lifecycle
        ├── wayland/                 # smithay-client-toolkit layer-shell, seat, outputs, pointer/keyboard
        ├── ipc/                     # Wayfire Unix IPC socket client (active windows, workspaces, fullscreen)
        ├── apps/                    # XDG .desktop parser & strict high-res original icon theme loader
        ├── anim/                    # Spring physics solver (stiffness/damping/mass) with sleep-on-rest
        ├── render/                  # wgpu pipeline, text shaping (SF Pro / Inter), icon texture atlas
        └── modules/
            ├── menubar.rs           # Top macOS-style translucent bar (App menu, workspaces, status, clock)
            ├── dock.rs              # Bottom floating Dock (pinned + running apps, spring magnification)
            └── launcher.rs          # Spotlight / App launcher modal with instant search
```

---

## 4. Technical Architecture Details

### 4.1. C++20 Wayfire Plugin (`libliquid-glass.so`)
Built against real Wayfire `0.11.0` headers (`/usr/include/wayfire/`):
- **Scenegraph Attachment:** Subscribes to `wf::view_mapped_signal` / `wf::view_unmapped_signal` on `wf::get_core()`. Matches:
  1. `VIEW_ROLE_DESKTOP_ENVIRONMENT` surfaces backed by `wlr_layer_surface_v1` (recognized via `wlr_layer_surface_v1_try_from_wlr_surface(view->get_wlr_surface())`) whose namespace matches `wayfire-glass-*` (Dock, MenuBar, Launcher, Control Center).
  2. Explicitly opted-in toplevel windows (via `ipc-rules` / config rule matcher).
- **Render Pipeline (`wf::scene::transformer_base_node_t` at `TRANSFORMER_BLUR`):**
  - Attached to `view->get_transformed_node()->add_transformer(...)`.
  - Uses padded damage propagation (`transform_damage_region`) so sampling neighbors never causes edge artifacts.
  - Inside `render(const wf::scene::render_instruction_t& data)` -> `data.pass->custom_gles_subpass([&] { ... })`:
    1. Copies padded background region from `data.target` into an `wf::auxilliary_buffer_t` ping-pong pair.
    2. Runs Dual-Kawase downsample + upsample passes in OpenGL ES 3.0.
    3. Composites the foreground shell/window `gles_texture_t` over the refracted/blurred background using a fragment shader implementing:
       - Superellipse / Squircle SDF mask + smooth anti-aliased edge
       - Edge normal refraction & subtle RGB chromatic aberration (IOR + dispersion uniforms)
       - Specular Fresnel rim highlight & vibrancy/saturation boost
- **Fullscreen Game Zero-Overhead Guarantee:**
  - Transformer's `render_instance_t::try_scanout(wf::output_t*)` returns `wf::scene::direct_scanout::SKIP` whenever the surface is hidden or fullscreen game bypass is active.
  - Subscribes to `wf::fullscreen_layer_focused_signal` on each `wf::output_t`: when `has_promoted == true`, background refraction/blur work is skipped cleanly and the fullscreen game retains unobstructed direct scanout.
- **Runtime IPC (`wf::ipc::method_repository_t`):**
  - Registers `liquid-glass/set-region-params` and `liquid-glass/set-enabled` so the Rust shell can synchronize animated rounded-rect geometry (e.g., Dock width expanding smoothly during spring magnification) with the compositor shader without surface artifacts.

### 4.2. Rust Desktop Shell (`wayfire-glass-shell`)
- **Wayland Client (`smithay-client-toolkit` + `calloop`):**
  - Opens dedicated `zwlr_layer_surface_v1` surfaces tagged with namespaces `wayfire-glass-menubar`, `wayfire-glass-dock`, and on-demand `wayfire-glass-launcher`.
  - Uses `wgpu` on Wayland (`raw-window-handle` + `wl_surface`) preferring the low-power integrated GPU (`wgpu::PowerPreference::LowPower`) so the dedicated NVIDIA GTX 1650 remains free for games and renders consume minimal power/VRAM.
- **Zero-CPU Idle & Game Mode:**
  - `calloop` sleeps indefinitely on Wayland display fd + Wayfire IPC socket fd + DBus fd when no spring animation is active.
  - Only requests `wl_surface::frame` callbacks while a spring oscillator's velocity/displacement exceeds epsilon (`1e-3`).
  - Suspends background status polling and visual updates whenever Wayfire IPC reports a promoted fullscreen window.
- **Original Icon Pipeline:**
  - Reads `Icon=` from `.desktop` files, inspects user GTK/KDE config (`gtk-icon-theme-name` / `kdeglobals`) with fallback chain `-> hicolor -> /usr/share/pixmaps`, prefers `scalable/` SVGs (rasterized crisp at exact HiDPI pixel size via `resvg`) or largest PNGs (`256x256`, `128x128`, `64x64`), and uploads to a compact `wgpu` texture atlas.

---

## 5. Phased Implementation & Verification Plan

1. **Stage 1 — Environment, Fonts & Test Bench (Current):**
   - Install Wayfire `0.11.0`, `wf-config`, `wlroots0.20`, build tools, Rust, `kitty`, `awww`/`swaybg`, `apple-fonts` (fallback `inter-font` + `ttf-jetbrains-mono`).
   - Configure `~/.config/fontconfig/fonts.conf` for macOS-like rendering with `SF Pro Text` / `SF Pro Display`.
   - Configure `~/.config/wayfire.ini` with required plugins (`ipc`, `ipc-rules`, `command`, `animate`, `vswitch`, `expo`, `move`, `resize`, `fast-switcher`, `autostart`), macOS-tuned animations, Mission Control (`expo`), and direct scanout intact.
   - Create `~/wayfire-glass-shell/start-wayfire-glass.sh`, `/usr/share/wayland-sessions/wayfire-glass.desktop`, and `~/wayfire-glass-shell/test-nested.sh`.
2. **Stage 2 — C++20 Liquid Glass Plugin (1 module per step, `ninja -C build` after each step):**
   - Step 2.1: Meson skeleton + metadata XML + `plugin_main.cpp`
   - Step 2.2: `surface_matcher` (layer-shell + rule filtering + fullscreen bypass)
   - Step 2.3: `kawase_blur` (GLES3 downsample/upsample ping-pong buffers)
   - Step 2.4: `glass_shader` (squircle SDF, refraction, chromatic dispersion, Fresnel rim)
   - Step 2.5: `glass_transformer` + IPC dynamic rect sync + nested Wayfire visual verification
3. **Stage 3 — Rust Desktop Shell (1 module per step, `cargo check` after each step):**
   - Step 3.1: Cargo crate + `main.rs` + `wayland/` layer-shell + `wgpu` surface
   - Step 3.2: `apps/` XDG `.desktop` parser + original icon theme loader (verified against real system `.desktop` icons)
   - Step 3.3: `anim/` spring physics + `ipc/` Wayfire socket client
   - Step 3.4: `render/` SF Pro typography + SDF UI primitives + `menubar` module
    - Step 3.5: `dock` module (spring magnification, pinned/running apps, minimize/focus)
    - Step 3.6: `launcher` module + RSS/CPU profiling + fullscreen game bypass test
4. **Stage 4 — Live Shader IPC, Tray, Desktop PTY Widgets, Wallpaper Picker & 6-Tab Settings (1 module per step):**
   - Step 4.1 (`plugin/`): Live IPC `liquid-glass/set-global-params` in `plugin_main.cpp` & `surface_matcher.hpp/.cpp` (`blur_iterations`, `blur_offset`, `refraction_strength`, `dispersion`, `corner_radius`, `tint_alpha`) + `wayfire-glass-widget-*` defaults; verify with `ninja -C build`.
   - Step 4.2 (`shell/src/config.rs`): Unified persistent `~/.config/glass-shell/config.toml` schema (`widgets`, `wallpaper`, `appearance`, `animations`, `performance`, `system_hotkeys`, `custom_hotkeys`) + comment-preserving `IniEditor` for `~/.config/wayfire.ini`.
   - Step 4.3 (`shell/src/wayland.rs`, `render.rs`, `ipc.rs`, `anim.rs`): Dynamic `SurfaceRole::Widget(u32)` & `SurfaceRole::Wallpaper`, pointer scroll wheel `PointerAxis`, `update_layer_surface`, iGPU adapter telemetry (`gpu_name`/`is_igpu`), live global glass IPC sync, global spring tuning.
   - Step 4.4 (`shell/src/widgets.rs`): `Layer::Bottom` desktop PTY widget engine (`openpty` + `vte` ANSI/OSC4 truecolor parser + `SF Mono` `wgpu` cell renderer, interactive drag/resize edit mode, `SIGSTOP`/`SIGCONT` freeze on fullscreen games, CLI presets `vis`/`cava`/`tty-clock`/`btop`/`fastfetch`).
   - Step 4.5 (`shell/src/wallpaper.rs`): `Super + W` (`--toggle-wallpapers`) Liquid Glass wallpaper gallery with background `image` thumbnail worker + `~/Pictures/Wallpapers` seeding + smooth `awww img --transition-type fade` / non-blinking `swaybg` transition + auto-rotation timer.
   - Step 4.6 (`shell/src/settings.rs`, `menubar.rs`, `dock.rs`, `main.rs`, configs): Unified 6-tab macOS-style Settings window (`Виджеты стола`, `Обои`, `Внешний вид и Liquid Glass`, `Анимации`, `Горячие клавиши`, `Производительность и Игры`), startup wallpaper/widget restore in `start-wayfire-glass.sh` + `~/.config/wayfire.ini`, nested Wayfire test & memory/CPU/fullscreen verification.
