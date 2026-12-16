//! Native Windows WinHTTP TLS/Plaintext WebSocket client for LG webOS SSAP
//! (`wss://<TV_IP>:3001` with `ws://<TV_IP>:3000` fallback) to pair with an LG C1
//! and switch directly to HDMI 1–4 (`ssap://tv/switchInput`) over LAN without a CEC adapter.

use serde_json::{json, Value};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WinHttpWebSocketClose,
    WinHttpWebSocketCompleteUpgrade, WinHttpWebSocketReceive, WinHttpWebSocketSend,
    SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID,
    SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE, SECURITY_FLAG_IGNORE_UNKNOWN_CA,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
    WINHTTP_WEB_SOCKET_BUFFER_TYPE, WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS, WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
};

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct WebSocketConn {
    _session: WinHttpHandle,
    _connect: WinHttpHandle,
    ws: WinHttpHandle,
}

impl WebSocketConn {
    fn connect(host: &str, port: u16, tls: bool, recv_timeout_ms: i32) -> Result<Self, String> {
        let session_raw = unsafe {
            WinHttpOpen(
                w!("GHelper-Z13/1.0"),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if session_raw.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let session = WinHttpHandle(session_raw);

        unsafe {
            let _ = WinHttpSetTimeouts(session.0, 2500, 2500, 2500, recv_timeout_ms);
        }

        let host_w = to_wide(host);
        let conn_raw = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0) };
        if conn_raw.is_null() {
            return Err(format!("WinHttpConnect({host}:{port}) failed"));
        }
        let connect = WinHttpHandle(conn_raw);

        let req_flags = if tls {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req_raw = unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                w!("/"),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                req_flags,
            )
        };
        if req_raw.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        let req = WinHttpHandle(req_raw);

        // Request RFC 6455 WebSocket upgrade
        unsafe {
            WinHttpSetOption(Some(req.0), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)
                .map_err(|e| format!("WinHttpSetOption(UPGRADE) failed: {e}"))?;
        }

        // LG C1 uses a self-signed certificate on port 3001 — ignore cert validation errors
        if tls {
            let sec_flags: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE
                | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID;
            let bytes = sec_flags.to_ne_bytes();
            unsafe {
                WinHttpSetOption(Some(req.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(&bytes))
                    .map_err(|e| format!("WinHttpSetOption(SECURITY_FLAGS) failed: {e}"))?;
            }
        }

        unsafe {
            WinHttpSendRequest(req.0, None, None, 0, 0, 0)
                .map_err(|e| format!("Connect to {host}:{port} failed: {e}"))?;
            WinHttpReceiveResponse(req.0, std::ptr::null_mut())
                .map_err(|e| format!("Handshake with {host}:{port} failed: {e}"))?;
        }

        let ws_raw = unsafe { WinHttpWebSocketCompleteUpgrade(req.0, Some(0)) };
        if ws_raw.is_null() {
            return Err(format!("WebSocket upgrade rejected on {host}:{port}"));
        }
        drop(req);

        Ok(Self {
            _session: session,
            _connect: connect,
            ws: WinHttpHandle(ws_raw),
        })
    }

    fn connect_webos(host: &str, recv_timeout_ms: i32) -> Result<(Self, u16), String> {
        // Modern LG C1 firmware uses WSS on port 3001; fall back to WS on port 3000
        match Self::connect(host, 3001, true, recv_timeout_ms) {
            Ok(c) => Ok((c, 3001)),
            Err(err_tls) => match Self::connect(host, 3000, false, recv_timeout_ms) {
                Ok(c) => Ok((c, 3000)),
                Err(err_plain) => Err(format!("3001: {err_tls} | 3000: {err_plain}")),
            },
        }
    }

    fn send_json(&self, val: &Value) -> Result<(), String> {
        let text = serde_json::to_string(val).map_err(|e| e.to_string())?;
        let bytes = text.as_bytes();
        let err = unsafe {
            WinHttpWebSocketSend(
                self.ws.0,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(bytes),
            )
        };
        if err == 0 {
            Ok(())
        } else {
            Err(format!("WinHttpWebSocketSend error {err}"))
        }
    }

