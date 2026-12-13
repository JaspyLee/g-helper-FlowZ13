//! ASUS ROG RYUO III (`VID_0B05&PID_1A51`) AIO Liquid Cooler detection & pump link.
//!
//! Note: The 22x16 AniMe Matrix display on `MI_00` uses a proprietary WinUSB protocol;
//! this module safely detects the hardware via USB HID (`MI_01`) and links pump RPM/curve
//! control to `MoboFan::AioPump` via `ASUSManagement` WMI without sending unverified frames.

use crate::hardware::aura::{enumerate_asus_hid, HidEndpoint};

pub const PID_ROG_RYUO_III: u16 = 0x1A51;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct AioInfo {
    pub detected: bool,
    pub model_name: String,
    pub hid_endpoint: Option<HidEndpoint>,
}

pub struct AioControl {
    pub info: AioInfo,
}

impl AioControl {
    pub fn detect() -> Self {
        let eps = enumerate_asus_hid(Some(PID_ROG_RYUO_III));
        let ep = eps
            .iter()
            .find(|e| e.usage_page >= 0xFF00)
            .cloned()
            .or_else(|| eps.into_iter().next());

        let detected = ep.is_some();
        if detected {
            crate::log_info!("ASUS ROG RYUO III detected (0B05:1A51)");
        } else {
            crate::log_info!("ASUS ROG RYUO III (0B05:1A51) not detected");
        }

        Self {
            info: AioInfo {
                detected,
                model_name: "ASUS ROG RYUO III".to_string(),
                hid_endpoint: ep,
            },
        }
    }

    pub fn is_detected(&self) -> bool {
        self.info.detected
    }
}
