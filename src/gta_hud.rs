//! Callable Rust hooks & zero-dependency loopback UDP bridge for the
//! RYUO III **GTA VI HUD** pixel matrix mode.
//!
//! External Rust applications can either depend on `g-helper-x3d` directly
//! (`use g_helper_x3d::gta_hud::GtaHudClient;`) or send JSON patches over UDP
//! to `127.0.0.1:27645`.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_UDP_PORT: u16 = 27645;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GtaHudState {
    pub health: u8,
    pub armor: u8,
    pub stamina: u8,
    pub ammo_clip: u16,
    pub ammo_clip_max: u16,
    pub ammo_reserve: u16,
    pub wanted_level: u8,
    pub wanted_flashing: bool,
    pub reloading: bool,
    pub damage_flash_ms: u64,
}

impl Default for GtaHudState {
    fn default() -> Self {
        Self {
            health: 100,
            armor: 50,
            stamina: 100,
            ammo_clip: 30,
            ammo_clip_max: 30,
            ammo_reserve: 180,
            wanted_level: 0,
            wanted_flashing: true,
            reloading: false,
            damage_flash_ms: 0,
        }
    }
}

impl GtaHudState {
    pub fn clamped(mut self) -> Self {
        self.health = self.health.min(100);
        self.armor = self.armor.min(100);
        self.stamina = self.stamina.min(100);
        self.wanted_level = self.wanted_level.min(5);
        self
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GtaHudPatch {
    pub health: Option<u8>,
    pub armor: Option<u8>,
    pub stamina: Option<u8>,
    pub ammo_clip: Option<u16>,
    pub ammo_clip_max: Option<u16>,
    pub ammo_reserve: Option<u16>,
    pub wanted_level: Option<u8>,
    pub wanted_flashing: Option<bool>,
    pub reloading: Option<bool>,
    pub auto_switch: Option<bool>,
}

struct GtaHudRuntime {
    state: GtaHudState,
    last_damage_at: Option<Instant>,
    packets_received: u64,
    bound_port: Option<u16>,
}

impl Default for GtaHudRuntime {
    fn default() -> Self {
        Self {
            state: GtaHudState::default(),
            last_damage_at: None,
            packets_received: 0,
            bound_port: None,
        }
    }
}

static RUNTIME: OnceLock<Mutex<GtaHudRuntime>> = OnceLock::new();

fn runtime() -> &'static Mutex<GtaHudRuntime> {
    RUNTIME.get_or_init(|| Mutex::new(GtaHudRuntime::default()))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Returns the current live GTA VI HUD state.
pub fn get_state() -> GtaHudState {
    runtime().lock().state
}

/// Replaces the full GTA VI HUD state (auto-triggers a damage rim flash if health drops).
pub fn set_state(next: GtaHudState) {
    let mut rt = runtime().lock();
    let mut next = next.clamped();
    if next.health < rt.state.health {
        rt.last_damage_at = Some(Instant::now());
        next.damage_flash_ms = now_epoch_ms();
    }
    rt.state = next;
}

/// Applies a partial patch without resetting omitted fields.
pub fn apply_patch(patch: GtaHudPatch) {
    let mut rt = runtime().lock();
    let prev_health = rt.state.health;
    if let Some(v) = patch.health {
        rt.state.health = v.min(100);
    }
    if let Some(v) = patch.armor {
        rt.state.armor = v.min(100);
    }
    if let Some(v) = patch.stamina {
        rt.state.stamina = v.min(100);
    }
    if let Some(v) = patch.ammo_clip {
        rt.state.ammo_clip = v;
    }
    if let Some(v) = patch.ammo_clip_max {
        rt.state.ammo_clip_max = v;
    }
    if let Some(v) = patch.ammo_reserve {
        rt.state.ammo_reserve = v;
    }
    if let Some(v) = patch.wanted_level {
        rt.state.wanted_level = v.min(5);
    }
    if let Some(v) = patch.wanted_flashing {
        rt.state.wanted_flashing = v;
    }
    if let Some(v) = patch.reloading {
        rt.state.reloading = v;
    }
    if rt.state.health < prev_health {
        rt.last_damage_at = Some(Instant::now());
        rt.state.damage_flash_ms = now_epoch_ms();
    }
}

/// Mutates the HUD state atomically in-place.
pub fn update(f: impl FnOnce(&mut GtaHudState)) {
    let mut rt = runtime().lock();
    let prev_health = rt.state.health;
    f(&mut rt.state);
    rt.state = rt.state.clamped();
    if rt.state.health < prev_health {
        rt.last_damage_at = Some(Instant::now());
        rt.state.damage_flash_ms = now_epoch_ms();
    }
}

pub fn set_health(pct: u8) {
    update(|s| s.health = pct);
}

pub fn set_armor(pct: u8) {
    update(|s| s.armor = pct);
}

pub fn set_stamina(pct: u8) {
    update(|s| s.stamina = pct);
}

pub fn set_ammo(clip: u16, clip_max: u16, reserve: u16) {
    update(|s| {
        s.ammo_clip = clip;
        s.ammo_clip_max = clip_max;
        s.ammo_reserve = reserve;
    });
}

pub fn set_wanted(stars: u8, flashing: bool) {
    update(|s| {
        s.wanted_level = stars;
        s.wanted_flashing = flashing;
    });
}

pub fn set_reloading(reloading: bool) {
    update(|s| s.reloading = reloading);
}

/// Decaying `[0.0..=1.0]` damage rim flash intensity over 450 ms after a health drop.
pub fn damage_flash_intensity() -> f32 {
    let rt = runtime().lock();
    let Some(at) = rt.last_damage_at else {
        return 0.0;
    };
    let elapsed = at.elapsed().as_secs_f32();
    if elapsed >= 0.45 {
        0.0
    } else {
        1.0 - (elapsed / 0.45)
    }
}

pub fn packet_count() -> u64 {
    runtime().lock().packets_received
}

pub fn listener_bound_port() -> Option<u16> {
    runtime().lock().bound_port
}

/// Spawns a non-blocking loopback (`127.0.0.1:{port}`) UDP JSON listener.
/// Pass `port = 0` to bind an OS-assigned ephemeral port (useful for tests).
/// Returns the bound port if binding succeeded.
pub fn spawn_udp_listener(port: u16, stop: Arc<AtomicBool>) -> Option<u16> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let sock = UdpSocket::bind(addr).ok()?;
    let actual_port = sock.local_addr().map(|a| a.port()).unwrap_or(port);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
    runtime().lock().bound_port = Some(actual_port);

    std::thread::Builder::new()
        .name("gta-hud-udp".into())
        .spawn(move || {
            let mut buf = [0u8; 2048];
            while !stop.load(Ordering::Relaxed) {
                match sock.recv_from(&mut buf) {
                    Ok((n, _src)) => {
                        if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                            if let Ok(patch) = serde_json::from_str::<GtaHudPatch>(text.trim()) {
                                apply_patch(patch);
                                runtime().lock().packets_received += 1;
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
        })
        .ok();

    Some(actual_port)
}

/// Out-of-process Rust client for sending live GTA VI HUD updates to `g-helper-x3d`.
pub struct GtaHudClient {
    socket: UdpSocket,
    target: SocketAddr,
}

impl GtaHudClient {
    pub fn new(target: SocketAddr) -> std::io::Result<Self> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        Ok(Self { socket, target })
    }

    pub fn local_default() -> std::io::Result<Self> {
        Self::new(SocketAddr::from(([127, 0, 0, 1], DEFAULT_UDP_PORT)))
    }

    pub fn send(&self, state: &GtaHudState) -> std::io::Result<()> {
        let json = serde_json::to_vec(state).map_err(std::io::Error::other)?;
        self.socket.send_to(&json, self.target)?;
        Ok(())
    }

    pub fn send_patch(&self, patch: &GtaHudPatch) -> std::io::Result<()> {
        let json = serde_json::to_vec(patch).map_err(std::io::Error::other)?;
        self.socket.send_to(&json, self.target)?;
        Ok(())
    }

    pub fn set_health(&self, pct: u8) -> std::io::Result<()> {
        self.send_patch(&GtaHudPatch {
            health: Some(pct),
            ..Default::default()
        })
    }

    pub fn set_armor(&self, pct: u8) -> std::io::Result<()> {
        self.send_patch(&GtaHudPatch {
            armor: Some(pct),
            ..Default::default()
        })
    }

    pub fn set_stamina(&self, pct: u8) -> std::io::Result<()> {
        self.send_patch(&GtaHudPatch {
            stamina: Some(pct),
            ..Default::default()
        })
    }

    pub fn set_ammo(&self, clip: u16, clip_max: u16, reserve: u16) -> std::io::Result<()> {
        self.send_patch(&GtaHudPatch {
            ammo_clip: Some(clip),
            ammo_clip_max: Some(clip_max),
            ammo_reserve: Some(reserve),
            ..Default::default()
        })
    }

    pub fn set_wanted(&self, stars: u8, flashing: bool) -> std::io::Result<()> {
        self.send_patch(&GtaHudPatch {
            wanted_level: Some(stars),
            wanted_flashing: Some(flashing),
            ..Default::default()
        })
    }

    pub fn set_reloading(&self, reloading: bool) -> std::io::Result<()> {
        self.send_patch(&GtaHudPatch {
            reloading: Some(reloading),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gta_hud_patch_clamps_and_preserves_untouched_fields() {
        set_state(GtaHudState {
            health: 95,
            armor: 80,
            stamina: 60,
            ammo_clip: 24,
            ammo_clip_max: 30,
            ammo_reserve: 120,
            wanted_level: 2,
            wanted_flashing: true,
            reloading: false,
            damage_flash_ms: 0,
        });

        let patch: GtaHudPatch =
            serde_json::from_str(r#"{"health": 250, "wanted_level": 9}"#).unwrap();
        apply_patch(patch);

        let s = get_state();
        assert_eq!(s.health, 100);
        assert_eq!(s.wanted_level, 5);
        assert_eq!(s.armor, 80);
        assert_eq!(s.stamina, 60);
        assert_eq!(s.ammo_clip, 24);
    }

    #[test]
    fn gta_hud_client_udp_roundtrip_updates_state() {
        let stop = Arc::new(AtomicBool::new(false));
        let port = spawn_udp_listener(0, Arc::clone(&stop)).expect("bind loopback UDP");
        let before_pkts = packet_count();

        let client =
            GtaHudClient::new(SocketAddr::from(([127, 0, 0, 1], port))).expect("client");
        client.set_health(42).unwrap();
        client.set_wanted(4, true).unwrap();
        client.set_ammo(12, 30, 90).unwrap();

        for _ in 0..40 {
            if packet_count() >= before_pkts + 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        stop.store(true, Ordering::Relaxed);

        let s = get_state();
        assert!(packet_count() >= before_pkts + 3);
        assert_eq!(s.health, 42);
        assert_eq!(s.wanted_level, 4);
        assert_eq!(s.ammo_clip, 12);
        assert_eq!(s.ammo_reserve, 90);
    }
}
