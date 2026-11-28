#!/bin/bash
# Helper to adjust mouse speed, acceleration profile, scroll, and keyboard backlight in Wayfire & ASUS
INI="$HOME/.config/wayfire.ini"

case "$1" in
    mouse-speed)
        SPEED="$2"
        # Update mouse_cursor_speed in [input]
        if grep -q "mouse_cursor_speed" "$INI"; then
            sed -i -E "s/mouse_cursor_speed[ ]*=.*/mouse_cursor_speed = $SPEED/" "$INI"
        else
            sed -i -E "/\[input\]/a mouse_cursor_speed = $SPEED" "$INI"
        fi
        ;;
    mouse-profile)
        PROFILE="$2" # flat | adaptive
        if grep -q "mouse_accel_profile" "$INI"; then
            sed -i -E "s/mouse_accel_profile[ ]*=.*/mouse_accel_profile = $PROFILE/" "$INI"
        else
            sed -i -E "/\[input\]/a mouse_accel_profile = $PROFILE" "$INI"
        fi
        ;;
    mouse-scroll)
        SPEED="$2"
        if grep -q "mouse_scroll_speed" "$INI"; then
            sed -i -E "s/mouse_scroll_speed[ ]*=.*/mouse_scroll_speed = $SPEED/" "$INI"
        else
            sed -i -E "/\[input\]/a mouse_scroll_speed = $SPEED" "$INI"
        fi
        ;;
    kbd-led)
        BRIGHT="$2" # off | low | med | high
        asusctl leds set "$BRIGHT" 2>/dev/null || true
        ;;
esac
