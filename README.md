<div align="center">

# G-Helper Flow Z13

**Lightweight, native hardware control center for the 2025 ASUS ROG Flow Z13 (`GZ302E` / AMD Ryzen AI Max+ Strix Halo)**

Zero Armoury Crate bloat • GPU-accelerated Liquid Glass UI • Direct ASUS ACPI, HID, CCD Display & PawnIO SMU control

![G-Helper Flow Z13 — Control Dashboard](docs/screenshots/hero-control.png)

</div>

---

## Overview

**G-Helper Flow Z13** is a fast, standalone replacement for ASUS Armoury Crate tailored specifically for the **2025 ASUS ROG Flow Z13 (`GZ302EA` / AMD Ryzen AI Max+ 395 with Radeon 8060S)**. Built as a single native executable with direct Windows kernel/HID/CCD APIs, it delivers full thermal, power, fan curve, Nebula display, Aura RGB, unified VRAM, multi-controller haptics, LG C1 TV Auto-Wake, and ASUS BIOS/driver update control inside a translucent **Liquid Glass** interface.

### Key Highlights
- **Liquid Glass Interface** — Borderless per-pixel window transparency with live `DIBSection` BGRA desktop optical lensing, GPU UV reprojection, pointer-responsive tilt, magnifying sidebar navigation droplet, Windows 11 Clear / Acrylic / Mica modes, and built-in or drag-and-drop custom backdrops.
- **Built-In Display Quick Toggle** — One-click **Shut Off / Turn On Built-In Display** button (Control dashboard, system tray, Z13 Side Button, or `--toggle-display` CLI) that works anytime: disables only the internal panel via Windows CCD (`SetDisplayConfig`) when an external monitor/TV is connected, or uses an on-demand **Parsec Virtual Display Driver (VDD)** (with zero-suspend 0% backlight blackout fallback) to physically power off the built-in Nebula panel without triggering Modern Standby lockups — waking instantly on **touch, any keyboard key, mouse click, Volume Up/Down, or Power**.
- **Performance Modes & 5W–93W APU Power** — Silent / Balanced / Turbo with independent Battery, AC Barrel, and USB-C PD auto-switching, syncing ASUS ACPI modes, Windows 11 Power Overlays, CPU Boost modes, and custom `SPL` / `sPPT` / `fPPT` limits.
- **Dual 8-Point BIOS Fan Curves & Strix Halo SMU** — Interactive draggable CPU/APU and Secondary/iGPU curves with live temperature/RPM markers, hysteresis control, factory curve restore, plus embedded PawnIO `RyzenSMU.bin` for CPU/iGPU Curve Optimizer, temp limits, and live PM Table readout.
- **Nebula Display, Z13 RGB & Battery Care** — Auto 60Hz / 180Hz refresh switching, Panel Overdrive, Z13 Keyboard (`0x1A30`) & Rear Window (`0x18C6`) Aura RGB with awake/boot/sleep/shutdown power states, Z13 Side Command Center hotkey listener, and 40–100% Battery Charge Limit with one-time 100% override.
- **8-Slot Controller Roster & Native Haptics** — Expandable 2–8 controller manager (max 7 Bluetooth + wired USB mix) preserving real Windows arrival order, one-click native Bluetooth link disconnect without unpairing (including Xbox Series BLE power-off), per-controller & broadcast rumble/haptics tests, and a live `Controllers (N/8)` tray dropdown.
- **LG C1 TV Auto-Wake & Wake Silencer** — Automatic Wake-on-LAN + Pulse-Eight HDMI-CEC + LG webOS LAN HDMI input switching (e.g. HDMI 4) on Screen Wake or DualSense connection, guarded by configurable quiet hours.
- **Native Hardware Updates & System Integration** — Live ASUS BIOS & Driver update checker with collapsible categories and local PnP/Registry/DriverStore comparison, ASUS background service manager, elevated UAC relaunch, Run at Startup, Start Minimized to Tray, and automatic lower-right snapping above the taskbar.

---

## Feature Tour

### Performance, Power Limits, SMU & Dual BIOS Fan Curves

Fine-tune each performance profile independently with **5W–93W** APU power budgets (`SPL` / `sPPT` / `fPPT`), Windows CPU Boost mode selection, embedded **PawnIO Strix Halo SMU** Curve Optimizer (`-40..=0` CPU / `-30..=0` iGPU) and temperature ceiling (`75–96°C`), and dual draggable **8-point BIOS fan curves** with live telemetry markers and hysteresis controls.

