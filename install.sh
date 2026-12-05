#!/usr/bin/env bash
# ==============================================================================
# Wayfire Glass Shell Installer & Environment Setup
# Compatible with Arch Linux / CachyOS / Fedora / Ubuntu / Debian
# ==============================================================================
set -euo pipefail

BOLD='\033[1m'
CYAN='\033[0;36m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
RED='\033[0;31m'
NC='\033[0m'

echo -e "${CYAN}${BOLD}╔════════════════════════════════════════════════════════════╗${NC}"
echo -e "${CYAN}${BOLD}║           Wayfire Liquid Glass Desktop Environment         ║${NC}"
echo -e "${CYAN}${BOLD}║              macOS-inspired Native Rust + C++ Shell        ║${NC}"
echo -e "${CYAN}${BOLD}╚════════════════════════════════════════════════════════════╝${NC}"

PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
USER_HOME="${HOME}"

# 1. Detect Distribution
echo -e "\n${BOLD}[1/5] Определение дистрибутива Linux...${NC}"
if [ -f /etc/os-release ]; then
    . /etc/os-release
    OS_ID="${ID:-unknown}"
    OS_LIKE="${ID_LIKE:-}"
else
    OS_ID="unknown"
    OS_LIKE=""
fi
echo -e "Дистрибутив: ${GREEN}${PRETTY_NAME:-$OS_ID}${NC}"

# 2. Package installation
echo -e "\n${BOLD}[2/5] Проверка и установка зависимостей...${NC}"
install_deps() {
    if [[ "$OS_ID" == "cachyos" || "$OS_ID" == "arch" || "$OS_LIKE" =~ "arch" ]]; then
        echo "Используется pacman/paru..."
        sudo pacman -S --needed --noconfirm \
            wayfire wf-config wayland wayland-protocols wlroots \
            rust cargo clang cmake meson ninja pkgconf git \
            cava chafa fastfetch btop tty-clock grim slurp wl-clipboard cliphist \
            wlsunset wlr-randr playerctl networkmanager bluez \
            brightnessctl pamixer asusctl \
            ttf-font-awesome adobe-source-code-pro-fonts || true
    elif [[ "$OS_ID" == "fedora" || "$OS_LIKE" =~ "fedora" ]]; then
        echo "Используется dnf..."
        sudo dnf install -y \
            wayfire wayfire-devel wayland-devel wayland-protocols-devel \
            rust cargo clang cmake meson ninja-build pkgconf-pkg-config git \
            cava chafa fastfetch btop grim slurp wl-clipboard cliphist \
            wlsunset wlr-randr playerctl NetworkManager bluez \
            brightnessctl pamixer || true
    elif [[ "$OS_ID" == "ubuntu" || "$OS_ID" == "debian" || "$OS_LIKE" =~ "debian" ]]; then
        echo "Используется apt..."
        sudo apt-get update
        sudo apt-get install -y \
            wayfire libwayfire-dev libwlroots-dev libwayland-dev wayland-protocols \
            build-essential cargo rustc clang cmake meson ninja-build pkg-config git \
            chafa btop grim slurp wl-clipboard cliphist \
            wlsunset wlr-randr playerctl network-manager bluez \
            brightnessctl pamixer || true
    else
        echo -e "${YELLOW}Неизвестный дистрибутив. Убедитесь, что установлены Wayfire, Rust, Ninja и Meson.${NC}"
    fi
}
install_deps

# 3. Build C++ Liquid Glass Plugin
echo -e "\n${BOLD}[3/5] Компиляция C++20 плагина преломления Liquid Glass...${NC}"
cd "${PROJECT_DIR}/plugin"
meson setup build --buildtype=release --wipe || meson setup build --buildtype=release
ninja -C build

# 4. Build Rust Shell
echo -e "\n${BOLD}[4/6] Компиляция Rust шелла (wgpu + smithay-client-toolkit)...${NC}"
cd "${PROJECT_DIR}/shell"
cargo build --release
sudo install -m 755 "${PROJECT_DIR}/shell/target/release/wayfire-glass-shell" /usr/local/bin/wayfire-glass-shell

