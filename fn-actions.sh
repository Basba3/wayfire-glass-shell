#!/bin/bash
# Hardware actions for Fn keys & shortcuts on ASUS TUF Gaming FX505DT

case "$1" in
    vol-down)
        pamixer -d 5
        VOL=$(pamixer --get-volume)
        notify-send -a "Система" -h string:x-canonical-private-synchronous:vol "Громкость" "${VOL}%" -h int:value:"$VOL" 2>/dev/null || true
        ;;
    vol-up)
        pamixer -i 5
        VOL=$(pamixer --get-volume)
        notify-send -a "Система" -h string:x-canonical-private-synchronous:vol "Громкость" "${VOL}%" -h int:value:"$VOL" 2>/dev/null || true
        ;;
    mic-mute)
        pamixer --default-source -t
        MUTED=$(pamixer --default-source --get-mute)
        if [ "$MUTED" = "true" ]; then
            notify-send -a "Система" -h string:x-canonical-private-synchronous:mic "Микрофон" "Отключен (Mute)" 2>/dev/null || true
        else
            notify-send -a "Система" -h string:x-canonical-private-synchronous:mic "Микрофон" "Включен" 2>/dev/null || true
        fi
        ;;
    fan-toggle)
        CUR_PROF=$(asusctl profile get 2>/dev/null | grep -i "Active profile" | awk '{print $NF}')
        if [ "$CUR_PROF" = "Performance" ]; then
            asusctl profile set Quiet
            notify-send -a "ASUS TUF" -h string:x-canonical-private-synchronous:fan "Вентиляторы" "Тихий режим (Минимум / Quiet)" 2>/dev/null || true
        else
            asusctl profile set Performance
            notify-send -a "ASUS TUF" -h string:x-canonical-private-synchronous:fan "Вентиляторы" "Турбо режим (Максимум / Performance)" 2>/dev/null || true
        fi
        ;;
    bright-down)
        brightnessctl set 5%-
        CUR=$(brightnessctl g)
        MAX=$(brightnessctl m)
        PCT=$(( CUR * 100 / MAX ))
        notify-send -a "Система" -h string:x-canonical-private-synchronous:bright "Яркость" "${PCT}%" -h int:value:"$PCT" 2>/dev/null || true
        ;;
    bright-up)
        brightnessctl set +5%
        CUR=$(brightnessctl g)
        MAX=$(brightnessctl m)
        PCT=$(( CUR * 100 / MAX ))
        notify-send -a "Система" -h string:x-canonical-private-synchronous:bright "Яркость" "${PCT}%" -h int:value:"$PCT" 2>/dev/null || true
        ;;
    sleep)
        notify-send -a "Система" "Спящий режим" "Переход в режим сна..." 2>/dev/null || true
        systemctl suspend
        ;;
    kbd-toggle)
        asusctl leds next 2>/dev/null || true
        BRIGHT=$(asusctl leds get 2>/dev/null | awk '{print $NF}')
        notify-send -a "ASUS TUF" -h string:x-canonical-private-synchronous:kbd "Подсветка клавиатуры" "$BRIGHT" 2>/dev/null || true
        ;;
    kbd-set)
        # $2 = off | low | med | high
        asusctl leds set "${2:-med}" 2>/dev/null || true
        notify-send -a "ASUS TUF" -h string:x-canonical-private-synchronous:kbd "Подсветка клавиатуры" "${2:-med}" 2>/dev/null || true
        ;;
esac
