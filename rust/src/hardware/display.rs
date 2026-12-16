use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ALL_PATHS,
    QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE,
    SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_EXTERNAL, SDC_TOPOLOGY_INTERNAL,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsExW, CDS_UPDATEREGISTRY, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, EDS_RAWMODE, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
};

const DISPLAYCONFIG_PATH_ACTIVE: u32 = 0x0000_0001;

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

/// Snapshot of built-in panel & external monitor topology queried via Windows CCD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltInDisplayState {
    pub has_internal: bool,
    pub internal_active: bool,
    pub external_connected: bool,
    pub external_active: bool,
    pub external_count: usize,
    pub internal_name: String,
}

impl Default for BuiltInDisplayState {
    fn default() -> Self {
        Self {
            has_internal: true,
            internal_active: true,
            external_connected: false,
            external_active: false,
            external_count: 0,
            internal_name: "Internal Panel".to_string(),
        }
    }
}

impl BuiltInDisplayState {
    /// Returns `true` when it is safe to turn off the built-in display
    /// (requires at least one external display connected so the system never black-screens).
    pub fn can_turn_off_internal(&self) -> bool {
        self.has_internal && self.internal_active && self.external_connected
    }

    /// Returns `true` when the built-in display is currently shut off and can be re-enabled.
    pub fn can_turn_on_internal(&self) -> bool {
        self.has_internal && !self.internal_active
    }
}

fn is_internal_target(target: &DISPLAYCONFIG_TARGET_DEVICE_NAME) -> bool {
    target.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
        || target.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
}

fn query_target_info(path: &DISPLAYCONFIG_PATH_INFO) -> Option<DISPLAYCONFIG_TARGET_DEVICE_NAME> {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    target.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    target.header.adapterId = path.targetInfo.adapterId;
    target.header.id = path.targetInfo.id;
    if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } == 0 {
        Some(target)
    } else {
        None
    }
}

/// Inspects all Windows CCD display paths (`QDC_ALL_PATHS`) to determine whether the
/// built-in panel is active and whether an external monitor/TV is connected.
pub fn query_builtin_display_state() -> BuiltInDisplayState {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let err = unsafe { GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut path_count, &mut mode_count) };
    if err.0 != 0 || path_count == 0 {
        return BuiltInDisplayState::default();
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ALL_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err.0 != 0 {
        return BuiltInDisplayState::default();
    }

    // Group candidate paths by unique physical target (adapter LUID + target ID)
    // storing: (is_internal, is_available, is_active, friendly_name)
    let mut targets: HashMap<(i32, u32, u32), (bool, bool, bool, String)> = HashMap::new();

    for path in &paths[..path_count as usize] {
        let key = (
            path.targetInfo.adapterId.HighPart,
            path.targetInfo.adapterId.LowPart,
            path.targetInfo.id,
        );
        let active = (path.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0;
        let available = path.targetInfo.targetAvailable.as_bool() || active;

        if let Some(entry) = targets.get_mut(&key) {
            entry.1 |= available;
            entry.2 |= active;
            continue;
        }

        if let Some(target) = query_target_info(path) {
            let internal = is_internal_target(&target);
            let name = utf16_to_string(&target.monitorFriendlyDeviceName);
            targets.insert(key, (internal, available, active, name));
        }
    }

    let mut state = BuiltInDisplayState {
        has_internal: false,
        internal_active: false,
        external_connected: false,
        external_active: false,
        external_count: 0,
        internal_name: "Internal Panel".to_string(),
    };

    for (internal, available, active, name) in targets.into_values() {
        if !available {
            continue;
        }
        if internal {
            state.has_internal = true;
            state.internal_active |= active;
            if !name.is_empty() {
                state.internal_name = name;
            }
        } else {
            state.external_connected = true;
            state.external_active |= active;
            state.external_count += 1;
        }
    }

    state
}

/// Safely enables or disables the built-in display panel via Windows CCD (`SetDisplayConfig`).
/// Refuses to shut off the built-in panel if no external display is connected.
pub fn set_internal_display_enabled(enable: bool) -> Result<String, String> {
    let state = query_builtin_display_state();

    if !state.has_internal {
        return Err("No built-in display panel detected.".to_string());
    }

    if enable {
        if state.internal_active {
            return Ok("Built-in display is already on".to_string());
        }
        let flags = if state.external_connected {
            SDC_TOPOLOGY_EXTEND | SDC_APPLY | SDC_ALLOW_CHANGES
        } else {
            SDC_TOPOLOGY_INTERNAL | SDC_APPLY | SDC_ALLOW_CHANGES
        };
        let res = unsafe { SetDisplayConfig(None, None, flags) };
        if res == 0 {
            crate::log_info!("Built-in display turned ON (CCD topology restore)");
            return Ok("Built-in display turned ON".to_string());
        }
        // Fallback to internal-only if Extend failed (e.g. external disconnected mid-call)
        let fb = unsafe {
            SetDisplayConfig(None, None, SDC_TOPOLOGY_INTERNAL | SDC_APPLY | SDC_ALLOW_CHANGES)
        };
        if fb == 0 {
            crate::log_info!("Built-in display turned ON (internal-only fallback)");
            return Ok("Built-in display turned ON".to_string());
        }
        return Err(format!("Failed to turn on built-in display (Win32 error {res})"));
    }

    // Turning OFF built-in display
    if !state.internal_active {
        return Ok("Built-in display is already off".to_string());
    }
    if !state.external_connected {
        return Err(
            "Safety block: connect an external monitor or TV before turning off the built-in display."
                .to_string(),
        );
    }

    // Path 1: If one or more external displays are already active, drop ONLY the internal path(s)
    // from the active CCD config so multi-monitor external layouts/HDR/Hz remain untouched.
    if state.external_active {
        if disable_internal_from_active_paths() {
            crate::log_info!("Built-in display turned OFF (preserved active external display layout)");
            return Ok("Built-in display turned OFF".to_string());
        }
    }

    // Path 2: Native Windows "Second screen only" (`SDC_TOPOLOGY_EXTERNAL`) — also activates
    // a connected-but-inactive external display (such as an LG C1 TV) in one atomic step.
    let res = unsafe {
        SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTERNAL | SDC_APPLY | SDC_ALLOW_CHANGES)
    };
    if res == 0 {
        crate::log_info!("Built-in display turned OFF (external-only topology)");
        return Ok("Built-in display turned OFF".to_string());
    }

    Err(format!(
        "Failed to turn off built-in display (Win32 error {res})"
    ))
}

