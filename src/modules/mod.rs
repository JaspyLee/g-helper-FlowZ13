pub mod ds_bt_mic;
#[allow(unused_imports)]
pub use g_helper_x3d::wall_power;

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub version: &'static str,
    pub description: &'static str,
}

pub const REGISTERED_MODULES: &[ModuleDescriptor] = &[
    ModuleDescriptor {
        id: "ds-bt-mic",
        name: "DualSense BT Mic Bridge",
        category: "Audio / Controller",
        version: "0.1.0",
        description: "Streams 48 kHz Opus microphone audio from a Bluetooth DualSense / DualSense Edge (0x31/0x32) to a virtual audio render endpoint via WASAPI with adaptive clock-drift resampling.",
    },
    ModuleDescriptor {
        id: "wall-power",
        name: "Wall Power Estimator",
        category: "Power / Telemetry",
        version: "0.1.0",
        description: "Computes real-time AC wall wattage, uncertainty bounds, subsystem breakdown, PSU efficiency, session Wh, and projected daily kWh from live sensors or fuzzy thermal/fan inference.",
    },
];
