use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_OTHER, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsExW, CDS_UPDATEREGISTRY, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, EDS_RAWMODE, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
};

#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub gdi_name: String,
    pub friendly_name: String,
    pub current_hz: u32,
    pub available_hz: Vec<u32>,
    pub width: u32,
    pub height: u32,
}

impl DisplayInfo {
    pub fn min_hz(&self) -> u32 {
        self.available_hz.first().copied().unwrap_or(60)
    }

    pub fn max_hz(&self) -> u32 {
        self.available_hz.last().copied().unwrap_or(180)
    }
}

pub fn find_primary_display() -> Option<DisplayInfo> {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;

    let err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if err.0 != 0 || path_count == 0 {
        return fallback_primary_display();
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];

    let err = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err.0 != 0 {
        return fallback_primary_display();
    }

    let mut fallback: Option<DisplayInfo> = None;

    for path in &paths[..path_count as usize] {
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        target.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        target.header.adapterId = path.targetInfo.adapterId;
        target.header.id = path.targetInfo.id;

        if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0 {
            continue;
        }

        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source.header.adapterId = path.sourceInfo.adapterId;
        source.header.id = path.sourceInfo.id;

        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
            continue;
        }

        let gdi_name = utf16_to_string(&source.viewGdiDeviceName);
        let friendly_name = utf16_to_string(&target.monitorFriendlyDeviceName);
        let upper = friendly_name.to_ascii_uppercase();
        let is_virtual = target.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_OTHER
            || upper.contains("SUDOMAKER")
            || upper.contains("VIRTUAL")
            || upper.contains("APOLLO");

        if let Some(info) = query_display_modes(&gdi_name, friendly_name) {
            if !is_virtual {
                return Some(info);
            }
            if fallback.is_none() {
                fallback = Some(info);
            }
        }
    }

    fallback.or_else(fallback_primary_display)
}

fn fallback_primary_display() -> Option<DisplayInfo> {
    query_display_modes(r"\\.\DISPLAY1", "Primary Display".to_string())
}

fn query_display_modes(gdi_name: &str, friendly_name: String) -> Option<DisplayInfo> {
    let wname = to_wide(gdi_name);
    let mut current = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };

    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wname.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut current,
            EDS_RAWMODE,
        )
    };
    if !ok.as_bool() {
        return None;
    }

    let cur_w = current.dmPelsWidth;
    let cur_h = current.dmPelsHeight;
    let cur_hz = current.dmDisplayFrequency;

    let mut rates = BTreeSet::new();
    if cur_hz > 0 {
        rates.insert(cur_hz);
    }

    let mut idx = 0u32;
    loop {
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR(wname.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(idx),
                &mut dm,
                EDS_RAWMODE,
            )
        };
        if !ok.as_bool() {
            break;
        }
        if dm.dmPelsWidth == cur_w && dm.dmPelsHeight == cur_h && dm.dmDisplayFrequency >= 40 {
            rates.insert(dm.dmDisplayFrequency);
        }
        idx += 1;
    }

    Some(DisplayInfo {
        gdi_name: gdi_name.to_string(),
        friendly_name: if friendly_name.is_empty() {
            "Internal Panel".to_string()
        } else {
            friendly_name
        },
        current_hz: cur_hz,
        available_hz: rates.into_iter().collect(),
        width: cur_w,
        height: cur_h,
    })
}

pub fn set_refresh_rate(gdi_name: &str, target_hz: u32) -> bool {
    let wname = to_wide(gdi_name);
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };

    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wname.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut dm,
            EDS_RAWMODE,
        )
    };
    if !ok.as_bool() {
        return false;
    }
    if dm.dmDisplayFrequency == target_hz {
        return true;
    }

    dm.dmDisplayFrequency = target_hz;
    let res = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(wname.as_ptr()),
            Some(&dm),
            None,
            CDS_UPDATEREGISTRY,
            None,
        )
    };

    let success = res == DISP_CHANGE_SUCCESSFUL;
    crate::log_info!(
        "Display {gdi_name} -> {target_hz}Hz : {}",
        if success { "OK" } else { "FAILED" }
    );
    success
}

fn utf16_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
