# G-Helper Z13 (Rust)

Pure-Rust, lightweight hardware control center for the **ASUS ROG Flow Z13 (2025 `GZ302E` / AMD Ryzen AI Max Strix Halo)**, ported from [G-Helper](https://github.com/seerge/g-helper) using `egui`/`eframe`, Win32 native APIs, and embedded PawnIO SMU control.

## Features
- **Performance Modes & Auto-Switching**: Silent / Balanced / Turbo with independent profiles for Battery, AC Barrel, and USB-C PD, syncing ASUS ACPI (`0x00120075`), Windows 11 Power Overlays, and CPU Boost modes.
- **APU Power Limits (5W–93W)**: Direct ASUS ACPI PPT (`SPL` / `sPPT` / `fPPT`) with PawnIO Ryzen SMU fallback.
- **Interactive Dual BIOS Fan Curves**: Draggable 8-point curves for both CPU/APU and Secondary/iGPU fans with live temperature & RPM overlays, hysteresis up/down, grid clamping, and factory curve restore.
- **AMD Ryzen AI Max (Strix Halo) SMU via PawnIO**: Embeds `RyzenSMU.bin` for Curve Optimizer all-core (`-40..=0`) and iGPU (`-30..=0`) undervolting, CPU temp limit (`75–96°C`), and live PM Table readout.
- **Strix Halo Unified VRAM Allocation**: Reads and sets dynamic BIOS unified VRAM (`VRAM_MEM` `0x000600C4`).
- **Nebula Display Control**: Auto 60Hz / 180Hz switching on battery/AC, manual refresh-rate pills, and Panel Overdrive.
- **Z13 Keyboard (`0x1A30`) & Rear Window (`0x18C6`) RGB + Hotkeys**: Static/Breathe/Color Cycle/Rainbow/Strobe, brightness levels 0–3, lighting power states (Awake/Boot/Sleep/Shutdown), plus background HID listener for the Z13 Side Command Center button (`EventID 95`), `Fn+F5`, `Fn+F11`, `Fn+F4`, and `Fn+C`.
- **Battery Charge Limit**: 40–100% slider with one-time 100% charge override (auto-resets at 99%).
- **ASUS Services Manager & System Tray**: Native Win32 SCM stop/disable/start for ASUS background services, UAC admin relaunch, and system tray quick menu.

## Build & Run
```powershell
cd rust
cargo build --release
```
Output single executable: `rust\target\release\g-helper-z13.exe`

### CLI Options
```text
g-helper-z13                   Launch GUI + system tray
g-helper-z13 --minimized       Start hidden in system tray
g-helper-z13 --charge          Apply saved battery charge limit & exit
g-helper-z13 --mode <m>        Set silent|balanced|turbo & exit
g-helper-z13 --info            Print live Flow Z13 hardware diagnostics
```