![G-Helper Flow Z13 — Fans & Power](docs/screenshots/fans-power.png)

---

### Core 8-Slot Controllers & Native Haptics

Manage up to **8 active gamepads** simultaneously (up to **7 Bluetooth** + any wired **USB** mix) in persistent connection order:
- **Native Haptics & Rumble Tests**: Direct HID/BLE haptic waveforms for **DualSense / DualSense Edge** (USB & Bluetooth `0x31`), **DualShock 4**, **Xbox Series / One** (main motors + impulse triggers), and **Switch Pro** HD Rumble — individually or across all controllers at once.
- **Clean Bluetooth Disconnect**: Ends Windows Bluetooth connections (`BluetoothAPIs.dll` / `IOCTL_BTH_DISCONNECT_DEVICE` + Xbox BLE multi-service power-off) without unpairing, so pressing the controller's home button reconnects anytime.
- **Taskbar Tray Dropdown**: Live `Controllers (N/8)` submenu right in the system tray with quick jump to the Controllers tab and **Disconnect All**.

![G-Helper Flow Z13 — Controllers & Haptics](docs/screenshots/controllers.png)

---

### Hardware Updates (ASUS BIOS & Drivers)

Queries official ASUS `GetPDBIOS` and `GetPDDrivers` feeds for your exact model (`GZ302EA`), deduplicates driver families, hides hardware adapters not present on your system, and cross-checks against local **Windows PnP (`cfgmgr32`)**, **Registry**, and **DriverStore** versions with collapsible category drawers.

![G-Helper Flow Z13 — BIOS & Driver Updates](docs/screenshots/updates.png)

---

### Liquid Glass Appearance, Z13 Hardware & LG C1 Auto-Wake

Customize transparency, frost, liquidity, Windows 11 Acrylic/Mica modes, live desktop optical lensing, and procedural or drag-and-drop wallpapers alongside **Strix Halo Unified VRAM allocation**, **Z13 Side Button remapping** (including Built-In Display Toggle), **Aura power states**, **LG C1 TV Auto-Wake with Wake Silencer quiet hours**, **ASUS Background Services**, **Start Minimized to Tray**, and **Run at Startup**.

![G-Helper Flow Z13 — Extra & Liquid Glass Settings](docs/screenshots/extra-glass.png)

---

## Quick Start & Build

The native application lives in [`rust/`](rust/) (with the original upstream C# reference preserved in [`app/`](app/)).

### Build from Source (Windows 11 x64)
Requires the Rust toolchain (`cargo` / `rustc`) and Visual Studio C++ Build Tools (Windows 10/11 SDK).

```powershell
cd rust
cargo build --release
```

Output single executable:
```text
rust\target\release\g-helper-z13.exe
```

### Run Unit & Headless GPU Tests
```powershell
cargo test --manifest-path rust\Cargo.toml
```

---

## CLI Reference

| Command | Description |
| :--- | :--- |
| `g-helper-z13` | Launch GUI + system tray (respects *Start Minimized to Tray* setting) |
| `g-helper-z13 --minimized` | Start hidden directly in the system tray |
| `g-helper-z13 --toggle-display` | Safely shut off or re-enable the built-in Nebula display & exit |
| `g-helper-z13 --mode <silent\|balanced\|turbo>` | Apply performance mode & exit |
| `g-helper-z13 --charge` | Apply saved battery charge limit & keyboard brightness, then exit |
| `g-helper-z13 --wake-tv` | Trigger LG C1 TV wake (Wake-on-LAN / HDMI-CEC / webOS HDMI switch) & exit |
| `g-helper-z13 --check-updates` | Query ASUS BIOS & driver updates from the console & exit |
| `g-helper-z13 --info` | Print live Flow Z13 ACPI, SMU, display topology, controller & HID diagnostics |

---

## System Tray Behavior
- **Right-click** opens the context menu (Performance Modes, Refresh Rate, **Shut Off / Turn On Built-In Display**, Battery Limit 80% / 100% Once, `Controllers (N/8)` dropdown, Wake LG C1 TV, Quit).
- **Double left-click** opens the Liquid Glass window snapped cleanly to the lower-right corner above the taskbar.
- Closing the window hides it to the system tray; select **Quit** from the sidebar footer or tray menu to exit completely.

---

## Credits & License
Inspired by [seerge/g-helper](https://github.com/seerge/g-helper) and powered by the vendored `rust-glass` GPU Liquid Glass UI framework. Licensed under **GPL-3.0-or-later** (see [LICENSE](LICENSE)).
