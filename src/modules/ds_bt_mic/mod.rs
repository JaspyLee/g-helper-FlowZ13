//! DualSense Bluetooth Microphone Bridge module (Path A: Win32 HID + Opus + WASAPI).

pub mod drift;
pub mod hid;
pub mod opus;
pub mod protocol;
pub mod wasapi;

use crate::config::DsBtMicConfig;
use hid::{enumerate_bt_dualsense, register_hidhide_exe, run_hid_mic_loop, HidMicTelemetry};
use opus::{OpusDecoderLib, SpscRing};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wasapi::{list_render_devices, run_wasapi_render_loop, AudioOutputDevice, WasapiTelemetry};

#[derive(Debug, Clone, Default)]
pub struct DsBtMicStatus {
    pub running: bool,
    pub connected: bool,
    pub device_name: String,
    #[allow(dead_code)]
    pub pid: u16,
    pub mic_muted: bool,
    pub headset_mic: bool,
    pub headphones: bool,
    pub opus_loaded: bool,
    pub opus_path: Option<String>,
    pub output_device: String,
    pub packets_per_sec: u32,
    pub plc_frames: u64,
    pub ring_ms: f32,
    pub resample_ratio: f32,
    pub rms_level: f32,
    pub dsx_preempted: bool,
    pub last_error: Option<String>,
}

pub struct DsBtMicManager {
    cfg: Arc<Mutex<DsBtMicConfig>>,
    stop: Arc<AtomicBool>,
    workers: Mutex<Option<(JoinHandle<()>, JoinHandle<()>)>>,
    hid_tm: Arc<Mutex<HidMicTelemetry>>,
    wasapi_tm: Arc<Mutex<WasapiTelemetry>>,
    opus_path: Arc<Mutex<Option<String>>>,
    devices_cache: Mutex<Vec<AudioOutputDevice>>,
}

impl DsBtMicManager {
    pub fn new(initial: DsBtMicConfig) -> Self {
        let devices = list_render_devices();
        let opus_path = OpusDecoderLib::load(&initial.opus_dll_path)
            .ok()
            .map(|l| l.loaded_path.clone());

        Self {
            cfg: Arc::new(Mutex::new(initial)),
            stop: Arc::new(AtomicBool::new(false)),
            workers: Mutex::new(None),
            hid_tm: Arc::new(Mutex::new(HidMicTelemetry::default())),
            wasapi_tm: Arc::new(Mutex::new(WasapiTelemetry {
                output_name: String::new(),
                resample_ratio: 1.0,
                ring_ms: 0.0,
                last_error: None,
            })),
            opus_path: Arc::new(Mutex::new(opus_path)),
            devices_cache: Mutex::new(devices),
        }
    }

    pub fn devices(&self) -> Vec<AudioOutputDevice> {
        self.devices_cache.lock().clone()
    }

    pub fn refresh_devices(&self) -> Vec<AudioOutputDevice> {
        let devs = list_render_devices();
        *self.devices_cache.lock() = devs.clone();
        devs
    }

    pub fn update_config(&self, next: DsBtMicConfig) {
        let restart_needed = {
            let cur = self.cfg.lock();
            cur.output_device_id != next.output_device_id || cur.opus_dll_path != next.opus_dll_path
        };
        *self.cfg.lock() = next.clone();
        if next.enabled {
            if !self.is_running() || restart_needed {
                self.restart();
            }
        } else if self.is_running() {
            self.stop();
        }
    }

    pub fn is_running(&self) -> bool {
        self.workers.lock().is_some()
    }

    pub fn start(&self) {
        let mut guard = self.workers.lock();
        if guard.is_some() {
            return;
        }
        self.stop.store(false, Ordering::SeqCst);
        let ring: Arc<SpscRing<16384>> = Arc::new(SpscRing::new());

        let cfg_h = Arc::clone(&self.cfg);
        let ring_h = Arc::clone(&ring);
        let stop_h = Arc::clone(&self.stop);
        let tm_h = Arc::clone(&self.hid_tm);
        let opus_h = Arc::clone(&self.opus_path);
        let h_thread = std::thread::Builder::new()
            .name("ds-bt-mic-hid".into())
            .spawn(move || run_hid_mic_loop(cfg_h, ring_h, stop_h, tm_h, opus_h))
            .expect("spawn ds-bt-mic-hid");

        let out_id = self.cfg.lock().output_device_id.clone();
        let ring_w = Arc::clone(&ring);
        let stop_w = Arc::clone(&self.stop);
        let tm_w = Arc::clone(&self.wasapi_tm);
        let w_thread = std::thread::Builder::new()
            .name("ds-bt-mic-wasapi".into())
            .spawn(move || run_wasapi_render_loop(out_id, ring_w, stop_w, tm_w))
            .expect("spawn ds-bt-mic-wasapi");

        *guard = Some((h_thread, w_thread));
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some((h_t, w_t)) = self.workers.lock().take() {
            let _ = h_t.join();
            let _ = w_t.join();
        }
        let mut htm = self.hid_tm.lock();
        htm.connected = false;
        htm.packets_per_sec = 0;
        htm.rms_level = 0.0;
        htm.dsx_preempted = false;
    }

    pub fn restart(&self) {
        self.stop();
        self.start();
    }

    pub fn status(&self) -> DsBtMicStatus {
        let running = self.is_running();
        let h = self.hid_tm.lock().clone();
        let w = self.wasapi_tm.lock();
        let opus = self.opus_path.lock().clone();
        DsBtMicStatus {
            running,
            connected: h.connected,
            device_name: h.device_name,
            pid: h.pid,
            mic_muted: h.mic_muted,
            headset_mic: h.headset_mic,
            headphones: h.headphones,
            opus_loaded: opus.is_some(),
            opus_path: opus,
            output_device: w.output_name.clone(),
            packets_per_sec: h.packets_per_sec,
            plc_frames: h.plc_frames,
            ring_ms: w.ring_ms,
            resample_ratio: w.resample_ratio,
            rms_level: h.rms_level,
            dsx_preempted: h.dsx_preempted,
            last_error: h.last_error.or_else(|| w.last_error.clone()),
        }
    }

    pub fn register_hidhide(&self) -> Result<String, String> {
        register_hidhide_exe()
    }
}

impl Drop for DsBtMicManager {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs a short live 3-second probe against the BT DualSense HID endpoint to verify
/// `0x31` mic packets and DSX coexistence.
pub fn probe_bt_mic(cfg: &DsBtMicConfig) -> String {
    let devs = enumerate_bt_dualsense();
    if devs.is_empty() {
        return "No Bluetooth DualSense (054C:0CE6/0DF2, InputLen=78) detected.".into();
    }
    let mgr = DsBtMicManager::new(DsBtMicConfig {
        enabled: true,
        ..cfg.clone()
    });
    mgr.start();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(120));
    }
    let st = mgr.status();
    mgr.stop();
    format!(
        "{} | Opus={} | {} Hz | muted={} headset={} | DSX_preempted={} | err={:?}",
        if st.device_name.is_empty() {
            "DualSense BT"
        } else {
            &st.device_name
        },
        st.opus_loaded,
        st.packets_per_sec,
        st.mic_muted,
        st.headset_mic,
        st.dsx_preempted,
        st.last_error
    )
}
