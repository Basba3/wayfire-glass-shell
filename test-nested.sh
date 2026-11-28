#!/usr/bin/env bash
set -euo pipefail

PROJECT_DIR="$HOME/wayfire-glass-shell"
LOG_DIR="$PROJECT_DIR/logs"
mkdir -p "$LOG_DIR"

CONFIG_FILE="${WAYFIRE_CONFIG_FILE:-$HOME/.config/wayfire.ini}"

if [[ ! -f "$CONFIG_FILE" ]]; then
    echo "Error: Wayfire config not found at $CONFIG_FILE" >&2
    exit 1
fi

# Detect outer display server so Wayfire launches safely in a nested window
if [[ -n "${WAYLAND_DISPLAY:-}" ]]; then
    export WLR_BACKENDS=wayland
elif [[ -n "${DISPLAY:-}" ]]; then
    export WLR_BACKENDS=x11
else
    echo "Error: Neither WAYLAND_DISPLAY nor DISPLAY is set; cannot start nested Wayfire." >&2
    exit 1
fi

export XDG_CURRENT_DESKTOP=Wayfire
export XDG_SESSION_DESKTOP=wayfire
export XDG_SESSION_TYPE=wayland
export WLR_WL_OUTPUTS=1

export WAYFIRE_PLUGIN_PATH="$PROJECT_DIR/plugin/build"
export WAYFIRE_PLUGIN_XML_PATH="$PROJECT_DIR/plugin/metadata:/usr/share/wayfire/metadata"

# Keep nested output independent from host X11/Wayland game scanout overrides
unset WAYFIRE_DISABLE_DIRECT_SCANOUT

echo "[wayfire-glass] Starting nested Wayfire with config: $CONFIG_FILE (backend=$WLR_BACKENDS)"
echo "[wayfire-glass] Logs: $LOG_DIR/wayfire-nested.log"
echo "[wayfire-glass] Press Ctrl+Alt+Backspace inside the nested window (or Ctrl+C here) to exit."

exec wayfire -c "$CONFIG_FILE" "$@" > >(tee "$LOG_DIR/wayfire-nested.log") 2>&1
