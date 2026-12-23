pub mod ds_bt_mic;

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub version: &'static str,
    pub description: &'static str,
}

pub const REGISTERED_MODULES: &[ModuleDescriptor] = &[ModuleDescriptor {
    id: "ds-bt-mic",
    name: "DualSense BT Mic Bridge",
    category: "Audio / Controller",
    version: "0.1.0",
    description: "Streams 48 kHz Opus microphone audio from a Bluetooth DualSense / DualSense Edge (0x31/0x32) to a virtual audio render endpoint via WASAPI with adaptive clock-drift resampling.",
}];
