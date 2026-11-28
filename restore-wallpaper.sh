#!/usr/bin/env bash
set -euo pipefail

CFG="$HOME/.config/glass-shell/config.toml"
WALL="$HOME/wayfire-glass-shell/assets/wallpaper.png"

if [[ -f "$CFG" ]]; then
    PARSED="$(awk -F'=' '/^[[:space:]]*current_path[[:space:]]*=/{
        val=$2
        sub(/^[[:space:]]*"/, "", val)
        sub(/"[[:space:]]*(#.*)?$/, "", val)
        print val
        exit
    }' "$CFG" || true)"
    if [[ -n "$PARSED" && -f "$PARSED" ]]; then
        WALL="$PARSED"
    fi
fi

if [[ ! -f "$WALL" ]]; then
    exit 0
fi

if command -v awww-daemon >/dev/null 2>&1 && command -v awww >/dev/null 2>&1; then
    if ! awww query >/dev/null 2>&1; then
        awww-daemon >/dev/null 2>&1 &
    fi
    for _ in $(seq 1 12); do
        if awww img "$WALL" --resize crop --transition-type none >/dev/null 2>&1; then
            exit 0
        fi
        sleep 0.08
    done
fi

if command -v swaybg >/dev/null 2>&1; then
    exec swaybg -i "$WALL" -m fill
fi
