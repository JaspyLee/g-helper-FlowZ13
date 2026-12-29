<div align="center">

# G-Helper Flow Z13

**Lightweight, native hardware control center for the 2025 ASUS ROG Flow Z13 (`GZ302E` / AMD Ryzen AI Max+ Strix Halo)**

Zero Armoury Crate bloat • GPU-accelerated Liquid Glass UI • Direct ASUS ACPI, HID, CCD Display & PawnIO SMU control

![G-Helper Flow Z13 — Control Dashboard](screenshots/hero-control.png)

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

![G-Helper Flow Z13 — Fans & Power](screenshots/fans-power.png)

### Core 8-Slot Controllers & Native Haptics

![G-Helper Flow Z13 — Controllers & Haptics](screenshots/controllers.png)

### Hardware Updates (ASUS BIOS & Drivers)

![G-Helper Flow Z13 — BIOS & Driver Updates](screenshots/updates.png)

### Liquid Glass Appearance, Z13 Hardware & LG C1 Auto-Wake

![G-Helper Flow Z13 — Extra & Liquid Glass Settings](screenshots/extra-glass.png)

---

## Quick Start & Build

```powershell
cd rust
cargo build --release
```

Output executable: `rust\target\release\g-helper-z13.exe`

### CLI Options
```text
g-helper-z13                   Launch GUI + system tray
g-helper-z13 --minimized       Start hidden in system tray
g-helper-z13 --toggle-display  Shut off or re-enable built-in display & exit
g-helper-z13 --mode <m>        Set silent|balanced|turbo & exit
g-helper-z13 --charge          Apply saved battery charge limit & exit
g-helper-z13 --wake-tv         Send LG C1 wake (WoL / HDMI-CEC) & exit
g-helper-z13 --check-updates   Query ASUS BIOS/Driver updates & exit
g-helper-z13 --info            Print live Flow Z13 hardware diagnostics
```
