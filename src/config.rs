use crate::logger;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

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

    pub fn key(self) -> &'static str {
        match self {
            PerformanceMode::Balanced => "balanced",
            PerformanceMode::Turbo => "turbo",
            PerformanceMode::Silent => "silent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuraMode {
    Off = 0,
    Static = 1,
    Breathe = 2,
    ColorCycle = 4,
    Rainbow = 5,
    Strobe = 3,
    RyuoSync = 6,
}

impl AuraMode {
    pub const ALL: [AuraMode; 7] = [
        AuraMode::Static,
        AuraMode::Breathe,
        AuraMode::ColorCycle,
        AuraMode::Rainbow,
        AuraMode::Strobe,
        AuraMode::RyuoSync,
        AuraMode::Off,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AuraMode::Off => "Off",
            AuraMode::Static => "Static",
            AuraMode::Breathe => "Breathe",
            AuraMode::ColorCycle => "Color Cycle",
            AuraMode::Rainbow => "Rainbow",
            AuraMode::Strobe => "Strobe",
            AuraMode::RyuoSync => "RYUO Sync",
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuraRyuoStyle {
    Harmony,
    SpatialRing,
    Complementary,
}

impl AuraRyuoStyle {
    pub const ALL: [AuraRyuoStyle; 3] = [
        AuraRyuoStyle::Harmony,
        AuraRyuoStyle::SpatialRing,
        AuraRyuoStyle::Complementary,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AuraRyuoStyle::Harmony => "Match + Complement",
            AuraRyuoStyle::SpatialRing => "Spatial Match",
            AuraRyuoStyle::Complementary => "Complementary",
        }
    }
}

/// 8-point motherboard fan curve: 8 temperatures (°C) + 8 fan duty (%).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve {
    pub temps: [u8; 8],
    pub speeds: [u8; 8],
}

impl FanCurve {
    /// Ensures strictly ascending temperatures and monotonic non-decreasing speeds.
    pub fn normalize(&mut self, clamp_grid: bool) {
        let mut prev_t = 20u8;
        for i in 0..8 {
            let mut t = self.temps[i].clamp(20, 105);
            if clamp_grid {
                let min_x = (25 + (i as u8) * 10).min(100);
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
            PerformanceMode::Silent => Self {
                temps: [30, 45, 55, 65, 72, 78, 84, 90],
                speeds: [20, 22, 28, 35, 45, 58, 75, 100],
            },
            PerformanceMode::Balanced => Self {
                temps: [30, 45, 55, 65, 72, 78, 84, 90],
                speeds: [25, 32, 42, 55, 68, 82, 92, 100],
            },
            PerformanceMode::Turbo => Self {
                temps: [30, 40, 50, 60, 68, 74, 80, 85],
                speeds: [40, 50, 62, 74, 84, 92, 98, 100],
            },
        }
    }

    pub fn default_chassis(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Silent => Self {
                temps: [30, 45, 55, 65, 72, 78, 84, 90],
                speeds: [15, 20, 26, 34, 44, 56, 70, 90],
            },
            PerformanceMode::Balanced => Self {
                temps: [30, 45, 55, 65, 72, 78, 84, 90],
                speeds: [25, 30, 40, 52, 65, 78, 90, 100],
            },
            PerformanceMode::Turbo => Self {
                temps: [30, 40, 50, 60, 68, 74, 80, 85],
                speeds: [35, 45, 58, 70, 82, 90, 96, 100],
            },
        }
    }

    pub fn default_pump(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Silent => Self {
                temps: [30, 45, 55, 65, 72, 78, 84, 90],
                speeds: [55, 60, 65, 72, 80, 88, 95, 100],
            },
            PerformanceMode::Balanced => Self {
                temps: [30, 45, 55, 65, 72, 78, 84, 90],
                speeds: [65, 70, 75, 82, 88, 94, 98, 100],
            },
            PerformanceMode::Turbo => Self {
                temps: [30, 40, 50, 60, 68, 74, 80, 85],
                speeds: [80, 85, 90, 94, 98, 100, 100, 100],
            },
        }
    }
}

