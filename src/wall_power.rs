//! Wall Power Measurement & Fuzzy Telemetry Inference Engine.
//!
//! Estimates true AC wall power draw (`wall_w`), uncertainty band (`wall_low_w..wall_high_w`),
//! per-subsystem breakdown, PSU AC-DC conversion efficiency, session Wh, and projected daily kWh
//! from live hardware sensors (or fuzzy thermal + fan-RPM inference when package PPT is absent).

use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SupplyMode {
    #[default]
    AtxPsu80PlusGold,
    AtxPsu80PlusPlatinum,
    UsbCPd,
    BarrelAdapter,
    Battery,
}

impl SupplyMode {
    pub const ALL: [SupplyMode; 5] = [
        SupplyMode::AtxPsu80PlusGold,
        SupplyMode::AtxPsu80PlusPlatinum,
        SupplyMode::UsbCPd,
        SupplyMode::BarrelAdapter,
        SupplyMode::Battery,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SupplyMode::AtxPsu80PlusGold => "ATX 80+ Gold",
            SupplyMode::AtxPsu80PlusPlatinum => "ATX 80+ Platinum",
            SupplyMode::UsbCPd => "USB-C PD",
            SupplyMode::BarrelAdapter => "Barrel Adapter",
            SupplyMode::Battery => "Battery (DC)",
        }
    }

    /// Load-dependent conversion efficiency (`0.0..=1.0`).
    pub fn efficiency(self, load_fraction: f32) -> f32 {
        let lf = load_fraction.clamp(0.05, 1.2);
        match self {
            SupplyMode::Battery => 1.0,
            SupplyMode::AtxPsu80PlusGold => {
                // ~87% at 20%, ~90.5% at 50%, ~87% at 100%
                let peak_dist = (lf - 0.50).abs();
                (0.905 - peak_dist * 0.14).clamp(0.80, 0.915)
            }
            SupplyMode::AtxPsu80PlusPlatinum => {
                // ~90% at 20%, ~92.5% at 50%, ~89.5% at 100%
                let peak_dist = (lf - 0.50).abs();
                (0.925 - peak_dist * 0.12).clamp(0.84, 0.935)
            }
            SupplyMode::UsbCPd => {
                // GaN USB-C PD ~86-91% across typical 20-90% load
                let peak_dist = (lf - 0.55).abs();
                (0.905 - peak_dist * 0.15).clamp(0.81, 0.91)
            }
            SupplyMode::BarrelAdapter => {
                let peak_dist = (lf - 0.55).abs();
                (0.895 - peak_dist * 0.14).clamp(0.80, 0.90)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WallPathMode {
    DirectOutlet,
    #[default]
    SurgeProtector,
    LineInteractiveUps,
}

impl WallPathMode {
    pub const ALL: [WallPathMode; 3] = [
        WallPathMode::DirectOutlet,
        WallPathMode::SurgeProtector,
        WallPathMode::LineInteractiveUps,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WallPathMode::DirectOutlet => "Direct Wall Outlet",
            WallPathMode::SurgeProtector => "Surge Strip",
            WallPathMode::LineInteractiveUps => "UPS (Battery Backup)",
        }
    }

    /// AC power cord, surge strip / UPS pass-through, and wall outlet contact losses (120 V nominal).
    pub fn outlet_loss_w(self, psu_ac_in_w: f32) -> f32 {
        if psu_ac_in_w <= 0.0 {
            return 0.0;
        }
        let ac_current = (psu_ac_in_w / 120.0).max(0.0);
        match self {
            WallPathMode::DirectOutlet => 0.30 + ac_current * ac_current * 0.18,
            WallPathMode::SurgeProtector => 1.20 + ac_current * ac_current * 0.32,
            WallPathMode::LineInteractiveUps => {
                9.00 + psu_ac_in_w * 0.030 + ac_current * ac_current * 0.35
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PowerConfidence {
    ExactTelemetry,
    #[default]
    PartialTelemetry,
    FuzzyInferred,
}

impl PowerConfidence {
    pub fn label(self) -> &'static str {
        match self {
            PowerConfidence::ExactTelemetry => "Direct Telemetry",
            PowerConfidence::PartialTelemetry => "Partial Telemetry",
            PowerConfidence::FuzzyInferred => "Fuzzy Inferred",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlatformProfile {
    pub id: &'static str,
    pub name: &'static str,
    pub base_board_w: f32,
    pub vrm_efficiency: f32,
    pub psu_rated_w: f32,
    pub psu_quiescent_w: f32,
    pub dc_harness_ohm: f32,
    pub default_supply: SupplyMode,
    pub display_base_w: f32,
    pub display_hz_extra_w: f32,
    pub fan_max_rpm: f32,
    pub fan_max_w_each: f32,
    pub idle_apu_w: f32,
    pub typical_tdp_w: f32,
    pub thermal_idle_c: f32,
    pub thermal_load_c: f32,
}

impl PlatformProfile {
    pub fn desktop_9800x3d_rtx5070ti() -> Self {
        Self {
            id: "desktop-9800x3d",
            name: "9800X3D + RTX 5070 Ti (B650E-I)",
            base_board_w: 36.0, // Chipset, DDR5, NVMe, RGB/Matrix, USB
            vrm_efficiency: 0.91,
            psu_rated_w: 850.0,
            psu_quiescent_w: 5.5,
            dc_harness_ohm: 0.018,
            default_supply: SupplyMode::AtxPsu80PlusGold,
            display_base_w: 0.0,
            display_hz_extra_w: 0.0,
            fan_max_rpm: 2400.0,
            fan_max_w_each: 3.6,
            idle_apu_w: 24.0,
            typical_tdp_w: 120.0,
            thermal_idle_c: 40.0,
            thermal_load_c: 82.0,
        }
    }

    pub fn rog_ally_x() -> Self {
        Self {
            id: "rog-ally-x",
            name: "ROG Ally X (Z1 Extreme)",
            base_board_w: 4.5,
            vrm_efficiency: 0.90,
            psu_rated_w: 65.0,
            psu_quiescent_w: 0.9,
            dc_harness_ohm: 0.085,
            default_supply: SupplyMode::UsbCPd,
            display_base_w: 3.2,
            display_hz_extra_w: 1.1,
            fan_max_rpm: 5600.0,
            fan_max_w_each: 1.8,
            idle_apu_w: 5.5,
            typical_tdp_w: 25.0,
            thermal_idle_c: 38.0,
            thermal_load_c: 78.0,
        }
    }

    pub fn rog_flow_z13() -> Self {
        Self {
            id: "rog-flow-z13",
            name: "ROG Flow Z13",
            base_board_w: 9.0,
            vrm_efficiency: 0.90,
            psu_rated_w: 130.0,
            psu_quiescent_w: 1.2,
            dc_harness_ohm: 0.075,
            default_supply: SupplyMode::UsbCPd,
            display_base_w: 5.4,
            display_hz_extra_w: 1.8,
            fan_max_rpm: 5800.0,
            fan_max_w_each: 2.2,
            idle_apu_w: 10.0,
            typical_tdp_w: 45.0,
            thermal_idle_c: 40.0,
            thermal_load_c: 82.0,
        }
    }

    pub fn generic_desktop() -> Self {
        Self {
            id: "generic-desktop",
            name: "Generic AM5 / ATX Desktop",
            base_board_w: 32.0,
            vrm_efficiency: 0.90,
            psu_rated_w: 750.0,
            psu_quiescent_w: 5.0,
            dc_harness_ohm: 0.020,
            default_supply: SupplyMode::AtxPsu80PlusGold,
            display_base_w: 0.0,
            display_hz_extra_w: 0.0,
            fan_max_rpm: 2200.0,
            fan_max_w_each: 3.0,
            idle_apu_w: 22.0,
            typical_tdp_w: 105.0,
            thermal_idle_c: 38.0,
            thermal_load_c: 80.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PowerTelemetryInput {
    pub apu_package_w: Option<f32>,
    pub dgpu_power_w: Option<f32>,
    pub configured_tdp_w: Option<f32>,
    pub cpu_temp_c: Option<f32>,
    pub fan_rpms: Vec<u32>,
    pub builtin_display_on: bool,
    pub display_hz: Option<u32>,
    pub display_brightness_pct: Option<u8>,
    pub battery_charge_w: Option<f32>,
    pub peripherals_w: f32,
    pub supply: SupplyMode,
    pub wall_path: WallPathMode,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PowerBreakdown {
    pub apu_w: f32,
    pub dgpu_w: f32,
    pub board_and_ram_w: f32,
    pub display_w: f32,
    pub fans_w: f32,
    pub peripherals_w: f32,
    pub vrm_loss_w: f32,
    pub cable_and_mobo_loss_w: f32,
    pub psu_loss_w: f32,
    pub outlet_and_cord_loss_w: f32,
    pub battery_charge_w: f32,
    pub dc_system_w: f32,
}

impl PowerBreakdown {
    pub fn total_delivery_losses_w(&self) -> f32 {
        self.vrm_loss_w + self.cable_and_mobo_loss_w + self.psu_loss_w + self.outlet_and_cord_loss_w
    }
}

#[derive(Debug, Clone, Default)]
pub struct WallPowerEstimate {
    pub wall_w: f32,
    pub wall_low_w: f32,
    pub wall_high_w: f32,
    pub breakdown: PowerBreakdown,
    pub daily_kwh: f32,
    pub session_wh: f32,
    pub avg_wall_w: f32,
    pub peak_wall_w: f32,
    pub psu_efficiency: f32,
    pub end_to_end_efficiency: f32,
    pub confidence: PowerConfidence,
    pub inferred_apu: bool,
}

pub struct WallPowerTracker {
    profile: PlatformProfile,
    last_tick: Option<Instant>,
    session_wh: f32,
    ema_wall_w: f32,
    peak_wall_w: f32,
    samples: u64,
    latest: Option<WallPowerEstimate>,
}

impl WallPowerTracker {
    pub fn new(profile: PlatformProfile) -> Self {
        Self {
            profile,
            last_tick: None,
            session_wh: 0.0,
            ema_wall_w: 0.0,
            peak_wall_w: 0.0,
            samples: 0,
            latest: None,
        }
    }

    pub fn set_profile(&mut self, profile: PlatformProfile) {
        self.profile = profile;
    }

    pub fn reset_session(&mut self) {
        self.session_wh = 0.0;
        self.ema_wall_w = 0.0;
        self.peak_wall_w = 0.0;
        self.samples = 0;
        self.last_tick = None;
    }

    pub fn latest(&self) -> Option<WallPowerEstimate> {
        self.latest.clone()
    }

    pub fn update(&mut self, input: &PowerTelemetryInput) -> WallPowerEstimate {
        let now = Instant::now();
        let dt_secs = self
            .last_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.05, 10.0))
            .unwrap_or(1.5);
        self.last_tick = Some(now);
        self.update_with_dt(input, dt_secs)
    }

    pub fn update_with_dt(&mut self, input: &PowerTelemetryInput, dt_secs: f32) -> WallPowerEstimate {
        let p = &self.profile;
        let tdp_cap = input.configured_tdp_w.unwrap_or(p.typical_tdp_w).max(5.0);

        let (apu_w, inferred_apu) = match input.apu_package_w.filter(|v| v.is_finite() && *v >= 0.0) {
            Some(w) => (w, false),
            None => {
                // Fuzzy inference combining normalized thermal headroom + fan RPM ratio
                let temp_load = input.cpu_temp_c.map(|tc| {
                    let span = (p.thermal_load_c - p.thermal_idle_c).max(10.0);
                    ((tc - p.thermal_idle_c) / span).clamp(0.0, 1.15)
                });
                let active_rpms: Vec<f32> = input
                    .fan_rpms
                    .iter()
                    .copied()
                    .filter(|&rpm| rpm > 0)
                    .map(|rpm| (rpm as f32 / p.fan_max_rpm.max(500.0)).clamp(0.0, 1.15))
                    .collect();
                let fan_load = if active_rpms.is_empty() {
                    None
                } else {
                    Some(active_rpms.iter().sum::<f32>() / active_rpms.len() as f32)
                };

                let load = match (temp_load, fan_load) {
                    (Some(tl), Some(fl)) => (tl * 0.62 + fl * 0.38).clamp(0.0, 1.1),
                    (Some(tl), None) => tl.clamp(0.0, 1.1),
                    (None, Some(fl)) => fl.clamp(0.0, 1.1),
                    (None, None) => 0.35,
                };
                let est = p.idle_apu_w + (tdp_cap - p.idle_apu_w).max(0.0) * load.clamp(0.0, 1.0);
                (est, true)
            }
        };

        let dgpu_w = input.dgpu_power_w.filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0);

        let fans_w: f32 = input
            .fan_rpms
            .iter()
            .copied()
            .filter(|&rpm| rpm > 0)
            .map(|rpm| {
                let ratio = (rpm as f32 / p.fan_max_rpm.max(500.0)).clamp(0.0, 1.3);
                0.25 + p.fan_max_w_each * ratio.powf(2.6)
            })
            .sum();

        let display_w = if input.builtin_display_on && p.display_base_w > 0.0 {
            let br_scale = 0.45 + 0.55 * (input.display_brightness_pct.unwrap_or(65).min(100) as f32 / 100.0);
            let hz_extra = if input.display_hz.unwrap_or(60) >= 90 {
                p.display_hz_extra_w
            } else {
                0.0
            };
            p.display_base_w * br_scale + hz_extra
        } else {
            0.0
        };

        let peripherals_w = input.peripherals_w.max(0.0);
        let board_and_ram_w = p.base_board_w;

        // 1. Motherboard VRM & auxiliary DC-DC buck losses (chipset/RAM/NVMe/peripherals)
        let vrm_eff = p.vrm_efficiency.clamp(0.75, 0.98);
        let vrm_loss_w = (apu_w + dgpu_w * 0.35) * ((1.0 / vrm_eff) - 1.0)
            + (board_and_ram_w + peripherals_w) * 0.08;

        // 2. PSU <-> Motherboard/GPU DC harness (I^2 * R) & motherboard plane distribution loss
        let dc_before_cable =
            apu_w + dgpu_w + board_and_ram_w + display_w + fans_w + peripherals_w + vrm_loss_w;
        let rail_v = match input.supply {
            SupplyMode::UsbCPd | SupplyMode::BarrelAdapter => 20.0,
            _ => 12.0,
        };
        let current_a = dc_before_cable / rail_v;
        let ext_harness_loss = if input.supply == SupplyMode::Battery {
            0.0
        } else {
            current_a * current_a * p.dc_harness_ohm
        };
        let cable_and_mobo_loss_w = ext_harness_loss + dc_before_cable * 0.008;

        let dc_system_w = dc_before_cable + cable_and_mobo_loss_w;
        let charge_w = input.battery_charge_w.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0);

        let load_frac = ((dc_system_w + charge_w) / p.psu_rated_w.max(30.0)).clamp(0.05, 1.2);
        let psu_efficiency = input.supply.efficiency(load_frac);

        // 3. PSU AC-DC + quiescent losses, and 4. PSU <-> Wall outlet / strip / UPS losses
        let (wall_w, psu_loss_w, outlet_and_cord_loss_w) = if input.supply == SupplyMode::Battery {
            (0.0, 0.0, 0.0)
        } else {
            let psu_ac_in_w = (dc_system_w / psu_efficiency)
                + (charge_w / (psu_efficiency * 0.96))
                + p.psu_quiescent_w;
            let p_loss = (psu_ac_in_w - dc_system_w - charge_w).max(0.0);
            let o_loss = input.wall_path.outlet_loss_w(psu_ac_in_w);
            (psu_ac_in_w + o_loss, p_loss, o_loss)
        };

        let useful_load_w =
            apu_w + dgpu_w + board_and_ram_w + display_w + fans_w + peripherals_w + charge_w;
        let end_to_end_efficiency = if wall_w > 0.0 {
            (useful_load_w / wall_w).clamp(0.0, 1.0)
        } else {
            1.0
        };

        let confidence = if inferred_apu {
            PowerConfidence::FuzzyInferred
        } else if input.dgpu_power_w.is_some() || dgpu_w == 0.0 {
            PowerConfidence::ExactTelemetry
        } else {
            PowerConfidence::PartialTelemetry
        };

        let uncertainty = match confidence {
            PowerConfidence::ExactTelemetry => 0.07,
            PowerConfidence::PartialTelemetry => 0.12,
            PowerConfidence::FuzzyInferred => 0.20,
        };
        let wall_low_w = (wall_w * (1.0 - uncertainty)).max(0.0);
        let wall_high_w = wall_w * (1.0 + uncertainty);

        let dt = dt_secs.clamp(0.0, 60.0);
        self.session_wh += wall_w * (dt / 3600.0);
        self.samples += 1;
        if self.samples == 1 {
            self.ema_wall_w = wall_w;
        } else {
            self.ema_wall_w = self.ema_wall_w * 0.85 + wall_w * 0.15;
        }
        if wall_w > self.peak_wall_w {
            self.peak_wall_w = wall_w;
        }
        let daily_kwh = (self.ema_wall_w * 24.0) / 1000.0;

        let est = WallPowerEstimate {
            wall_w,
            wall_low_w,
            wall_high_w,
            breakdown: PowerBreakdown {
                apu_w,
                dgpu_w,
                board_and_ram_w,
                display_w,
                fans_w,
                peripherals_w,
                vrm_loss_w,
                cable_and_mobo_loss_w,
                psu_loss_w,
                outlet_and_cord_loss_w,
                battery_charge_w: charge_w,
                dc_system_w,
            },
            daily_kwh,
            session_wh: self.session_wh,
            avg_wall_w: self.ema_wall_w,
            peak_wall_w: self.peak_wall_w,
            psu_efficiency,
            end_to_end_efficiency,
            confidence,
            inferred_apu,
        };
        self.latest = Some(est.clone());
        est
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rog_ally_x_snippet_direct_and_fuzzy_inference() {
        let mut tracker = WallPowerTracker::new(PlatformProfile::rog_ally_x());
        let direct = tracker.update(&PowerTelemetryInput {
            apu_package_w: Some(25.0),
            configured_tdp_w: Some(25.0),
            cpu_temp_c: Some(68.0),
            fan_rpms: vec![3400, 3400],
            builtin_display_on: true,
            display_hz: Some(120),
            supply: SupplyMode::UsbCPd,
            ..Default::default()
        });
        assert!(!direct.inferred_apu);
        assert_eq!(direct.confidence, PowerConfidence::ExactTelemetry);
        assert!(direct.wall_w > 25.0 && direct.wall_w < 55.0, "wall={}", direct.wall_w);
        assert!(direct.wall_low_w < direct.wall_w && direct.wall_w < direct.wall_high_w);
        assert!(direct.breakdown.display_w > 2.5);
        assert!(direct.breakdown.fans_w > 0.5);
        assert!(direct.daily_kwh > 0.0);

        let fuzzy = tracker.update(&PowerTelemetryInput {
            apu_package_w: None,
            configured_tdp_w: Some(25.0),
            cpu_temp_c: Some(72.0),
            fan_rpms: vec![4200, 4200],
            builtin_display_on: true,
            display_hz: Some(120),
            supply: SupplyMode::UsbCPd,
            ..Default::default()
        });
        assert!(fuzzy.inferred_apu);
        assert_eq!(fuzzy.confidence, PowerConfidence::FuzzyInferred);
        let direct_band = direct.wall_high_w - direct.wall_low_w;
        let fuzzy_band = fuzzy.wall_high_w - fuzzy.wall_low_w;
        assert!(
            fuzzy_band > direct_band,
            "fuzzy uncertainty ({fuzzy_band}) should exceed direct ({direct_band})"
        );
    }

    #[test]
    fn desktop_9800x3d_rtx5070ti_load_and_session_energy() {
        let mut tracker = WallPowerTracker::new(PlatformProfile::desktop_9800x3d_rtx5070ti());
        let input = PowerTelemetryInput {
            apu_package_w: Some(110.0),
            dgpu_power_w: Some(280.0),
            configured_tdp_w: Some(162.0),
            cpu_temp_c: Some(75.0),
            fan_rpms: vec![1600, 1400, 2600],
            builtin_display_on: false,
            display_hz: None,
            peripherals_w: 8.0,
            supply: SupplyMode::AtxPsu80PlusGold,
            ..Default::default()
        };
        let mut e1 = tracker.update_with_dt(&input, 60.0);
        for _ in 1..60 {
            e1 = tracker.update_with_dt(&input, 60.0);
        }
        assert!(
            (480.0..=590.0).contains(&e1.wall_w),
            "expected ~480-590W AC wall draw, got {}",
            e1.wall_w
        );
        assert!((e1.session_wh - e1.wall_w).abs() < 0.5);
    }

    #[test]
    fn battery_supply_reports_zero_wall_watts_with_nonzero_dc_draw() {
        let mut tracker = WallPowerTracker::new(PlatformProfile::rog_ally_x());
        let est = tracker.update(&PowerTelemetryInput {
            apu_package_w: Some(15.0),
            fan_rpms: vec![2200, 2200],
            builtin_display_on: true,
            display_hz: Some(60),
            supply: SupplyMode::Battery,
            ..Default::default()
        });
        assert_eq!(est.wall_w, 0.0);
        assert_eq!(est.breakdown.psu_loss_w, 0.0);
        assert_eq!(est.breakdown.outlet_and_cord_loss_w, 0.0);
        assert!(est.breakdown.dc_system_w > 18.0);
    }

    #[test]
    fn mobo_psu_and_wall_outlet_losses_scale_with_load_and_wall_path() {
        let mut tracker = WallPowerTracker::new(PlatformProfile::desktop_9800x3d_rtx5070ti());
        let base_input = PowerTelemetryInput {
            apu_package_w: Some(100.0),
            dgpu_power_w: Some(250.0),
            cpu_temp_c: Some(72.0),
            fan_rpms: vec![1500, 1400],
            peripherals_w: 10.0,
            supply: SupplyMode::AtxPsu80PlusGold,
            wall_path: WallPathMode::DirectOutlet,
            ..Default::default()
        };

        let direct = tracker.update_with_dt(&base_input, 1.5);
        let strip = tracker.update_with_dt(
            &PowerTelemetryInput {
                wall_path: WallPathMode::SurgeProtector,
                ..base_input.clone()
            },
            1.5,
        );
        let ups = tracker.update_with_dt(
            &PowerTelemetryInput {
                wall_path: WallPathMode::LineInteractiveUps,
                ..base_input
            },
            1.5,
        );

        assert!(strip.breakdown.vrm_loss_w > 15.0);
        assert!(strip.breakdown.cable_and_mobo_loss_w > 5.0);
        assert!(strip.breakdown.psu_loss_w > 40.0);
        assert!(strip.breakdown.outlet_and_cord_loss_w > 1.5);

        assert!(
            ups.wall_w > strip.wall_w && strip.wall_w > direct.wall_w,
            "UPS ({}) > Surge ({}) > Direct ({})",
            ups.wall_w,
            strip.wall_w,
            direct.wall_w
        );
        assert!(strip.end_to_end_efficiency < strip.psu_efficiency);

        let useful = strip.breakdown.apu_w
            + strip.breakdown.dgpu_w
            + strip.breakdown.board_and_ram_w
            + strip.breakdown.display_w
            + strip.breakdown.fans_w
            + strip.breakdown.peripherals_w
            + strip.breakdown.battery_charge_w;
        let reconstructed = useful + strip.breakdown.total_delivery_losses_w();
        assert!((reconstructed - strip.wall_w).abs() < 0.1);
    }
}
