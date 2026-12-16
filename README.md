<div align="center">

<img src="assets/logo.png" width="96" alt="G-Helper X3D Logo" />

# G-Helper X3D

**Pure-Rust Liquid Glass hardware control center for AMD Ryzen 7 9800X3D & ASUS ROG desktop systems**

![Rust](https://img.shields.io/badge/Rust-2024-orange?logo=rust)
![Platform](https://img.shields.io/badge/Windows%2011-DX12%20%2F%20DirectComposition-0078D6?logo=windows)
![Hardware](https://img.shields.io/badge/Ryzen%207%209800X3D-RTX%205070%20Ti%20%E2%80%A2%20B650E--I-EB263C)
![License](https://img.shields.io/badge/License-GPL--3.0--or--later-blue)

<br />

<img src="docs/screenshots/control-dashboard.png" width="880" alt="G-Helper X3D Control Dashboard" />

</div>

---

**G-Helper X3D** is a lightweight, single-binary Rust replacement for ASUS Armoury Crate and Ryzen Master bloatware, built for desktop **AMD Ryzen 7 9800X3D** + **ASUS ROG** motherboards (developed and verified on **ROG STRIX B650E-I GAMING WIFI**, **NVIDIA GeForce RTX 5070 Ti**, **ASUS ROG RYUO III 22×16 Pixel Matrix**, and **LG C1 OLED TV**), rendered with a custom borderless **Liquid Glass** DirectComposition DX12 UI (`rust-glass`).

---

## Highlights

### Liquid Glass Borderless UI
- **Unified Transparent Composition**: Frameless DirectComposition DX12 swapchain (`Rgba16Float` → premultiplied alpha) with zero squared-off Win32 titlebar/border chrome, integrated drag/telemetry top bar, fused window-control capsule, and 8-way resize handles.
- **Live Desktop Lensing**: Captures the desktop behind the window via `WDA_EXCLUDEFROMCAPTURE` + persistent `CreateDIBSection` BGRA upload + GPU `refraction_uv` reprojection so curved glass bevels, cards, and navigation droplets refract real desktop content at full monitor refresh rate.
- **Customizable Glass Optics**: Real-time sliders for **Liquidity** (curved refraction, 16-tap chromatic dispersion, spring wobble, pointer-reactive light tilt), **Glass Frost**, **Card Opacity**, **Shell Veil**, **Liquid Glass Cards**, **Clear Glass / Win11 Acrylic / Win11 Mica**, and procedural or custom image backdrops.

### AMD Ryzen 7 9800X3D (Zen 5 Granite Ridge)
- **Performance Modes & Eco Presets**: **Silent (`65W` Eco)**, **Balanced (`120W`)**, and **Turbo (`162W` +200 MHz)** profiles syncing Windows power overlays, CPU Boost modes, PBO limits, Curve Optimizer, GPU power limits, and motherboard fan curves.
- **Multi-Backend Tuning**: Dynamic Ryzen Master SDK (`Platform.dll`) for PPT / TDC / EDC, PBO Boost Override (`0–200 MHz`), and PBO Scalar (`1–10x`), paired with `AMD_ACPI` WMI and **PawnIO** (`GraniteRidge` / `RyzenSMU.bin`) for All-Core & Per-Core Curve Optimizer (`-50..+30`) and TjMax (`65–95°C`).

### ASUS Motherboard Fans, GPU, Aura RGB & RYUO III Pixel Matrix
- **B650E-I 8-Point Fan Curves (`ASUSManagement` WMI)**: Interactive 8-point curves for **CPU Fan**, **Chassis Fan**, and **AIO Pump**, factory Silent/Standard/Turbo restore, and live Nuvoton SuperIO RPM & temperature telemetry.
- **NVIDIA RTX 5070 Ti (`nvml.dll`)**: Live temperature, power draw, clocks, VRAM, and fan telemetry with per-profile **`250–300W`** Power Limit control.
- **Motherboard Aura RGB (`0B05:19AF`) & Windows Dynamic Lighting**: Native USB HID `0xEC` RGB control (Static, Breathe, Color Cycle, Rainbow, Strobe, true blackout Off) with `AsusLedControlWmi::WdlSwitchControl` takeover toggle.
- **ROG RYUO III 22×16 Pixel Matrix (`0B05:1A51`)**: Native USB HID + WinUSB 255-LED driver featuring:
  - Continuous **`0°–359°`** mounting-angle calibration dial with saved default & `Align ↑ Test`
  - Circular live UI preview & **Live Screen Mirror** circular region picker
  - Chunky pixel font for live 9800X3D/GPU telemetry & clock, built-in shader effects (Rainbow Spiral, Plasma, Matrix Rain, Fire, Radar, Starfield, Breathing), scrolling text, and custom GIF/PNG/JPG playback (auto-discovers Armoury Crate RYUO III GIFs)

### Desktop Ecosystem
- **LG C1 OLED Auto-Wake**: Wake-on-LAN, HDMI-CEC (`cec-client.exe`), and LG webOS LAN input switching on Screen Wake / Resume or DualSense connect.
- **Controllers & Haptics**: 8-slot Bluetooth/USB controller roster with DualSense haptics & battery status.
- **Updates, Services & System Tray**: Collapsible ASUS ROG STRIX B650E-I BIOS/driver update checker with local driver version detection, ASUS Background Services Manager, and a low-overhead Windows system tray.

---

## Screenshots

| Control Dashboard | 9800X3D PBO, CO & 8-Point Fans |
| :---: | :---: |
| <img src="docs/screenshots/control-dashboard.png" alt="Control Dashboard" /> | <img src="docs/screenshots/fans-power.png" alt="Fans and Power" /> |

| ROG RYUO III 22×16 Pixel Matrix & Calibration | Liquid Glass, Transparency & System |
| :---: | :---: |
| <img src="docs/screenshots/pixel-matrix.png" alt="Pixel Matrix" /> | <img src="docs/screenshots/liquid-glass-system.png" alt="Liquid Glass System" /> |

---

## Build & Run

```powershell
# Release binary: target\release\g-helper-x3d.exe
cargo build --release

# Run test suite (42 unit + headless wgpu tests)
cargo test --quiet
```

### CLI Options

| Command | Description |
| --- | --- |
| `g-helper-x3d` | Launch GUI + system tray |
| `g-helper-x3d --minimized` | Start hidden in system tray |
| `g-helper-x3d --mode <silent\|balanced\|turbo>` | Apply performance profile and exit |
| `g-helper-x3d --wake-tv` | Send LG C1 wake (WoL / HDMI-CEC) and exit |
| `g-helper-x3d --matrix-test [deg]` | Send RYUO III 22×16 Align test frame and exit |
| `g-helper-x3d --aura-test` | Probe & apply `0B05:19AF` Aura RGB channels and exit |
| `g-helper-x3d --info` | Print live 9800X3D desktop diagnostics |

---

## Project Layout

- `src/main.rs` — Single-instance entry point, CLI commands, and transparent `rust-glass` host setup
- `src/config.rs` & `src/controller.rs` — Persistent config, hardware orchestration, sensor poller, matrix animator, and `WDA_EXCLUDEFROMCAPTURE` desktop lens capture
- `src/hardware/` — Native Win32/WMI/NVML/HID/WinUSB drivers (`ryzen.rs`, `smu.rs`, `mobo.rs`, `gpu.rs`, `aura.rs`, `matrix.rs`, `power.rs`, `display.rs`, `controllers.rs`, `haptics.rs`, `tv_wake.rs`, `webos.rs`, `updates.rs`, `services.rs`)
- `src/ui/` — Liquid Glass interface (`app.rs`, `fan_chart.rs`, `backdrop.rs`, `icon.rs`, `tray.rs`)
- `vendor/rust-glass/` — Vendored GPU-accelerated Liquid Glass UI framework (`wgpu` / `winit` / `cosmic-text`)
- `assets/` — Multi-resolution application icon (`logo.png`, `favicon.ico`) and Granite Ridge SMU table (`RyzenSMU.bin`)

## Credits & License

- Ported and re-architected in Rust from [`seerge/g-helper`](https://github.com/seerge/g-helper) and [`JaspyLee/g-helper-FlowZ13`](https://github.com/JaspyLee/g-helper-FlowZ13)
- UI framework based on [`MasterKPG/rust-glass`](https://github.com/MasterKPG/rust-glass)
- Licensed under **GPL-3.0-or-later**