/// Per-performance-mode desktop tuning profile (AMD Ryzen 7 9800X3D + RTX 5070 Ti + B650E-I).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeProfile {
    pub apply_power: bool,
    pub ppt_watts: u32,
    pub tdc_amps: u32,
    pub edc_amps: u32,
    pub tjmax_c: u32,
    pub pbo_boost_mhz: u16,
    pub pbo_scalar: u8,
    /// Windows CPU Boost mode (0=Disabled, 2=Aggressive, 4=Efficient Aggressive, etc.)
    pub cpu_boost: i32,

    pub apply_co: bool,
    pub co_all_core: i32, // -50..=30
    pub co_per_core_enabled: bool,
    pub co_per_core: [i32; 8],

    pub apply_gpu: bool,
    pub gpu_power_watts: u32, // 250..=300W on RTX 5070 Ti

    pub apply_fans: bool,
    pub cpu_fan: FanCurve,
    pub chassis_fan: FanCurve,
    pub aio_pump: FanCurve,
}

impl Default for ModeProfile {
    fn default() -> Self {
        Self::default_for(PerformanceMode::Balanced)
    }
}

impl ModeProfile {
    pub fn default_for(mode: PerformanceMode) -> Self {
        match mode {
            PerformanceMode::Silent => Self {
                apply_power: false,
                ppt_watts: 65,
                tdc_amps: 45,
                edc_amps: 75,
                tjmax_c: 75,
                pbo_boost_mhz: 0,
                pbo_scalar: 1,
                cpu_boost: 0,
                apply_co: false,
                co_all_core: -20,
                co_per_core_enabled: false,
                co_per_core: [-20; 8],
                apply_gpu: false,
                gpu_power_watts: 250,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                chassis_fan: FanCurve::default_chassis(mode),
                aio_pump: FanCurve::default_pump(mode),
            },
            PerformanceMode::Balanced => Self {
                apply_power: false,
                ppt_watts: 120,
                tdc_amps: 90,
                edc_amps: 140,
                tjmax_c: 85,
                pbo_boost_mhz: 0,
                pbo_scalar: 1,
                cpu_boost: 4, // Efficient Aggressive
                apply_co: false,
                co_all_core: -20,
                co_per_core_enabled: false,
                co_per_core: [-20; 8],
                apply_gpu: false,
                gpu_power_watts: 280,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                chassis_fan: FanCurve::default_chassis(mode),
                aio_pump: FanCurve::default_pump(mode),
            },
            PerformanceMode::Turbo => Self {
                apply_power: false,
                ppt_watts: 162,
                tdc_amps: 120,
                edc_amps: 180,
                tjmax_c: 95,
                pbo_boost_mhz: 200,
                pbo_scalar: 1,
                cpu_boost: 2, // Aggressive
                apply_co: false,
                co_all_core: -25,
                co_per_core_enabled: false,
                co_per_core: [-25; 8],
                apply_gpu: false,
                gpu_power_watts: 300,
                apply_fans: false,
                cpu_fan: FanCurve::default_cpu(mode),
                chassis_fan: FanCurve::default_chassis(mode),
                aio_pump: FanCurve::default_pump(mode),
            },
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
    pub cec_hdmi_port: u8,
    pub webos_enabled: bool,
    pub tv_ip: String,
    pub webos_client_key: String,
    pub cooldown_secs: u64,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatrixMode {
    Off,
    AlignCalibration,
    StaticColor,
    Breathing,
    RainbowSpiral,
    Plasma,
    MatrixRain,
    Fire,
    Fireflies,
    WarpComets,
    Lightning,
    PulseRings,
    Radar,
    Starfield,
    Telemetry,
    GtaViHud,
    ScrollingText,
    CustomMedia,
    ScreenMirror,
}

impl MatrixMode {
    pub const ALL: [MatrixMode; 19] = [
        MatrixMode::Off,
        MatrixMode::AlignCalibration,
        MatrixMode::StaticColor,
        MatrixMode::Breathing,
        MatrixMode::RainbowSpiral,
        MatrixMode::Plasma,
        MatrixMode::MatrixRain,
        MatrixMode::Fire,
        MatrixMode::Fireflies,
        MatrixMode::WarpComets,
        MatrixMode::Lightning,
        MatrixMode::PulseRings,
        MatrixMode::Radar,
        MatrixMode::Starfield,
        MatrixMode::Telemetry,
        MatrixMode::GtaViHud,
        MatrixMode::ScrollingText,
        MatrixMode::CustomMedia,
        MatrixMode::ScreenMirror,
    ];

    pub fn label(self) -> &'static str {
        match self {
            MatrixMode::Off => "Off",
            MatrixMode::AlignCalibration => "Align ↑ Test",
            MatrixMode::StaticColor => "Static Color",
            MatrixMode::Breathing => "Breathing",
            MatrixMode::RainbowSpiral => "Rainbow Spiral",
            MatrixMode::Plasma => "Plasma Wave",
            MatrixMode::MatrixRain => "Matrix Rain",
            MatrixMode::Fire => "Fire / Ember",
            MatrixMode::Fireflies => "Fireflies",
            MatrixMode::WarpComets => "Nebula Comets",
            MatrixMode::Lightning => "Storm / Arc",
            MatrixMode::PulseRings => "Sonar Rings",
            MatrixMode::Radar => "Radar Sweep",
            MatrixMode::Starfield => "Starfield",
            MatrixMode::Telemetry => "Live Telemetry",
            MatrixMode::GtaViHud => "GTA VI HUD",
            MatrixMode::ScrollingText => "Scrolling Text",
            MatrixMode::CustomMedia => "Custom GIF / Image",
            MatrixMode::ScreenMirror => "Screen Mirror",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatrixTelemetrySource {
    Cycle,
    CpuTemp,
    GpuTemp,
    CpuPower,
    Clock,
}

impl MatrixTelemetrySource {
    pub const ALL: [MatrixTelemetrySource; 5] = [
        MatrixTelemetrySource::Cycle,
        MatrixTelemetrySource::CpuTemp,
        MatrixTelemetrySource::GpuTemp,
        MatrixTelemetrySource::CpuPower,
        MatrixTelemetrySource::Clock,
    ];

    pub fn label(self) -> &'static str {
        match self {
            MatrixTelemetrySource::Cycle => "Auto Cycle",
            MatrixTelemetrySource::CpuTemp => "CPU Temp (°C)",
            MatrixTelemetrySource::GpuTemp => "GPU Temp (°C)",
            MatrixTelemetrySource::CpuPower => "CPU Power (W)",
            MatrixTelemetrySource::Clock => "Clock (HH:MM)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalibrationPattern {
    Orientation,
    Geometry,
    GammaRamp,
    SparkTest,
    ColorBars,
}

impl CalibrationPattern {
    pub const ALL: [CalibrationPattern; 5] = [
        CalibrationPattern::Orientation,
        CalibrationPattern::Geometry,
        CalibrationPattern::GammaRamp,
        CalibrationPattern::SparkTest,
        CalibrationPattern::ColorBars,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CalibrationPattern::Orientation => "Align ↑",
            CalibrationPattern::Geometry => "Grid & Cross",
            CalibrationPattern::GammaRamp => "Gamma Ramp",
            CalibrationPattern::SparkTest => "Spark Dots",
            CalibrationPattern::ColorBars => "Color Bars",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FirePalette {
    Classic,
    TwoColor,
    Rainbow,
}

impl FirePalette {
    pub const ALL: [FirePalette; 3] = [
        FirePalette::Classic,
        FirePalette::TwoColor,
        FirePalette::Rainbow,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FirePalette::Classic => "Classic",
            FirePalette::TwoColor => "Two-Color",
            FirePalette::Rainbow => "Rainbow RGB",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MatrixConfig {
    pub enabled: bool,
    pub mode: MatrixMode,
    pub rotation_deg: i32,
    pub flip_h: bool,
    pub edge_fade: bool,
    pub brightness_pct: u8,
    pub speed_pct: u8,
    pub fps: u8,
    pub color_primary: [u8; 3],
    pub color_secondary: [u8; 3],
    pub fire_palette: FirePalette,
    pub fire_color_base: [u8; 3],
    pub fire_color_tip: [u8; 3],
    pub fire_sparks_enabled: bool,
    pub fire_intensity_pct: u8,
    pub calibration_pattern: CalibrationPattern,
    pub gta_hud_port: u16,
    pub gta_hud_demo: bool,
    pub telemetry_source: MatrixTelemetrySource,
    pub custom_text: String,
    pub media_path: String,
    pub screen_center_x: f32,
    pub screen_center_y: f32,
    pub screen_radius_pct: f32,
    pub screen_saturation: f32,
    pub screen_gamma: f32,
    pub calibrated_rotation_deg: i32,
    pub calibrated_flip_h: bool,
}

impl Default for MatrixConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: MatrixMode::RainbowSpiral,
            rotation_deg: 45,
            flip_h: false,
            edge_fade: false,
            brightness_pct: 75,
            speed_pct: 50,
            fps: 20,
            color_primary: [235, 38, 60],
            color_secondary: [56, 189, 248],
            fire_palette: FirePalette::Classic,
            fire_color_base: [255, 42, 10],
            fire_color_tip: [255, 220, 75],
            fire_sparks_enabled: true,
            fire_intensity_pct: 75,
            calibration_pattern: CalibrationPattern::Orientation,
            gta_hud_port: 27645,
            gta_hud_demo: false,
            telemetry_source: MatrixTelemetrySource::Cycle,
            custom_text: "9800X3D".to_string(),
            media_path: String::new(),
            screen_center_x: 0.5,
            screen_center_y: 0.5,
            screen_radius_pct: 0.18,
            screen_saturation: 1.25,
            screen_gamma: 1.0,
            calibrated_rotation_deg: 45,
            calibrated_flip_h: false,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum DsMicInputSource {
    Auto = 0,
    InternalMic = 1,
    HeadsetMic = 2,
}

impl DsMicInputSource {
    pub const ALL: [DsMicInputSource; 3] = [
        DsMicInputSource::Auto,
        DsMicInputSource::InternalMic,
        DsMicInputSource::HeadsetMic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DsMicInputSource::Auto => "Auto (Headset > Internal)",
            DsMicInputSource::InternalMic => "Controller Mic",
            DsMicInputSource::HeadsetMic => "3.5mm Headset Mic",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DsBtMicConfig {
    pub enabled: bool,
    pub mic_volume_pct: u8, // 0..=100 (maps 1:1 to 0x00..=0x64)
    pub mic_select: DsMicInputSource,
    pub noise_cancellation: bool,
    pub keepalive_ms: u64,
    pub output_device_id: String,
    pub opus_dll_path: String,
}

impl Default for DsBtMicConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mic_volume_pct: 85, // 0x55
            mic_select: DsMicInputSource::Auto,
            noise_cancellation: true,
            keepalive_ms: 2000,
            output_device_id: String::new(),
            opus_dll_path: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WallPowerPreset {
    Desktop9800x3d,
    RogAllyX,
    RogFlowZ13,
    GenericDesktop,
}

impl WallPowerPreset {
    pub const ALL: [WallPowerPreset; 4] = [
        WallPowerPreset::Desktop9800x3d,
        WallPowerPreset::RogAllyX,
        WallPowerPreset::RogFlowZ13,
        WallPowerPreset::GenericDesktop,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WallPowerPreset::Desktop9800x3d => "9800X3D + RTX 5070 Ti",
            WallPowerPreset::RogAllyX => "ROG Ally X",
            WallPowerPreset::RogFlowZ13 => "ROG Flow Z13",
            WallPowerPreset::GenericDesktop => "Generic Desktop",
        }
    }

    pub fn to_profile(self, psu_rated_w: u32) -> g_helper_x3d::wall_power::PlatformProfile {
        let mut p = match self {
            WallPowerPreset::Desktop9800x3d => {
                g_helper_x3d::wall_power::PlatformProfile::desktop_9800x3d_rtx5070ti()
            }
            WallPowerPreset::RogAllyX => {
                g_helper_x3d::wall_power::PlatformProfile::rog_ally_x()
            }
            WallPowerPreset::RogFlowZ13 => {
                g_helper_x3d::wall_power::PlatformProfile::rog_flow_z13()
            }
            WallPowerPreset::GenericDesktop => {
                g_helper_x3d::wall_power::PlatformProfile::generic_desktop()
            }
        };
        if psu_rated_w >= 45 {
            p.psu_rated_w = psu_rated_w as f32;
        }
        p
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WallPowerConfig {
    pub enabled: bool,
    pub preset: WallPowerPreset,
    pub supply: g_helper_x3d::wall_power::SupplyMode,
    pub wall_path: g_helper_x3d::wall_power::WallPathMode,
    pub psu_rated_w: u32,
    pub peripherals_w: u8,
    pub kwh_cost_cents: u8,
}

impl Default for WallPowerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            preset: WallPowerPreset::Desktop9800x3d,
            supply: g_helper_x3d::wall_power::SupplyMode::AtxPsu80PlusGold,
            wall_path: g_helper_x3d::wall_power::WallPathMode::SurgeProtector,
            psu_rated_w: 850,
            peripherals_w: 8,
            kwh_cost_cents: 16,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub active_mode: PerformanceMode,
    pub profiles: BTreeMap<String, ModeProfile>,

    // Motherboard Aura RGB (0B05:19AF) & Windows Dynamic Lighting
    pub aura_brightness_pct: u8, // 0..=100
    pub aura_saturation_pct: u8, // 0..=100
    pub aura_hyper_saturation: bool,
    pub aura_mode: AuraMode,
    pub aura_speed: AuraSpeed,
    pub aura_color: [u8; 3],
    pub aura_ryuo_style: AuraRyuoStyle,
    pub windows_dynamic_lighting: bool,

    // ROG RYUO III 22x16 Front-Panel Pixel Matrix (0B05:1A51)
    pub matrix: MatrixConfig,

    // System & UI
    pub disable_aspm: bool,
    pub disable_standby_net: bool,
    pub clamp_fan_grid: bool,
    pub dark_theme: bool,
    pub always_on_top: bool,
    pub start_minimized: bool,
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

    // LG C1 TV Wake
    pub tv_wake: TvWakeConfig,

    // Modular Components (Modules tab)
    pub ds_bt_mic: DsBtMicConfig,
    pub wall_power: WallPowerConfig,

    // Expandable controller roster visible slots (2..=8)
    pub visible_controller_slots: usize,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        for mode in PerformanceMode::ALL {
            profiles.insert(mode.key().to_string(), ModeProfile::default_for(mode));
        }

        Self {
            active_mode: PerformanceMode::Balanced,
            profiles,
            aura_brightness_pct: 80,
            aura_saturation_pct: 75,
            aura_hyper_saturation: false,
            aura_mode: AuraMode::Static,
            aura_speed: AuraSpeed::Normal,
            aura_color: [235, 38, 60], // ROG crimson
            aura_ryuo_style: AuraRyuoStyle::Harmony,
            windows_dynamic_lighting: false,
            matrix: MatrixConfig::default(),
            disable_aspm: false,
            disable_standby_net: false,
            clamp_fan_grid: false,
            dark_theme: true,
            always_on_top: false,
            start_minimized: false,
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
            ds_bt_mic: DsBtMicConfig::default(),
            wall_power: WallPowerConfig::default(),
            visible_controller_slots: 2,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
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
        self.ds_bt_mic.mic_volume_pct = self.ds_bt_mic.mic_volume_pct.min(100);
        self.wall_power.psu_rated_w = self.wall_power.psu_rated_w.clamp(45, 2000);
        self.wall_power.peripherals_w = self.wall_power.peripherals_w.min(100);
        self.wall_power.kwh_cost_cents = self.wall_power.kwh_cost_cents.clamp(1, 100);
        if self.aura_saturation_pct > 100 {
            self.aura_saturation_pct = (self.aura_saturation_pct / 2).min(100);
        }
        self.matrix.rotation_deg = self.matrix.rotation_deg.rem_euclid(360);
        self.matrix.calibrated_rotation_deg = self.matrix.calibrated_rotation_deg.rem_euclid(360);
        self.matrix.brightness_pct = self.matrix.brightness_pct.min(100);
        if self.matrix.speed_pct > 100 {
            self.matrix.speed_pct = (self.matrix.speed_pct / 2).min(100);
        }
        self.matrix.fire_intensity_pct = self.matrix.fire_intensity_pct.min(100);
        self.matrix.fps = self.matrix.fps.clamp(5, 30);
        if !self.matrix.screen_center_x.is_finite() {
            self.matrix.screen_center_x = 0.5;
        } else {
            self.matrix.screen_center_x = self.matrix.screen_center_x.clamp(0.0, 1.0);
        }
        if !self.matrix.screen_center_y.is_finite() {
            self.matrix.screen_center_y = 0.5;
        } else {
            self.matrix.screen_center_y = self.matrix.screen_center_y.clamp(0.0, 1.0);
        }
        if !self.matrix.screen_radius_pct.is_finite() {
            self.matrix.screen_radius_pct = 0.18;
        } else {
            self.matrix.screen_radius_pct = self.matrix.screen_radius_pct.clamp(0.03, 0.50);
        }
        if !self.matrix.screen_saturation.is_finite() {
            self.matrix.screen_saturation = 1.25;
        } else {
            self.matrix.screen_saturation = self.matrix.screen_saturation.clamp(0.5, 2.0);
        }
        if !self.matrix.screen_gamma.is_finite() {
            self.matrix.screen_gamma = 1.0;
        } else {
            self.matrix.screen_gamma = self.matrix.screen_gamma.clamp(0.5, 2.2);
        }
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
            self.glass_card_opacity = self.glass_card_opacity.clamp(0.0, 1.0);
        }
        if !self.glass_tint.is_finite() {
            self.glass_tint = 0.35;
        } else {
            self.glass_tint = self.glass_tint.clamp(0.0, 1.0);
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
        fs::rename(&tmp, &path)
            .or_else(|_| fs::write(&path, &json))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fan_curve_normalize_preserves_ascending_temps() {
        let mut curve = FanCurve::default_cpu(PerformanceMode::Balanced);
        curve.temps[2] = curve.temps[1];
        curve.normalize(false);
        assert!(curve.temps[2] > curve.temps[1]);
    }

    #[test]
    fn config_serialization_roundtrip() {
        let cfg = AppConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let decoded: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.profile(PerformanceMode::Silent).ppt_watts, 65);
        assert_eq!(decoded.profile(PerformanceMode::Turbo).ppt_watts, 162);
        assert_eq!(decoded.profile(PerformanceMode::Turbo).pbo_boost_mhz, 200);
        assert_eq!(decoded.profile(PerformanceMode::Turbo).gpu_power_watts, 300);
    }
}