    fn recv_json(&self) -> Result<Value, String> {
        let mut accum = Vec::with_capacity(1024);
        let mut chunk = [0u8; 4096];

        loop {
            let mut read = 0u32;
            let mut buf_type = WINHTTP_WEB_SOCKET_BUFFER_TYPE::default();
            let err = unsafe {
                WinHttpWebSocketReceive(
                    self.ws.0,
                    chunk.as_mut_ptr().cast(),
                    chunk.len() as u32,
                    &mut read,
                    &mut buf_type,
                )
            };
            if err != 0 {
                return Err(format!("WinHttpWebSocketReceive error {err}"));
            }
            if buf_type == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                return Err("TV closed WebSocket connection".into());
            }
            accum.extend_from_slice(&chunk[..read as usize]);
            if buf_type == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE {
                break;
            }
            if buf_type != WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE {
                break;
            }
            if accum.len() > 256 * 1024 {
                return Err("WebSocket message too large".into());
            }
        }

        serde_json::from_slice(&accum).map_err(|e| format!("Invalid JSON from TV: {e}"))
    }

    fn close(self) {
        unsafe {
            let _ = WinHttpWebSocketClose(
                self.ws.0,
                WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16,
                None,
                0,
            );
        }
    }
}

pub fn build_register_payload(client_key: Option<&str>) -> Value {
    let perms = json!([
        "LAUNCH",
        "LAUNCH_WEBAPP",
        "APP_TO_APP",
        "CLOSE",
        "TEST_OPEN",
        "TEST_PROTECTED",
        "CONTROL_AUDIO",
        "CONTROL_DISPLAY",
        "CONTROL_INPUT_JOYSTICK",
        "CONTROL_INPUT_MEDIA_RECORDING",
        "CONTROL_INPUT_MEDIA_PLAYBACK",
        "CONTROL_INPUT_TV",
        "CONTROL_POWER",
        "READ_APP_STATUS",
        "READ_CURRENT_CHANNEL",
        "READ_INPUT_DEVICE_LIST",
        "READ_NETWORK_STATE",
        "READ_RUNNING_APPS",
        "READ_TV_CHANNEL_LIST",
        "WRITE_NOTIFICATION_TOAST",
        "READ_POWER_STATE",
        "READ_SETTINGS",
        "CONTROL_TV_SCREEN",
        "CONTROL_TV_STANDBY",
        "CONTROL_TV_POWER",
        "CONTROL_WOL"
    ]);

    let mut payload = json!({
        "forcePairing": false,
        "pairingType": "PROMPT",
        "manifest": {
            "manifestVersion": 1,
            "appVersion": "1.1",
            "signed": {
                "appId": "com.ghelper.z13",
                "vendorId": "com.ghelper",
                "localizedAppNames": {
                    "": "G-Helper Z13"
                },
                "permissions": perms
            },
            "permissions": perms
        }
    });

    if let Some(key) = client_key.map(str::trim).filter(|k| !k.is_empty()) {
        payload["client-key"] = Value::String(key.to_string());
    }

    json!({
        "type": "register",
        "id": "register_0",
        "payload": payload
    })
}

pub fn build_switch_input_payload(hdmi_port: u8) -> Value {
    let port = hdmi_port.clamp(1, 4);
    json!({
        "id": "switch_hdmi",
        "type": "request",
        "uri": "ssap://tv/switchInput",
        "payload": {
            "inputId": format!("HDMI_{port}")
        }
    })
}

pub fn build_launch_hdmi_payload(hdmi_port: u8) -> Value {
    let port = hdmi_port.clamp(1, 4);
    json!({
        "id": "launch_hdmi",
        "type": "request",
        "uri": "ssap://system.launcher/launch",
        "payload": {
            "id": format!("com.webos.app.hdmi{port}")
        }
    })
}

