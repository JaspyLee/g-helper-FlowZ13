# G-Helper Flow Z13

Native hardware control center for the **2025 ASUS ROG Flow Z13 (`GZ302E` / AMD Ryzen AI Max+ Strix Halo)** built with a GPU-accelerated **Liquid Glass** interface (`rust-glass` on `wgpu`), Win32 native hardware APIs, and embedded PawnIO SMU control.

![G-Helper Flow Z13 — Control Dashboard](../docs/screenshots/hero-control.png)

For the full feature overview and gallery, see the root [README.md](../README.md).

## Build & Test
```powershell
cargo test
cargo build --release
```
Output single executable: `target\release\g-helper-z13.exe`

## CLI Options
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
