//! Lock-free SPSC audio ring buffer + dynamic `opus.dll` loader (48 kHz mono 10 ms + PLC).

use super::protocol::{OPUS_CHANNELS, OPUS_FRAME_SAMPLES, OPUS_SAMPLE_RATE};
use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

/// Power-of-2 lock-free single-producer single-consumer f32 ring buffer.
pub struct SpscRing<const N: usize> {
    buf: UnsafeCell<[f32; N]>,
    head: AtomicUsize,
    tail: AtomicUsize,
}

unsafe impl<const N: usize> Send for SpscRing<N> {}
unsafe impl<const N: usize> Sync for SpscRing<N> {}

impl<const N: usize> SpscRing<N> {
    pub fn new() -> Self {
        assert!(N.is_power_of_two() && N > 1);
        Self {
            buf: UnsafeCell::new([0.0f32; N]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Acquire);
        h.wrapping_sub(t)
    }

    #[inline]
    pub fn clear(&self) {
        let h = self.head.load(Ordering::Acquire);
        self.tail.store(h, Ordering::Release);
    }

    pub fn push_slice(&self, data: &[f32]) -> usize {
        let h = self.head.load(Ordering::Relaxed);
        let t = self.tail.load(Ordering::Acquire);
        let avail = (N - 1).saturating_sub(h.wrapping_sub(t));
        let n = data.len().min(avail);
        if n == 0 {
            return 0;
        }
        let mask = N - 1;
        let buf = unsafe { &mut *self.buf.get() };
        for (i, &s) in data[..n].iter().enumerate() {
            buf[(h.wrapping_add(i)) & mask] = s;
        }
        self.head.store(h.wrapping_add(n), Ordering::Release);
        n
    }

    pub fn pop_one(&self) -> Option<f32> {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        if t == h {
            return None;
        }
        let mask = N - 1;
        let v = unsafe { (*self.buf.get())[t & mask] };
        self.tail.store(t.wrapping_add(1), Ordering::Release);
        Some(v)
    }
}

type FnOpusDecoderCreate =
    unsafe extern "C" fn(fs: i32, channels: c_int, error: *mut c_int) -> *mut c_void;
type FnOpusDecodeFloat = unsafe extern "C" fn(
    st: *mut c_void,
    data: *const u8,
    len: i32,
    pcm: *mut f32,
    frame_size: c_int,
    decode_fec: c_int,
) -> c_int;
type FnOpusDecoderDestroy = unsafe extern "C" fn(st: *mut c_void);

pub struct OpusDecoderLib {
    hmod: HMODULE,
    dec: *mut c_void,
    decode_float_fn: FnOpusDecodeFloat,
    destroy_fn: FnOpusDecoderDestroy,
    pub loaded_path: String,
}

unsafe impl Send for OpusDecoderLib {}

impl OpusDecoderLib {
    pub fn candidate_paths(user_path: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let trimmed = user_path.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                out.push(dir.join("opus.dll"));
            }
        }
        out.push(PathBuf::from(
            r"C:\Program Files (x86)\Steam\steamapps\common\DSX\Main_v3_Beta\Engine\Tray\opus.dll",
        ));
        out.push(PathBuf::from(
            r"C:\Program Files\Moonlight Game Streaming\opus.dll",
        ));
        out.push(PathBuf::from("opus.dll"));
        out
    }

    pub fn load(user_path: &str) -> Result<Self, String> {
        let mut last_err = String::from("opus.dll not found");
        for path in Self::candidate_paths(user_path) {
            if path.components().count() > 1 && !path.exists() {
                continue;
            }
            match Self::try_load_path(&path) {
                Ok(lib) => return Ok(lib),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    fn try_load_path(path: &Path) -> Result<Self, String> {
        let wide: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let hmod = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
            .map_err(|e| format!("LoadLibraryW({}): {e}", path.display()))?;

        let create_ptr = unsafe { GetProcAddress(hmod, PCSTR(b"opus_decoder_create\0".as_ptr())) };
        let decode_ptr = unsafe { GetProcAddress(hmod, PCSTR(b"opus_decode_float\0".as_ptr())) };
        let destroy_ptr = unsafe { GetProcAddress(hmod, PCSTR(b"opus_decoder_destroy\0".as_ptr())) };

        let (Some(create_p), Some(decode_p), Some(destroy_p)) =
            (create_ptr, decode_ptr, destroy_ptr)
        else {
            unsafe {
                let _ = FreeLibrary(hmod);
            }
            return Err(format!("{} missing standard libopus exports", path.display()));
        };

        let create_fn: FnOpusDecoderCreate = unsafe { std::mem::transmute(create_p) };
        let decode_float_fn: FnOpusDecodeFloat = unsafe { std::mem::transmute(decode_p) };
        let destroy_fn: FnOpusDecoderDestroy = unsafe { std::mem::transmute(destroy_p) };

        let mut err: c_int = 0;
        let dec = unsafe { create_fn(OPUS_SAMPLE_RATE as i32, OPUS_CHANNELS as c_int, &mut err) };
        if dec.is_null() || err != 0 {
            unsafe {
                let _ = FreeLibrary(hmod);
            }
            return Err(format!("opus_decoder_create failed (err={err})"));
        }

        Ok(Self {
            hmod,
            dec,
            decode_float_fn,
            destroy_fn,
            loaded_path: path.display().to_string(),
        })
    }

    pub fn decode_packet(&mut self, pkt: &[u8], out: &mut [f32; OPUS_FRAME_SAMPLES]) -> Result<usize, i32> {
        let rc = unsafe {
            (self.decode_float_fn)(
                self.dec,
                pkt.as_ptr(),
                pkt.len() as i32,
                out.as_mut_ptr(),
                OPUS_FRAME_SAMPLES as c_int,
                0,
            )
        };
        if rc < 0 {
            Err(rc)
        } else {
            Ok(rc as usize)
        }
    }

    pub fn decode_plc(&mut self, out: &mut [f32; OPUS_FRAME_SAMPLES]) -> Result<usize, i32> {
        let rc = unsafe {
            (self.decode_float_fn)(
                self.dec,
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                OPUS_FRAME_SAMPLES as c_int,
                0,
            )
        };
        if rc < 0 {
            Err(rc)
        } else {
            Ok(rc as usize)
        }
    }
}

impl Drop for OpusDecoderLib {
    fn drop(&mut self) {
        if !self.dec.is_null() {
            unsafe {
                (self.destroy_fn)(self.dec);
            }
            self.dec = std::ptr::null_mut();
        }
        if !self.hmod.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.hmod);
            }
        }
    }
}
