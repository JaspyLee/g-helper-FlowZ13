//! Native COM `root\wmi` client for ASUS (`ASUSManagement`, `AsusLedControlWmi`)
//! and AMD (`AMD_ACPI`) WMI method invocations.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::{BSTR, HRESULT, PCWSTR};
use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CLSIDFromString, CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayGetLBound,
    SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VT_UI1, VT_UI4, VT_UI8};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
};

const CLSID_WBEM_LOCATOR: &str = "{4590F811-1D3A-11D0-891F-00AA004B2E24}";
const RPC_C_AUTHN_WINNT: u32 = 10;
const WBEM_E_ACCESS_DENIED: i32 = 0x8004_1003_u32 as i32;
const WBEM_E_NOT_FOUND: i32 = 0x8004_1002_u32 as i32;
const WBEM_E_INVALID_CLASS: i32 = 0x8004_1010_u32 as i32;

#[derive(Debug, Clone)]
pub enum WmiError {
    AccessDenied,
    NotFound(String),
    Com(String),
}

impl std::fmt::Display for WmiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WmiError::AccessDenied => write!(f, "Needs Administrator (WMI access denied)"),
            WmiError::NotFound(s) => write!(f, "WMI class/instance not found: {s}"),
            WmiError::Com(s) => write!(f, "WMI COM error: {s}"),
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum WmiParam {
    U8(u8),
    U16(u16),
    U32(u32),
    I32(i32),
    Bool(bool),
    Str(String),
    U8Array(Vec<u8>),
}

#[derive(Debug, Clone, Default)]
pub struct WmiOutput {
    pub values: HashMap<String, WmiValue>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum WmiValue {
    Int(i64),
    UInt(u64),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
}

impl WmiOutput {
    pub fn get_u32(&self, name: &str) -> Option<u32> {
        match self.values.get(name)? {
            WmiValue::UInt(v) => Some(*v as u32),
            WmiValue::Int(v) => Some(*v as u32),
            _ => None,
        }
    }

    pub fn get_u8(&self, name: &str) -> Option<u8> {
        self.get_u32(name).map(|v| v as u8)
    }