fn disable_internal_from_active_paths() -> bool {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if err.0 != 0 || path_count == 0 {
        return false;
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
        return false;
    }

    let external_paths: Vec<DISPLAYCONFIG_PATH_INFO> = paths[..path_count as usize]
        .iter()
        .copied()
        .filter(|path| {
            query_target_info(path)
                .map(|t| !is_internal_target(&t))
                .unwrap_or(true)
        })
        .collect();

    if external_paths.is_empty() || external_paths.len() == path_count as usize {
        return false;
    }

    let res = unsafe {
        SetDisplayConfig(
            Some(&external_paths),
            Some(&modes[..mode_count as usize]),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE,
        )
    };
    res == 0
}

pub fn find_internal_display() -> Option<DisplayInfo> {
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

    for path in &paths[..path_count as usize] {
        let Some(target) = query_target_info(path) else {
            continue;
        };

        if !is_internal_target(&target) {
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
        if let Some(info) = query_display_modes(&gdi_name, friendly_name) {
            return Some(info);
        }
    }

    // If an internal display exists physically but is currently shut off, return None rather than
    // mistaking an external display (like the LG C1) for the internal Nebula panel.
    let state = query_builtin_display_state();
    if state.has_internal && !state.internal_active {
        return None;
    }

    fallback_primary_display()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_display_safety_guard_requires_external_monitor() {
        let solo = BuiltInDisplayState {
            has_internal: true,
            internal_active: true,
            external_connected: false,
            external_active: false,
            external_count: 0,
            internal_name: "Nebula".into(),
        };
        assert!(!solo.can_turn_off_internal());
        assert!(!solo.can_turn_on_internal());

        let with_tv = BuiltInDisplayState {
            has_internal: true,
            internal_active: true,
            external_connected: true,
            external_active: true,
            external_count: 1,
            internal_name: "Nebula".into(),
        };
        assert!(with_tv.can_turn_off_internal());
        assert!(!with_tv.can_turn_on_internal());

        let internal_off = BuiltInDisplayState {
            has_internal: true,
            internal_active: false,
            external_connected: true,
            external_active: true,
            external_count: 1,
            internal_name: "Nebula".into(),
        };
        assert!(!internal_off.can_turn_off_internal());
        assert!(internal_off.can_turn_on_internal());
    }
}
