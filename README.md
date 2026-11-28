# 🪟 Wayfire Liquid Glass Desktop Environment

<div align="center">

![Wayfire Liquid Glass](https://img.shields.io/badge/Wayfire-0.11.0-blue?style=for-the-badge&logo=wayland)
![Language](https://img.shields.io/badge/Rust-1.80%2B-orange?style=for-the-badge&logo=rust)
![Language](https://img.shields.io/badge/C%2B%2B-20-00599C?style=for-the-badge&logo=c%2B%2B)
![Vulkan](https://img.shields.io/badge/Vulkan-wgpu-red?style=for-the-badge&logo=vulkan)
![GPU](https://img.shields.io/badge/Zero_FPS_Drop-Gaming_Ready-success?style=for-the-badge)

**Сверхбыстрый, модульный десктоп-шелл в визуальном стиле macOS (Liquid Glass / VisionOS) с физическим шейдером преломления стекла, пружинными анимациями и нулевым влиянием на FPS в играх.**

<br/>

<img src="assets/screenshots/desktop.png" alt="Desktop Overview" width="92%" />

<br/>

| Spotlight Лаунчер | Панель настроек Glass |
| :---: | :---: |
| <img src="assets/screenshots/launcher.png" width="460" /> | <img src="assets/screenshots/settings.png" width="460" /> |

| Виджеты рабочего стола (PTY HUD) | Галерея динамических обоев |
| :---: | :---: |
| <img src="assets/screenshots/widgets.png" width="460" /> | <img src="assets/screenshots/wallpapers.png" width="460" /> |

</div>

---

## 🌟 Ключевые особенности

- 💎 **Настоящее оптическое стекло (Liquid Glass):**
  - Пользовательский C++20 плагин для Wayfire (`libliquid-glass.so`), использующий двухпроходное размытие Dual-Kawase, физическое преломление света (Snell's Law / Fresnel), фаску и дисперсию хроматической аберрации прямо на контуре окон.
  - Нейтральный прозрачный баланс цвета без паразитного синего оттенка.
- ⚡ **0% потерь FPS в полноэкранных играх:**
  - Никаких Electron, GTK4 или Qt в шелле!
  - Полностью написан на **Rust** с использованием `smithay-client-toolkit` и аппаратного `wgpu` (Vulkan).
  - Рендерится исключительно на встроенной графике (iGPU), оставляя дискретную видеокарту (NVIDIA GeForce GTX 1650 / RTX) свободной на 100% с прямым выводом Direct Scanout.
  - Встроенная автоматическая заморозка виджетов (`SIGSTOP`) и отключение шейдера в Fullscreen-играх.
- 🍏 **macOS-стиль & Парящий интерфейс:**
  - **Floating MenuBar:** парящая верхняя панель со скругленными углами, часами, батареей, переключателем Spaces и треем.
  - **Dynamic Dock:** док-станция с оригинальными системными иконками приложений в высоком разрешении, физическим увеличением при наведении, анимацией подскакивания и контекстным меню по правому клику.
  - **Window Controls:** кнопки управления окнами (закрыть, свернуть, развернуть) аккуратно расположены слева.
- 📊 **Встроенные PTY-виджеты на рабочем столе:**
  - Эквалайзеры `vis` / `cava`, системный монитор `btop`, часы `tty-clock`, системный `fastfetch`, температуры `sensors`, свободное место `df -h` и календарь `cal -3` прямо в прозрачных стеклянных панелях.
- ⌨️ **Аппаратные Fn-хоткеи и Asus TUF интеграция:**
  - Управление яркостью экрана, звуком, микрофоном, спящим режимом и турбинами вентиляторов (Quiet / Performance).

---

## 🚀 Быстрая установка

Поддерживаются Arch Linux, CachyOS, Fedora, Ubuntu и Debian.

```bash
git clone git@github.com:Basba3/wayfire-glass-shell.git
cd wayfire-glass-shell
chmod +x install.sh
./install.sh
```

После завершения выберите сессию **Wayfire Liquid Glass** на экране входа (SDDM / GDM).

---

## ⌨️ Горячие клавиши

| Комбинация | Действие |
| :--- | :--- |
| `Win + D` или `Alt + Space` | Spotlight / Лаунчер приложений |
| `Alt + Tab` / `Alt + Shift + Tab` | Плавное переключение окон |
| `Win + Enter` / `Win + T` | Терминал (`kitty`) |
| `Win + ,` | Центр настроек Liquid Glass |
| `Win + W` | Быстрая галерея обоев |
| `Win + E` | Mission Control / Обзор окон |
| `Win + Space` | Переключение раскладки клавиатуры (US / RU) |
| `PrintScreen` | Скриншот всего экрана |
| `Shift + PrintScreen` | Скриншот выбранной области в буфер |
| `Fn + F2` / `Fn + F3` | Убавление / прибавление громкости |
| `Fn + F7` / `Fn + F8` | Убавление / прибавление яркости |
| `Fn + F5` | Mute микрофона / Турбо-режим вентиляторов |
| `Fn + F11` | Спящий режим |

---

## 📈 Потребление ресурсов

| Параметр | Значение |
| :--- | :--- |
| **CPU в простое** | **0.0%** (полный сон через epoll/calloop) |
| **ОЗУ (RAM)** | **~35–45 МБ** (в 10-15 раз меньше любого Electron/Web шелла) |
| **GPU** | Исключительно iGPU (Vulkan), дискретная GPU свободна |

---

## 🛠 Архитектура

```
wayfire-glass-shell/
├── plugin/                 # C++20 плагин Wayfire (Dual-Kawase + Glass Shader)
│   ├── src/glass_shader.cpp
│   └── src/surface_matcher.cpp
├── shell/                  # Rust 2021 десктоп-шелл (wgpu + smithay)
│   ├── src/main.rs
│   ├── src/modules/        # MenuBar, Dock, Launcher
│   ├── src/widgets.rs      # PTY Pointers & HUD
│   └── src/settings.rs     # Центр управления настройками
├── install.sh              # Универсальный установщик
└── start-wayfire-glass.sh  # Скрипт запуска сессии
```

Лицензия: MIT.