/// Interactive first-time pairing with the LG C1.
/// Triggers the on-screen "Allow G-Helper Z13" prompt on the TV and returns the issued `client-key`.
pub fn pair_tv(tv_ip: &str) -> Result<String, String> {
    let ip = tv_ip.trim();
    if ip.is_empty() {
        return Err("Enter the LG C1 IP address first (or click Auto-Find IP)".into());
    }

    crate::log_info!("webOS: initiating pairing with {ip} (accept prompt on TV)...");
    let (conn, port) = WebSocketConn::connect_webos(ip, 30_000)?;
    crate::log_info!("webOS: connected on {ip}:{port}, sending register prompt");

    conn.send_json(&build_register_payload(None))?;

    // Expect a "response" with pairingType=PROMPT first, then "registered" with client-key
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let msg = conn.recv_json()?;
        let msg_type = msg.get("type").and_then(Value::as_str).unwrap_or("");
        match msg_type {
            "registered" => {
                let key = msg
                    .pointer("/payload/client-key")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| "TV registered but returned no client-key".to_string())?;
                conn.close();
                crate::log_info!("webOS: paired with {ip} (client-key saved)");
                return Ok(key);
            }
            "error" => {
                let err_txt = msg
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Pairing rejected on TV");
                conn.close();
                return Err(err_txt.to_string());
            }
            _ => {
                // Usually the initial PROMPT acknowledgement; keep waiting for user to accept on TV
            }
        }
    }

    conn.close();
    Err("Pairing timed out (30s) — click 'Yes' on the LG C1 screen".into())
}

/// Connects to the LG C1 using the saved `client_key` and switches it to `HDMI_<port>`.
/// When `wait_for_boot` is true, retries for up to 12 seconds so a freshly WoL-woken TV has
/// time to bring up its webOS WebSocket server on port 3001.
pub fn switch_to_hdmi(
    tv_ip: &str,
    client_key: &str,
    hdmi_port: u8,
    wait_for_boot: bool,
) -> Result<String, String> {
    let ip = tv_ip.trim();
    if ip.is_empty() {
        return Err("LG C1 IP address not set".into());
    }
    if client_key.trim().is_empty() {
        return Err("LG C1 not paired yet — click 'Pair LG C1' in Extra tab".into());
    }
    let port_num = hdmi_port.clamp(1, 4);

    let deadline = Instant::now()
        + Duration::from_secs(if wait_for_boot { 12 } else { 3 });

    let (conn, ws_port) = loop {
        match WebSocketConn::connect_webos(ip, 4000) {
            Ok(pair) => break pair,
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(format!("LG C1 webOS unreachable at {ip}: {e}"));
                }
                std::thread::sleep(Duration::from_millis(800));
            }
        }
    };

    // Authenticate silently using saved client-key
    conn.send_json(&build_register_payload(Some(client_key)))?;
    let mut authed = false;
    for _ in 0..4 {
        let msg = conn.recv_json()?;
        match msg.get("type").and_then(Value::as_str).unwrap_or("") {
            "registered" => {
                authed = true;
                break;
            }
            "error" => {
                let e = msg
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Auth error")
                    .to_string();
                conn.close();
                return Err(format!("webOS auth failed: {e}"));
            }
            _ => {}
        }
    }
    if !authed {
        conn.close();
        return Err("webOS client-key rejected — click 'Pair LG C1' again".into());
    }

    // 1. Primary: ssap://tv/switchInput -> HDMI_4
    conn.send_json(&build_switch_input_payload(port_num))?;
    let resp = conn.recv_json()?;
    let ok = resp
        .pointer("/payload/returnValue")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if ok {
        conn.close();
        crate::log_info!("webOS ({ip}:{ws_port}): switched to HDMI_{port_num}");
        return Ok(format!("webOS -> HDMI {port_num}"));
    }

    // 2. Fallback: ssap://system.launcher/launch -> com.webos.app.hdmi4
    conn.send_json(&build_launch_hdmi_payload(port_num))?;
    let resp2 = conn.recv_json()?;
    let ok2 = resp2
        .pointer("/payload/returnValue")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    conn.close();

    if ok2 {
        crate::log_info!("webOS ({ip}:{ws_port}): launched com.webos.app.hdmi{port_num}");
        Ok(format!("webOS -> HDMI {port_num}"))
    } else {
        Err(format!("webOS switch to HDMI_{port_num} returned false"))
    }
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
    fn switch_input_payload_hdmi4() {
        let p = build_switch_input_payload(4);
        assert_eq!(p["uri"], "ssap://tv/switchInput");
        assert_eq!(p["payload"]["inputId"], "HDMI_4");
    }

    #[test]
    fn register_payload_includes_client_key_only_when_present() {
        let no_key = build_register_payload(None);
        assert!(no_key["payload"].get("client-key").is_none());

        let with_key = build_register_payload(Some("abc123"));
        assert_eq!(with_key["payload"]["client-key"], "abc123");
    }
}
