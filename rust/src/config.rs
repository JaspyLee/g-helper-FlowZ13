use crate::logger;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Base ASUS ACPI performance modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum PerformanceMode {
    Balanced = 0,
    Turbo = 1,
    Silent = 2,
}

impl PerformanceMode {
    pub const ALL: [PerformanceMode; 3] = [
        PerformanceMode::Silent,
        PerformanceMode::Balanced,
        PerformanceMode::Turbo,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PerformanceMode::Silent => "Silent",
            PerformanceMode::Balanced => "Balanced",
            PerformanceMode::Turbo => "Turbo",
        }
    }

    pub fn acpi_id(self) -> i32 {
        self as i32
    }

    #[allow(dead_code)]
    pub fn from_acpi_id(id: i32) -> Self {
        match id {
            1 => PerformanceMode::Turbo,
            2 => PerformanceMode::Silent,
            _ => PerformanceMode::Balanced,
        }
    }

    pub fn next(self) -> Self {
        match self {
            PerformanceMode::Silent => PerformanceMode::Balanced,
            PerformanceMode::Balanced => PerformanceMode::Turbo,
            PerformanceMode::Turbo => PerformanceMode::Silent,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            PerformanceMode::Silent => PerformanceMode::Turbo,
            PerformanceMode::Balanced => PerformanceMode::Silent,
            PerformanceMode::Turbo => PerformanceMode::Balanced,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            PerformanceMode::Balanced => "balanced",
            PerformanceMode::Turbo => "turbo",
            PerformanceMode::Silent => "silent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PowerSource {
    Battery,
    Barrel,
    UsbC,
}

impl PowerSource {
    pub fn label(self) -> &'static str {
        match self {
            PowerSource::Battery => "Battery",
            PowerSource::Barrel => "AC Adapter",
            PowerSource::UsbC => "USB-C PD",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuraMode {
    Static = 0,
    Breathe = 1,
    ColorCycle = 2,
    Rainbow = 3,
    Strobe = 10,
}

impl AuraMode {
    pub const ALL: [AuraMode; 5] = [
        AuraMode::Static,
        AuraMode::Breathe,
        AuraMode::ColorCycle,
        AuraMode::Rainbow,
        AuraMode::Strobe,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AuraMode::Static => "Static",
            AuraMode::Breathe => "Breathe",
            AuraMode::ColorCycle => "Color Cycle",
            AuraMode::Rainbow => "Rainbow",
            AuraMode::Strobe => "Strobe",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuraSpeed {
    Slow = 0,
    Normal = 1,
    Fast = 2,
}

impl AuraSpeed {
    pub const ALL: [AuraSpeed; 3] = [AuraSpeed::Slow, AuraSpeed::Normal, AuraSpeed::Fast];

    pub fn label(self) -> &'static str {
        match self {
            AuraSpeed::Slow => "Slow",
            AuraSpeed::Normal => "Normal",
            AuraSpeed::Fast => "Fast",
        }
    }

    pub fn wire_byte(self) -> u8 {
        match self {
            AuraSpeed::Slow => 0xE1,
            AuraSpeed::Normal => 0xEB,
            AuraSpeed::Fast => 0xF5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SideButtonAction {
    ToggleWindow,
    CyclePerformance,
    ToggleRefreshRate,
    ToggleBuiltInDisplay,
    ToggleBacklight,
    ToggleTouchscreen,
    None,
}

impl SideButtonAction {
    pub const ALL: [SideButtonAction; 7] = [
        SideButtonAction::ToggleWindow,
        SideButtonAction::CyclePerformance,
        SideButtonAction::ToggleRefreshRate,
        SideButtonAction::ToggleBuiltInDisplay,
        SideButtonAction::ToggleBacklight,
        SideButtonAction::ToggleTouchscreen,
        SideButtonAction::None,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SideButtonAction::ToggleWindow => "Open / Hide G-Helper",
            SideButtonAction::CyclePerformance => "Cycle Performance Mode",
            SideButtonAction::ToggleRefreshRate => "Toggle Refresh Rate",
            SideButtonAction::ToggleBuiltInDisplay => "Toggle Built-In Display",
            SideButtonAction::ToggleBacklight => "Cycle Keyboard Backlight",
            SideButtonAction::ToggleTouchscreen => "Toggle Touchscreen",
            SideButtonAction::None => "Disabled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OsBackdropMode {
    Clear,
    Acrylic,
    Mica,
}

impl OsBackdropMode {
    pub const ALL: [OsBackdropMode; 3] = [
        OsBackdropMode::Clear,
        OsBackdropMode::Acrylic,
        OsBackdropMode::Mica,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OsBackdropMode::Clear => "Clear Glass",
            OsBackdropMode::Acrylic => "Win11 Acrylic",
            OsBackdropMode::Mica => "Win11 Mica",
        }
    }
}

/// 8-point BIOS fan curve: 8 temperatures (°C) + 8 fan speeds (%).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve {
    pub temps: [u8; 8],
    pub speeds: [u8; 8],
}

impl FanCurve {
    pub fn to_acpi_bytes(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&self.temps);
        for i in 0..8 {
            out[8 + i] = self.speeds[i].min(100);
        }
        out
    }

    pub fn from_acpi_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 16 || bytes[0..16].iter().all(|&b| b == 0) {
            return None;
        }
        let mut temps = [0u8; 8];
        let mut speeds = [0u8; 8];
        temps.copy_from_slice(&bytes[0..8]);
        speeds.copy_from_slice(&bytes[8..16]);
        let mut curve = Self { temps, speeds };
        curve.normalize(false);
        Some(curve)
    }

    /// Ensures strictly ascending temperatures and monotonic non-decreasing speeds.
    pub fn normalize(&mut self, clamp_grid: bool) {
        let mut prev_t = 20u8;
        for i in 0..8 {
            let mut t = self.temps[i].clamp(20, 105);
            if clamp_grid {
                let min_x = (30 + (i as u8) * 10).min(100);
                let max_x = (min_x + 10).min(105);
                t = t.clamp(min_x, max_x);
            } else if i > 0 && t <= prev_t {
                t = prev_t.saturating_add(4).min(105);
            }
            self.temps[i] = t;
            self.speeds[i] = self.speeds[i].min(100);
            prev_t = t;
        }
    }

    pub fn default_cpu(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Turbo => Self {
                temps: [30, 63, 68, 72, 76, 80, 84, 98],
                speeds: [17, 26, 34, 41, 52, 67, 81, 90],
            },
            PerformanceMode::Silent => Self {
                temps: [30, 49, 59, 66, 71, 80, 90, 100],
                speeds: [0, 0, 3, 12, 20, 28, 34, 41],
            },
            PerformanceMode::Balanced => Self {
                temps: [58, 61, 64, 68, 72, 77, 81, 98],
                speeds: [8, 17, 22, 26, 34, 41, 48, 69],
            },
        }
    }

    pub fn default_gpu(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Turbo => Self {
                temps: [30, 63, 68, 72, 76, 80, 84, 98],
                speeds: [22, 31, 38, 45, 57, 71, 85, 95],
            },
            PerformanceMode::Silent => Self {
                temps: [30, 49, 59, 66, 71, 80, 90, 100],
                speeds: [0, 0, 4, 17, 27, 35, 40, 45],
            },
            PerformanceMode::Balanced => Self {
                temps: [58, 61, 64, 68, 72, 77, 81, 98],
                speeds: [12, 22, 29, 31, 38, 45, 52, 74],
            },
        }
    }
}

/// Per-performance-mode tuning profile (tailored for 2025 Flow Z13 GZ302E, 5W–93W).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeProfile {
    pub apply_power: bool,
    /// Sustained PPT / SPL (W) — GZ302E supports 5..=93W
    pub spl_watts: u32,
    /// Slow boost sPPT (W)
    pub sppt_watts: u32,
    /// Fast boost fPPT (W)
    pub fppt_watts: u32,

    pub apply_fans: bool,
    pub cpu_fan: FanCurve,
    pub gpu_fan: FanCurve,
    pub hysteresis_up: u8,
    pub hysteresis_down: u8,

    /// Windows CPU Boost mode (0=Disabled, 2=Aggressive, 4=Efficient Aggressive, etc.)
    pub cpu_boost: i32,
    /// Optional Windows power overlay override (None = match base mode)
    pub windows_power_mode: Option<String>,

    /// AMD Ryzen SMU (Strix Halo) undervolt & temp limit via PawnIO
    pub apply_smu: bool,
    pub cpu_undervolt: i32,  // -40..=0
    pub igpu_undervolt: i32, // -30..=0
    pub cpu_temp_limit: u32, // 75..=96
}

impl ModeProfile {
    pub fn default_for(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Silent => Self {
                apply_power: false,
                spl_watts: 35,
                sppt_watts: 45,
                fppt_watts: 55,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                gpu_fan: FanCurve::default_gpu(mode),
                hysteresis_up: 4,
                hysteresis_down: 4,
                cpu_boost: 0,
                windows_power_mode: None,
                apply_smu: false,
                cpu_undervolt: 0,
                igpu_undervolt: 0,
                cpu_temp_limit: 95,
            },
            PerformanceMode::Balanced => Self {
                apply_power: false,
                spl_watts: 55,
                sppt_watts: 65,
                fppt_watts: 80,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                gpu_fan: FanCurve::default_gpu(mode),
                hysteresis_up: 4,
                hysteresis_down: 4,
                cpu_boost: 4, // Efficient Aggressive
                windows_power_mode: None,
                apply_smu: false,
                cpu_undervolt: 0,
                igpu_undervolt: 0,
                cpu_temp_limit: 95,
            },
            PerformanceMode::Turbo => Self {
                apply_power: false,
                spl_watts: 70,
                sppt_watts: 80,
                fppt_watts: 93,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                gpu_fan: FanCurve::default_gpu(mode),
                hysteresis_up: 4,
                hysteresis_down: 4,
                cpu_boost: 2, // Aggressive
                windows_power_mode: None,
                apply_smu: false,
                cpu_undervolt: 0,
                igpu_undervolt: 0,
                cpu_temp_limit: 95,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuraPowerConfig {
    pub keyboard_awake: bool,
    pub keyboard_boot: bool,
    pub keyboard_sleep: bool,
    pub keyboard_shutdown: bool,
    pub rear_awake: bool,
    pub rear_boot: bool,
    pub rear_sleep: bool,
    pub rear_shutdown: bool,
}

impl Default for AuraPowerConfig {
    fn default() -> Self {
        Self {
            keyboard_awake: true,
            keyboard_boot: true,
            keyboard_sleep: false,
            keyboard_shutdown: false,
            rear_awake: true,
            rear_boot: true,
            rear_sleep: false,
            rear_shutdown: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TvWakeMethod {
    Both,
    WakeOnLan,
    HdmiCec,
}

impl TvWakeMethod {
    pub const ALL: [TvWakeMethod; 3] = [
        TvWakeMethod::Both,
        TvWakeMethod::WakeOnLan,
        TvWakeMethod::HdmiCec,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TvWakeMethod::Both => "Wake-on-LAN + HDMI-CEC",
            TvWakeMethod::WakeOnLan => "Wake-on-LAN Only",
            TvWakeMethod::HdmiCec => "HDMI-CEC Only (Pulse-Eight)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TvWakeConfig {
    pub enabled: bool,
    pub method: TvWakeMethod,
    pub wake_on_screen_wake: bool,
    pub wake_on_dualsense: bool,
    pub mac_address: String,
    pub broadcast_ip: String,
    pub cec_client_path: String,
    pub cec_active_source: bool,
    /// Target HDMI input (`0` = CEC Auto `'as'`, `1..=4` = HDMI 1..4 for both CEC & webOS LAN).
    pub cec_hdmi_port: u8,
    /// LG webOS SSAP over LAN (`wss://<tv_ip>:3001` / `ws://:3000`) to switch HDMI without a CEC dongle.
    pub webos_enabled: bool,
    pub tv_ip: String,
    pub webos_client_key: String,
    pub cooldown_secs: u64,
    // Wake Silencer (Quiet Hours) — suppresses automatic TV wakes during [start, end)
    pub quiet_hours_enabled: bool,
    pub quiet_start_hour: u8,
    pub quiet_start_minute: u8,
    pub quiet_end_hour: u8,
    pub quiet_end_minute: u8,
    pub quiet_allow_dualsense: bool,
}

impl Default for TvWakeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            method: TvWakeMethod::Both,
            wake_on_screen_wake: true,
            wake_on_dualsense: true,
            mac_address: String::new(),
            broadcast_ip: "Auto".to_string(),
            cec_client_path: String::new(),
            cec_active_source: true,
            cec_hdmi_port: 4,
            webos_enabled: true,
            tv_ip: String::new(),
            webos_client_key: String::new(),
            cooldown_secs: 10,
            quiet_hours_enabled: false,
            quiet_start_hour: 23,
            quiet_start_minute: 0,
            quiet_end_hour: 8,
            quiet_end_minute: 0,
            quiet_allow_dualsense: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub active_mode: PerformanceMode,
    pub mode_on_battery: PerformanceMode,
    pub mode_on_barrel: PerformanceMode,
    pub mode_on_usbc: PerformanceMode,
    pub separate_usbc_profile: bool,

    pub profiles: BTreeMap<String, ModeProfile>,

    // Battery
    pub charge_limit: u8,
    pub charge_full_once: bool,

    // Display
    pub auto_refresh_rate: bool,
    pub min_refresh_rate: u32,
    pub max_refresh_rate: u32,
    pub overdrive: bool,
    pub optimal_brightness: i32, // 0=Off, 1=Always, 2=Battery

    // Keyboard & Rear Window RGB (Z13 PIDs 0x1A30 & 0x18C6)
    pub keyboard_brightness: u8, // 0..=3
    pub aura_mode: AuraMode,
    pub aura_speed: AuraSpeed,
    pub aura_color1: [u8; 3],
    pub aura_color2: [u8; 3],
    pub rear_mode: AuraMode,
    pub rear_color: [u8; 3],
    pub aura_power: AuraPowerConfig,

    // Hotkeys & Extra
    pub side_button_action: SideButtonAction,
    pub fn_lock: bool,
    pub boot_sound: bool,
    pub status_led: bool,
    pub disable_aspm: bool,
    pub disable_standby_net: bool,
    pub clamp_fan_grid: bool,
    pub dark_theme: bool,
    pub always_on_top: bool,
    pub start_minimized: bool,

    // Liquid Glass UI Appearance
    pub glass_backdrop: usize,
    pub glass_backdrop_opacity: f32,
    pub glass_backdrop_image: String,
    pub glass_os_backdrop: OsBackdropMode,
    pub glass_shell_opacity: f32,
    pub glass_card_opacity: f32,
    pub glass_tint: f32,
    pub glass_liquidity: f32,
    pub glass_liquid_cards: bool,
    pub glass_desktop_lens: bool,
    pub glass_reduce_transparency: bool,
    pub glass_reduce_motion: bool,

    // LG C1 TV Wake (Wake-on-LAN + HDMI-CEC)
    pub tv_wake: TvWakeConfig,

    // Expandable controller roster visible slots (2..=8)
    pub visible_controller_slots: usize,

    // AI Appliance Mode Tailnet HTTP API (loopback + Tailscale 100.64.0.0/10 only)
    pub appliance_api_enabled: bool,
    pub appliance_api_port: u16,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        for mode in PerformanceMode::ALL {
            profiles.insert(mode.key().to_string(), ModeProfile::default_for(mode));
        }

        Self {
            active_mode: PerformanceMode::Balanced,
            mode_on_battery: PerformanceMode::Silent,
            mode_on_barrel: PerformanceMode::Balanced,
            mode_on_usbc: PerformanceMode::Balanced,
            separate_usbc_profile: true,
            profiles,
            charge_limit: 80,
            charge_full_once: false,
            auto_refresh_rate: true,
            min_refresh_rate: 60,
            max_refresh_rate: 180,
            overdrive: true,
            optimal_brightness: 0,
            keyboard_brightness: 2,
            aura_mode: AuraMode::Static,
            aura_speed: AuraSpeed::Normal,
            aura_color1: [255, 32, 32], // Classic ROG crimson
            aura_color2: [0, 180, 255],
            rear_mode: AuraMode::Static,
            rear_color: [255, 32, 32],
            aura_power: AuraPowerConfig::default(),
            side_button_action: SideButtonAction::ToggleWindow,
            fn_lock: false,
            boot_sound: false,
            status_led: true,
            disable_aspm: false,
            disable_standby_net: false,
            clamp_fan_grid: false,
            dark_theme: true,
            always_on_top: false,
            start_minimized: true,
            glass_backdrop: 0,
            glass_backdrop_opacity: 0.0,
            glass_backdrop_image: String::new(),
            glass_os_backdrop: OsBackdropMode::Clear,
            glass_shell_opacity: 0.18,
            glass_card_opacity: 0.52,
            glass_tint: 0.16,
            glass_liquidity: 0.78,
            glass_liquid_cards: true,
            glass_desktop_lens: true,
            glass_reduce_transparency: false,
            glass_reduce_motion: false,
            tv_wake: TvWakeConfig::default(),
            visible_controller_slots: 2,
            appliance_api_enabled: true,
            appliance_api_port: 8787,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        // Portable config next to executable takes priority if it exists
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let portable = dir.join("config.json");
                if portable.exists() {
                    return portable;
                }
            }
        }
        logger::app_data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        match fs::read_to_string(&path) {
            Ok(text) => {
                let clean = text.trim_start_matches('\u{FEFF}');
                match serde_json::from_str::<AppConfig>(clean) {
                    Ok(mut cfg) => {
                        cfg.ensure_profiles();
                        crate::log_info!("Loaded config from {}", path.display());
                        cfg
                    }
                    Err(e) => {
                        crate::log_info!("Config parse error ({e}), using defaults");
                        Self::default()
                    }
                }
            }
            Err(_) => {
                let cfg = Self::default();
                let _ = cfg.save();
                cfg
            }
        }
    }

    pub fn ensure_profiles(&mut self) {
        for mode in PerformanceMode::ALL {
            self.profiles
                .entry(mode.key().to_string())
                .or_insert_with(|| ModeProfile::default_for(mode));
        }
        self.visible_controller_slots = self.visible_controller_slots.clamp(2, 8);
        self.glass_backdrop = self.glass_backdrop.min(3);
        if !self.glass_backdrop_opacity.is_finite() {
            self.glass_backdrop_opacity = 0.0;
        } else {
            self.glass_backdrop_opacity = self.glass_backdrop_opacity.clamp(0.0, 1.0);
        }
        if !self.glass_shell_opacity.is_finite() {
            self.glass_shell_opacity = 0.18;
        } else {
            self.glass_shell_opacity = self.glass_shell_opacity.clamp(0.0, 1.0);
        }
        if !self.glass_card_opacity.is_finite() {
            self.glass_card_opacity = 0.52;
        } else {
            self.glass_card_opacity = self.glass_card_opacity.clamp(0.10, 1.0);
        }
        if !self.glass_tint.is_finite() {
            self.glass_tint = 0.16;
        } else {
            self.glass_tint = self.glass_tint.clamp(0.0, 1.0);
        }
        if !self.glass_liquidity.is_finite() {
            self.glass_liquidity = 0.78;
        } else {
            self.glass_liquidity = self.glass_liquidity.clamp(0.0, 1.0);
        }
    }

    pub fn profile(&self, mode: PerformanceMode) -> &ModeProfile {
        self.profiles
            .get(mode.key())
            .expect("profiles initialized for all modes")
    }

    pub fn profile_mut(&mut self, mode: PerformanceMode) -> &mut ModeProfile {
        self.ensure_profiles();
        self.profiles
            .get_mut(mode.key())
            .expect("profiles initialized for all modes")
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &json).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).or_else(|_| fs::write(&path, &json)).map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fan_curve_roundtrip() {
        let curve = FanCurve::default_cpu(PerformanceMode::Balanced);
        let bytes = curve.to_acpi_bytes();
        let parsed = FanCurve::from_acpi_bytes(&bytes).unwrap();
        assert_eq!(curve, parsed);
    }

    #[test]
    fn config_serialization_roundtrip() {
        let cfg = AppConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let decoded: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.charge_limit, 80);
        assert_eq!(decoded.profile(PerformanceMode::Turbo).fppt_watts, 93);
    }
}
