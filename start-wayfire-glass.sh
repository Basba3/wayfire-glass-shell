#!/usr/bin/env bash
set -euo pipefail

PROJECT_DIR="$HOME/wayfire-glass-shell"
LOG_DIR="$PROJECT_DIR/logs"
mkdir -p "$LOG_DIR"

export XDG_CURRENT_DESKTOP=Wayfire
export XDG_SESSION_DESKTOP=wayfire
export XDG_SESSION_TYPE=wayland

export MOZ_ENABLE_WAYLAND=1
export QT_QPA_PLATFORM=wayland
export GDK_BACKEND=wayland,x11
export SDL_VIDEODRIVER=wayland
export CLUTTER_BACKEND=wayland
export ELECTRON_OZONE_PLATFORM_HINT=auto

# Expose custom Liquid Glass plugin & metadata from isolated project directory
export WAYFIRE_PLUGIN_PATH="$PROJECT_DIR/plugin/build"
export WAYFIRE_PLUGIN_XML_PATH="$PROJECT_DIR/plugin/metadata:/usr/share/wayfire/metadata"

# Ensure direct scanout remains active for fullscreen games
unset WAYFIRE_DISABLE_DIRECT_SCANOUT

# Pre-warm iGPU Vulkan preference cleanly and let autostart restore wallpaper + widgets
exec wayfire -c "$HOME/.config/wayfire.ini" >"$LOG_DIR/wayfire-session.log" 2>&1
