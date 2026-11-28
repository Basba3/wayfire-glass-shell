#!/bin/bash
# High-speed screenshot tool for Wayfire Glass Shell
mkdir -p "$HOME/Pictures/Screenshots"
TIMESTAMP=$(date +'%Y-%m-%d_%H-%M-%S')
FILENAME="$HOME/Pictures/Screenshots/screenshot_${TIMESTAMP}.png"

if [ "$1" = "area" ]; then
    GEOM=$(slurp -b 00000044 -c 7aa2f7 -w 2 -s 00000000)
    if [ -n "$GEOM" ]; then
        grim -g "$GEOM" "$FILENAME" && wl-copy < "$FILENAME"
        notify-send -a "Wayfire Glass" "Скриншот области" "Сохранен в $FILENAME и скопирован в буфер" -i "$FILENAME" 2>/dev/null || true
    fi
else
    grim "$FILENAME" && wl-copy < "$FILENAME"
    notify-send -a "Wayfire Glass" "Скриншот экрана" "Сохранен в $FILENAME и скопирован в буфер" -i "$FILENAME" 2>/dev/null || true
fi
