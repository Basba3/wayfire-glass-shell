# 🪟 Wayfire Liquid Glass Desktop Environment

<div align="center">

![Wayfire Liquid Glass](https://img.shields.io/badge/Wayfire-0.11.0-blue?style=for-the-badge&logo=wayland)
![Language](https://img.shields.io/badge/Rust-1.80%2B-orange?style=for-the-badge&logo=rust)
![Language](https://img.shields.io/badge/C%2B%2B-20-00599C?style=for-the-badge&logo=c%2B%2B)
![Vulkan](https://img.shields.io/badge/Vulkan-wgpu-red?style=for-the-badge&logo=vulkan)
![GPU](https://img.shields.io/badge/Zero_FPS_Drop-Gaming_Ready-success?style=for-the-badge)

**Сверхбыстрый, модульный десктоп-шелл в визуальном стиле macOS (Liquid Glass / VisionOS) с физическим шейдером преломления стекла, пружинными анимациями и нулевым влиянием на FPS в играх.**

<br/>

<img src="assets/screenshots/desktop.jpg" alt="Desktop Overview" width="94%" />

<br/>

| Spotlight Лаунчер | Панель настроек Glass |
| :---: | :---: |
| <img src="assets/screenshots/launcher.jpg" width="460" /> | <img src="assets/screenshots/settings.jpg" width="460" /> |

<br/>

<div align="center">
<h3>Прозрачный Liquid Glass Терминал с Fastfetch</h3>
<img src="assets/screenshots/terminal.jpg" width="600" />
</div>

</div>

---

## 🌟 Ключевые особенности

- 💎 **Настоящее оптическое стекло (Liquid Glass):**
  - Пользовательский C++20 плагин для Wayfire (`libliquid-glass.so`), использующий двухпроходное размытие Dual-Kawase, физическое преломление света (Snell's Law / Fresnel), внутренний глянцевый градиент глубины, призматическую фаску и хроматическую аберрацию прямо на контуре панелей.
  - 3 быстрых пресета внешнего вида («Кристалл macOS», «Матовое стекло», «Минимум iGPU») и точная ручная настройка каждого параметра в реальном времени.
- ⚡ **0% потерь FPS в полноэкранных играх:**
  - Никаких Electron, GTK4 или Qt в шелле!
  - Полностью написан на **Rust** с использованием `smithay-client-toolkit` и аппаратного `wgpu` (Vulkan), без лишних аллокаций на кадр и с кэшированием метрик шрифтов.
  - Рендерится исключительно на встроенной графике (iGPU), оставляя дискретную видеокарту (NVIDIA GeForce GTX 1650 / RTX) свободной на 100% с прямым выводом Direct Scanout.
  - Автоматическая заморозка виджетов (`SIGSTOP`), нулевой перерендер статичных/тихих аудио-эквалайзеров (FNV-1a диффинг), умный авто-детект игр в Borderless Window (Dota 2, CS2, Deadlock) с полным отвязыванием кликов Dock и временным отключением шейдера Liquid Glass при фокусе на игре.
- 🍏 **macOS-стиль & Парящий интерфейс:**
  - **Floating MenuBar:** парящая верхняя панель со скругленными углами, плавно скользящей пружинной капсулой рабочих столов (Spaces), пилюлей Wi-Fi/BT, индикатором плеера (MPRIS Now Playing), регулятором громкости PipeWire (клик — Mute, колесо — ±5%), батареей, часами и системным треем.
  - **Control Center (`Win + Shift + C` / клик по слайдерам в MenuBar):** быстрые тумблеры Wi-Fi, Bluetooth, Ночной свет (`wlsunset`), Кофеин (`systemd-inhibit`), Игровой режим (Game Mode), Микрофон Mute, ползунки яркости/громкости, управление медиа-плеером, выбор режима ASUS TUF (Quiet / Balanced / Performance) + лимит заряда АКБ 80%, переключение 60/120 Гц и скриншот области.
  - **Вкладка «Система» в Настройках (`Win + ,`):** детальный список сетей Wi-Fi и сопряжённых Bluetooth-устройств, настройка герцовки экрана, профилей питания, лимита АКБ 80% и подсветки клавиатуры.
  - **Dynamic Dock:** док-станция с оригинальными системными иконками приложений в высоком разрешении (SVG/PNG/Indexed PNG), физическим увеличением, капсульными индикаторами активных окон, скролл-жестами (свернуть/развернуть колесом) и контекстным меню.
  - **Smart Spotlight Launcher:** поиск приложений с мгновенным калькулятором (`256 * 12`), запуском терминальных команд (`>команда`) и поиском по истории буфера обмена (`cb` / `clip [запрос]` через `cliphist`).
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
| `Win + ,` | Центр настроек Liquid Glass (ПКМ по слайдерам / 7 вкладок) |
| `Win + Shift + C` | Быстрый Пункт управления (Control Center) |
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
│   ├── src/sysinfo.rs      # Асинхронный системный контроллер (Wi-Fi/BT/MPRIS/ASUS TUF)
│   ├── src/modules/        # MenuBar, Dock, Launcher, Control Center
│   ├── src/widgets.rs      # PTY Pointers & HUD
│   └── src/settings.rs     # Центр управления настройками (7 вкладок)
├── install.sh              # Универсальный установщик
└── start-wayfire-glass.sh  # Скрипт запуска сессии
```

Лицензия: MIT.
