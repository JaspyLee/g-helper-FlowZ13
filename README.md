# G-Helper X3D (Rust)

Pure-Rust, lightweight hardware control center for **AMD Ryzen 7 9800X3D + ASUS ROG Desktop Motherboards** (tested on **ROG STRIX B650E-I GAMING WIFI**, **NVIDIA GeForce RTX 5070 Ti**, **ASUS ROG RYUO III 22×16 Pixel Matrix**, and **LG C1 OLED TV**), ported from `g-helper-FlowZ13`.

## Features
- **9800X3D Performance Modes & Eco Presets**: Silent (`65W` Eco) / Balanced (`120W`) / Turbo (`162W` +200MHz), syncing Windows 11 Power Overlays, CPU Boost modes, PBO PPT/TDC/EDC, Curve Optimizer, GPU Power Limit, and Motherboard Fan Curves.
- **AMD Ryzen Master SDK + `AMD_ACPI` WMI + PawnIO SMU**: Dynamic `Platform.dll` PBO PPT/TDC/EDC, Boost Override (`0–200 MHz`), and PBO Scalar (`1–10x`), with `AMD_ACPI` WMI & PawnIO `GraniteRidge` (`RyzenSMU.bin`) fallback for All-Core / Per-Core Curve Optimizer (`-50..+30`) and TjMax (`65–95°C`).
- **ASUS Motherboard 8-Point Fan Curves & Sensors (`ASUSManagement` WMI)**: Interactive 8-point curves for `CPU Fan`, `Chassis Fan`, and `AIO Pump`, live Nuvoton SuperIO RPM & motherboard temp telemetry, and factory Silent/Standard/Turbo restore.
- **NVIDIA RTX 5070 Ti (NVML)**: Dynamic `nvml.dll` telemetry (temp, wattage, clocks, VRAM, fan %) and live Power Limit control (`250–300W`) per profile.
- **Motherboard Aura RGB (`0B05:19AF`) & Windows Dynamic Lighting**: Native USB HID `0xEC` protocol + `AsusLedControlWmi::WdlSwitchControl` toggle.
- **ROG RYUO III 22×16 Front-Panel Pixel Matrix (`0B05:1A51`)**: Native USB HID + WinUSB 255-LED driver with continuous `0°–359°` mounting-angle calibration (`Align ↑ Test`), circular live UI preview, **Live Screen Mirror** (interactive circular region picker to mirror any part of your monitor in real time), built-in animations (Rainbow Spiral, Plasma, Matrix Rain, Fire, Radar, Starfield, Breathing), live 9800X3D/RTX 5070 Ti telemetry & clock, scrolling text, and custom GIF/PNG/JPG playback (auto-discovers existing Armoury Crate RYUO III GIFs).
- **Display Refresh Rate, Controllers & Haptics, LG C1 Auto-Wake, B650E-I BIOS/Driver Updates, and Desktop ASUS Services Manager**.

## Build & Run
```powershell
cargo build --release
```
Output single executable: `target\release\g-helper-x3d.exe`

### CLI Options
```text
g-helper-x3d                   Launch GUI + system tray
g-helper-x3d --minimized       Start hidden in system tray
g-helper-x3d --mode <m>        Set silent|balanced|turbo & exit
g-helper-x3d --wake-tv           Send LG C1 wake (WoL / HDMI-CEC) & exit
g-helper-x3d --matrix-test [deg] Send RYUO III 22x16 Align test frame & exit
g-helper-x3d --info              Print live 9800X3D desktop diagnostics
```