# 5. Session Setup & Desktop Entry
echo -e "\n${BOLD}[5/6] Регистрация сессии Wayland...${NC}"
chmod +x "${PROJECT_DIR}/start-wayfire-glass.sh"
chmod +x "${PROJECT_DIR}/restore-wallpaper.sh"
chmod +x "${PROJECT_DIR}/screenshot.sh"
chmod +x "${PROJECT_DIR}/fn-actions.sh"
chmod +x "${PROJECT_DIR}/update-input.sh"

sudo mkdir -p /usr/share/wayland-sessions
sed "s|/home/klew/wayfire-glass-shell|${PROJECT_DIR}|g" "${PROJECT_DIR}/wayfire-glass.desktop" \
    | sudo tee /usr/share/wayland-sessions/wayfire-glass.desktop >/dev/null

mkdir -p "${USER_HOME}/.config/glass-shell"
mkdir -p "${USER_HOME}/Pictures/Screenshots"
mkdir -p "${USER_HOME}/Pictures/Wallpapers"

if [ ! -f "${USER_HOME}/.config/wayfire.ini" ]; then
    sed "s|/home/klew/wayfire-glass-shell|${PROJECT_DIR}|g" "${PROJECT_DIR}/config/wayfire.ini" \
        > "${USER_HOME}/.config/wayfire.ini"
fi

if [ ! -f "${USER_HOME}/.config/glass-shell/config.toml" ] && [ -f "${PROJECT_DIR}/config/config.toml" ]; then
    sed "s|/home/klew|${USER_HOME}|g" "${PROJECT_DIR}/config/config.toml" \
        > "${USER_HOME}/.config/glass-shell/config.toml"
fi

# 6. Terminal & Waifu-Fastfetch Setup
echo -e "\n${BOLD}[6/6] Настройка Liquid Glass терминала (Kitty + Fastfetch + Waifu art cache)...${NC}"
mkdir -p "${USER_HOME}/.config/kitty"
mkdir -p "${USER_HOME}/.local/bin"
mkdir -p "${USER_HOME}/.cache/waifufetch-pool"

# Копируем конфиг Kitty с поддержкой прозрачности и размытия
if [ ! -f "${USER_HOME}/.config/kitty/kitty.conf" ]; then
    cp -f "${PROJECT_DIR}/terminal/kitty/kitty.conf" "${USER_HOME}/.config/kitty/kitty.conf"
fi

# Устанавливаем сверхбыстрый waifu-fastfetch и предзагрузчик артов
cp -f "${PROJECT_DIR}/terminal/bin/waifu-fastfetch" "${USER_HOME}/.local/bin/waifu-fastfetch"
cp -f "${PROJECT_DIR}/terminal/bin/waifufetch-prefetch" "${USER_HOME}/.local/bin/waifufetch-prefetch"
chmod +x "${USER_HOME}/.local/bin/waifu-fastfetch" "${USER_HOME}/.local/bin/waifufetch-prefetch"

# Интеграция в fish и bash
if command -v fish &>/dev/null; then
    mkdir -p "${USER_HOME}/.config/fish"
    if ! grep -q "waifu-fastfetch" "${USER_HOME}/.config/fish/config.fish" 2>/dev/null; then
        cat "${PROJECT_DIR}/terminal/config.fish" >> "${USER_HOME}/.config/fish/config.fish"
    fi
fi

if [ -f "${USER_HOME}/.bashrc" ]; then
    if ! grep -q "waifu-fastfetch" "${USER_HOME}/.bashrc"; then
        echo 'export PATH="$HOME/.local/bin:$PATH"' >> "${USER_HOME}/.bashrc"
        echo '[[ $- == *i* ]] && which waifu-fastfetch &>/dev/null && waifu-fastfetch' >> "${USER_HOME}/.bashrc"
    fi
fi

# Первичная генерация кэша арт-пула
if [ -x "${USER_HOME}/.local/bin/waifufetch-prefetch" ]; then
    "${USER_HOME}/.local/bin/waifufetch-prefetch" &
fi

echo -e "\n${GREEN}${BOLD}✓ Установка и тюнинг терминала успешно завершены!${NC}"
echo -e "Вы можете войти в сессию ${CYAN}Wayfire Liquid Glass${NC} через экран входа SDDM / GDM / LightDM."