    #[allow(dead_code)]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        match self.values.get(name)? {
            WmiValue::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn get_bytes(&self, name: &str) -> Option<&[u8]> {
        match self.values.get(name)? {
            WmiValue::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn enter() -> Result<Self, WmiError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized in STA (e.g. UI thread); still usable on this thread.
            Ok(Self {
                should_uninit: false,
            })
        } else if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else {
            Err(WmiError::Com(format!("CoInitializeEx failed: 0x{:08X}", hr.0)))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn map_hr(hr: HRESULT, ctx: &str) -> WmiError {
    if hr == E_ACCESSDENIED || hr.0 == WBEM_E_ACCESS_DENIED {
        WmiError::AccessDenied
    } else if hr.0 == WBEM_E_NOT_FOUND || hr.0 == WBEM_E_INVALID_CLASS {
        WmiError::NotFound(ctx.to_string())
    } else {
        WmiError::Com(format!("{ctx}: 0x{:08X}", hr.0 as u32))
    }
}

fn connect_root_wmi() -> Result<IWbemServices, WmiError> {
    let clsid_w: Vec<u16> = OsStr::new(CLSID_WBEM_LOCATOR)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let clsid = unsafe { CLSIDFromString(PCWSTR(clsid_w.as_ptr())) }
        .map_err(|e| WmiError::Com(format!("CLSIDFromString: {e}")))?;

    let locator: IWbemLocator = unsafe { CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| map_hr(e.code(), "CoCreateInstance(WbemLocator)"))?;

    let ns = BSTR::from(r"ROOT\WMI");
    let services = unsafe {
        locator.ConnectServer(&ns, &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
    }
    .map_err(|e| map_hr(e.code(), r"ConnectServer(ROOT\WMI)"))?;

    unsafe {
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            0, // RPC_C_AUTHZ_NONE
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
    }
    .map_err(|e| map_hr(e.code(), "CoSetProxyBlanket"))?;

    Ok(services)
}

fn first_instance_path(services: &IWbemServices, class_name: &str) -> Result<String, WmiError> {
    let query_lang = BSTR::from("WQL");
    let query = BSTR::from(format!("SELECT __PATH FROM {class_name}"));
    let enum_obj = unsafe {
        services.ExecQuery(
            &query_lang,
            &query,
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
    }
    .map_err(|e| map_hr(e.code(), class_name))?;

    let mut objs = [None; 1];
    let mut returned = 0u32;
    let hr = unsafe { enum_obj.Next(WBEM_INFINITE, &mut objs, &mut returned) };
    if hr.is_err() {
        return Err(map_hr(hr, class_name));
    }
    if returned == 0 {
        return Err(WmiError::NotFound(class_name.to_string()));
    }
    let obj = objs[0]
        .as_ref()
        .ok_or_else(|| WmiError::NotFound(class_name.to_string()))?;

    let mut var = VARIANT::default();
    let prop_w = to_wide("__PATH");
    unsafe { obj.Get(PCWSTR(prop_w.as_ptr()), 0, &mut var, None, None) }
        .map_err(|e| map_hr(e.code(), "__PATH"))?;

    variant_to_string(&var).ok_or_else(|| WmiError::NotFound(class_name.to_string()))
}

/// Probes whether `class_name` in `ROOT\WMI` has an accessible instance.
pub fn probe_class(class_name: &str) -> Result<(), WmiError> {
    let _com = ComGuard::enter()?;
    let services = connect_root_wmi()?;
    let _ = first_instance_path(&services, class_name)?;
    Ok(())
}

/// Executes a WMI method on the first instance of `class_name` in `ROOT\WMI` and extracts named output fields.
pub fn exec_method(
    class_name: &str,
    method_name: &str,
    params: &[(&str, WmiParam)],
    out_fields: &[&str],
) -> Result<WmiOutput, WmiError> {
    let _com = ComGuard::enter()?;
    let services = connect_root_wmi()?;
    let inst_path = first_instance_path(&services, class_name)?;

    let class_bstr = BSTR::from(class_name);
    let mut class_obj: Option<IWbemClassObject> = None;
    unsafe {
        services.GetObject(
            &class_bstr,
            Default::default(),
            None,
            Some(&mut class_obj),
            None,
        )
    }
    .map_err(|e| map_hr(e.code(), class_name))?;
    let class_obj = class_obj.ok_or_else(|| WmiError::NotFound(class_name.to_string()))?;

    let method_w = to_wide(method_name);
    let mut in_sig: Option<IWbemClassObject> = None;
    unsafe { class_obj.GetMethod(PCWSTR(method_w.as_ptr()), 0, &mut in_sig, std::ptr::null_mut()) }
        .map_err(|e| map_hr(e.code(), method_name))?;

    let in_inst = if !params.is_empty() {
        let sig = in_sig.ok_or_else(|| WmiError::Com(format!("{method_name}: missing in_sig")))?;
        let inst = unsafe { sig.SpawnInstance(0) }
            .map_err(|e| map_hr(e.code(), "SpawnInstance"))?;
        for (name, val) in params {
            set_variant_prop(&inst, name, val)?;
        }
        Some(inst)
    } else {
        None
    };

    let inst_bstr = BSTR::from(inst_path);
    let method_bstr = BSTR::from(method_name);
    let mut out_obj: Option<IWbemClassObject> = None;
    unsafe {
        services.ExecMethod(
            &inst_bstr,
            &method_bstr,
            Default::default(),
            None,
            in_inst.as_ref(),
            Some(&mut out_obj),
            None,
        )
    }
    .map_err(|e| map_hr(e.code(), method_name))?;

    let mut output = WmiOutput::default();
    if let Some(out) = out_obj {
        for &field in out_fields {
            if let Some(v) = get_variant_prop(&out, field) {
                output.values.insert(field.to_string(), v);
            }
        }
    }
    Ok(output)
}

fn set_variant_prop(obj: &IWbemClassObject, name: &str, param: &WmiParam) -> Result<(), WmiError> {
    let name_w = to_wide(name);
    let var = match param {
        WmiParam::U8(v) => VARIANT::from(*v),
        WmiParam::U16(v) => VARIANT::from(*v as i32),
        WmiParam::U32(v) => VARIANT::from(*v as i32),
        WmiParam::I32(v) => VARIANT::from(*v),
        WmiParam::Bool(v) => VARIANT::from(*v),
        WmiParam::Str(s) => VARIANT::from(s.as_str()),
        WmiParam::U8Array(bytes) => unsafe {
            let sa = SafeArrayCreateVector(VT_UI1, 0, bytes.len() as u32);
            if sa.is_null() {
                return Err(WmiError::Com("SafeArrayCreateVector failed".into()));
            }
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            if SafeArrayAccessData(sa, &mut ptr).is_ok() && !ptr.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
                let _ = SafeArrayUnaccessData(sa);
            } else {
                let _ = SafeArrayDestroy(sa);
                return Err(WmiError::Com("SafeArrayAccessData failed".into()));
            }
            #[repr(C)]
            struct RawVarArray {
                vt: u16,
                r1: u16,
                r2: u16,
                r3: u16,
                parray: *mut windows::Win32::System::Com::SAFEARRAY,
                _pad: usize,
            }
            const _: () = assert!(std::mem::size_of::<RawVarArray>() == std::mem::size_of::<VARIANT>());
            let raw = RawVarArray {
                vt: (VT_ARRAY | VT_UI1).0,
                r1: 0,
                r2: 0,
                r3: 0,
                parray: sa,
                _pad: 0,
            };
            std::mem::transmute::<RawVarArray, VARIANT>(raw)
        },
    };
    unsafe { obj.Put(PCWSTR(name_w.as_ptr()), 0, &var, 0) }.map_err(|e| map_hr(e.code(), name))
}

fn get_variant_prop(obj: &IWbemClassObject, name: &str) -> Option<WmiValue> {
    let name_w = to_wide(name);
    let mut var = VARIANT::default();
    if unsafe { obj.Get(PCWSTR(name_w.as_ptr()), 0, &mut var, None, None) }.is_err() {
        return None;
    }
    unsafe {
        let raw = &var.Anonymous.Anonymous;
        if raw.vt == VT_UI1 {
            Some(WmiValue::UInt(raw.Anonymous.bVal as u64))
        } else if raw.vt == VT_I4 {
            Some(WmiValue::Int(raw.Anonymous.lVal as i64))
        } else if raw.vt == VT_UI4 {
            Some(WmiValue::UInt(raw.Anonymous.ulVal as u64))
        } else if raw.vt == VT_UI8 {
            Some(WmiValue::UInt(raw.Anonymous.ullVal))
        } else if raw.vt == VT_BOOL {
            Some(WmiValue::Bool(raw.Anonymous.boolVal.as_bool()))
        } else if raw.vt == VT_BSTR {
            Some(WmiValue::Str(raw.Anonymous.bstrVal.to_string()))
        } else if raw.vt == (VT_ARRAY | VT_UI1) && !raw.Anonymous.parray.is_null() {
            let sa = raw.Anonymous.parray.cast::<windows::Win32::System::Com::SAFEARRAY>();
            let lb = SafeArrayGetLBound(sa, 1).unwrap_or(0);
            let ub = SafeArrayGetUBound(sa, 1).unwrap_or(-1);
            if ub >= lb {
                let len = (ub - lb + 1) as usize;
                let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                if SafeArrayAccessData(sa, &mut ptr).is_ok() && !ptr.is_null() {
                    let slice = std::slice::from_raw_parts(ptr as *const u8, len);
                    let vec = slice.to_vec();
                    let _ = SafeArrayUnaccessData(sa);
                    Some(WmiValue::Bytes(vec))
                } else {
                    None
                }
            } else {
                Some(WmiValue::Bytes(Vec::new()))
            }
        } else {
            None
        }
    }
}

fn variant_to_string(var: &VARIANT) -> Option<String> {
    unsafe {
        let raw = &var.Anonymous.Anonymous;
        if raw.vt == VT_BSTR {
            Some(raw.Anonymous.bstrVal.to_string())
        } else {
            None
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
