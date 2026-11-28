if status is-interactive
    set fish_greeting

    alias clear "printf '\033[2J\033[3J\033[1;1H'"
    if command -v eza &>/dev/null
        alias ls 'eza --icons=auto'
    end

    if type -q waifu-fastfetch
        alias fetch 'waifu-fastfetch'
        alias wf 'waifu-fastfetch'
        set -l _waifu_arts $HOME/.cache/waifufetch-pool/waifu_*.art
        if test (count $_waifu_arts) -gt 0 -a "$TERM" != "dumb"
            set -l _pick $_waifu_arts[(random 1 (count $_waifu_arts))]
            fastfetch --file-raw "$_pick" --pipe false 2>/dev/null; or fastfetch
            if test -x "$HOME/.local/bin/waifufetch-prefetch"
                setsid -f "$HOME/.local/bin/waifufetch-prefetch" </dev/null >/dev/null 2>&1
            end
        else if test "$TERM" != "dumb"
            waifu-fastfetch
        end
    else if command -q fastfetch; and test "$TERM" != "dumb"
        alias fetch 'fastfetch'
        fastfetch
    end
end
