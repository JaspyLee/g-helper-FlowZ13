//! Procedural refractive wallpapers, custom backdrop loader, and low-latency
//! GDI DIBSection desktop capturer for Liquid Glass optical lensing.

use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC,
    SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, COLORONCOLOR,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

pub struct BackdropPreset {
    pub name: &'static str,
    pub dark: bool,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    RogAurora,
    Obsidian,
    Glacier,
    Ember,
}

pub const BACKDROPS: &[BackdropPreset] = &[
    BackdropPreset {
        name: "ROG Aurora",
        dark: true,
        kind: Kind::RogAurora,
    },
    BackdropPreset {
        name: "Obsidian",
        dark: true,
        kind: Kind::Obsidian,
    },
    BackdropPreset {
        name: "Glacier",
        dark: false,
        kind: Kind::Glacier,
    },
    BackdropPreset {
        name: "Ember",
        dark: false,
        kind: Kind::Ember,
    },
];

type V3 = [f32; 3];

fn mix(a: V3, b: V3, t: f32) -> V3 {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn hex(v: u32) -> V3 {
    [
        ((v >> 16) & 255) as f32 / 255.0,
        ((v >> 8) & 255) as f32 / 255.0,
        (v & 255) as f32 / 255.0,
    ]
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ramp(stops: &[V3], t: f32) -> V3 {
    let t = t.clamp(0.0, 0.9999) * (stops.len() - 1) as f32;
    let i = t as usize;
    mix(stops[i], stops[i + 1], smooth(0.0, 1.0, t.fract()))
}

fn shade(kind: Kind, x: f32, y: f32) -> V3 {
    match kind {
        Kind::RogAurora => {
            let mut c = ramp(
                &[hex(0x060812), hex(0x0B1124), hex(0x140B1C), hex(0x070912)],
                y,
            );
            let colors = [
                hex(0xEB263C), // ROG Crimson
                hex(0x38BDF8), // Cyber Cyan
                hex(0x7C3AED), // Deep Violet
                hex(0xF43F5E), // Rose
            ];
            for (i, col) in colors.iter().enumerate() {
                let f = i as f32;
                let wave = 0.28
                    + f * 0.11
                    + 0.11 * (x * (1.7 + f * 0.55) + f * 1.9).sin()
                    + 0.045 * (x * 5.2 + f * 0.8).cos();
                let d = y - wave;
                let glow = if d > 0.0 {
                    (-d * 5.4).exp()
                } else {
                    (d * 22.0).exp()
                };
                let streak = 0.72 + 0.28 * ((x * 34.0 + f * 6.0).sin() * (x * 15.0).cos());
                c = mix(c, *col, glow * streak * 0.50);
            }
            let (gx, gy) = (x * 44.0, y * 44.0);
            let (sx, sy) = (gx.floor(), gy.floor());
            let h = |k: f32| ((sx * 127.1 + sy * 311.7 + k).sin() * 43758.547).fract().abs();
            if h(0.0) > 0.78 && y < 0.70 {
                let (ox, oy) = (0.2 + 0.6 * h(1.0), 0.2 + 0.6 * h(2.0));
                let d = ((gx - sx - ox).powi(2) + (gy - sy - oy).powi(2)).sqrt();
                let r = 0.03 + 0.04 * h(3.0);
                c = mix(c, [1.0; 3], smooth(r, r * 0.25, d) * (0.25 + 0.5 * h(4.0)));
            }
            c
        }
        Kind::Obsidian => {
            let mut c = ramp(&[hex(0x141720), hex(0x0D0F16), hex(0x090A0F)], y);
            for i in 0..6 {
                let f = i as f32;
                let path = -0.05
                    + f * 0.20
                    + 0.15 * (x * (2.0 + 0.3 * f) + f * 1.6).sin()
                    + 0.04 * (x * 5.3 + f * 2.1).cos();
                let w = 0.055 + 0.015 * (x * 3.1 + f).sin();
                let d = (y - path) / w;
                if d.abs() < 1.0 {
                    let s = (1.0 - d * d).sqrt();
                    let hl = (1.0 - ((d + 0.44) / 0.16).powi(2)).max(0.0) * 0.65
                        + (1.0 - ((d - 0.60) / 0.11).powi(2)).max(0.0) * 0.28;
                    let rim_col = if i % 2 == 0 {
                        hex(0xEB263C)
                    } else {
                        hex(0x38BDF8)
                    };
                    let body = mix(hex(0x090B10), hex(0x232836), s * 0.65);
                    let sheen = mix(body, rim_col, hl * 0.45);
                    c = mix(
                        c,
                        mix(sheen, [0.92; 3], hl * 0.35),
                        smooth(1.0, 0.95, d.abs()),
                    );
                } else if d > 1.0 && d < 2.2 {
                    c = mix(c, [0.0; 3], (2.2 - d) / 1.2 * 0.28);
                }
            }
            c
        }
        Kind::Glacier => {
            let mut c = ramp(
                &[hex(0xEEF4FB), hex(0xDCEAF9), hex(0xD7E6F7), hex(0xE8EFFA)],
                (x * 0.45 + y * 0.85) * 0.72,
            );
            let ribbons = [
                (0.28, 0.09, hex(0x38BDF8), 0.34),
                (0.54, 0.11, hex(0x6366F1), 0.22),
                (0.78, 0.08, hex(0xEB263C), 0.16),
            ];
            for (i, &(base_y, amp, col, strength)) in ribbons.iter().enumerate() {
                let f = i as f32;
                let wave = base_y + amp * (x * (2.2 + f * 0.5) + f * 1.7).sin();
                let dist = (y - wave).abs();
                let band = (-dist * 8.5).exp();
                c = mix(c, col, band * strength);
            }
            c
        }
        Kind::Ember => {
            let sky = ramp(
                &[hex(0x9BC7F0), hex(0xCFE2F5), hex(0xF9DEC2), hex(0xF5AE79)],
                y * 1.4,
            );
            let mut c = sky;
            let pal = [
                (hex(0xEA7E56), hex(0xC94E3E)),
                (hex(0xD85A43), hex(0x9E3339)),
                (hex(0xB43D40), hex(0x6B273F)),
                (hex(0x782845), hex(0x38193B)),
            ];
            for (i, (a, b)) in pal.iter().enumerate() {
                let f = i as f32;
                let h = 0.46
                    + f * 0.135
                    + 0.055 * (x * (2.0 + f * 0.55) + f * 1.8).sin()
                    + 0.020 * (x * (5.0 - f * 0.4) + f * 0.8).cos();
                if y > h {
                    let d = ((y - h) * 3.2).clamp(0.0, 1.0);
                    let ridge = smooth(0.012, 0.0, y - h);
                    let mut k = mix(*a, *b, d);
                    c = mix(k, hex(0xFFD5A6), ridge * 0.45);
                    let _ = &mut k;
                }
            }
            c
        }
    }
}

impl BackdropPreset {
    pub fn render(&self, w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![255u8; (w * h * 4) as usize];
        let n = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(h as usize)
            .max(1);
        let rows = (h as usize).div_ceil(n);
        let kind = self.kind;
        std::thread::scope(|s| {
            for (i, chunk) in out.chunks_mut(rows * w as usize * 4).enumerate() {
                s.spawn(move || {
                    for (j, px) in chunk.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (x, y) = (j as u32 % w, (i * rows) as u32 + j as u32 / w);
                        let c = shade(kind, x as f32 / h.max(1) as f32, y as f32 / h.max(1) as f32);
                        for k in 0..3 {
                            px[k] = (c[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        }
                    }
                });
            }
        });
        out
    }
}

pub fn load_custom_backdrop_image(path: &str) -> Result<(u32, u32, Vec<u8>), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("No image path specified".into());
    }
    let img = image::open(trimmed).map_err(|e| format!("Failed to load image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    let resized = if w > 1280 || h > 720 {
        img.resize(1280, 720, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (rw, rh) = rgba.dimensions();
    Ok((rw, rh, rgba.into_raw()))
}

pub fn pick_backdrop_image_dialog() -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let mut file_buf = vec![0u16; 1024];
    let filter: Vec<u16> =
        "Images (*.png;*.jpg;*.jpeg;*.bmp)\0*.png;*.jpg;*.jpeg;*.bmp\0All Files (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let title: Vec<u16> = "Select Glassy Backdrop Image\0".encode_utf16().collect();

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(std::ptr::null_mut::<c_void>()),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }
    let end = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    let path = String::from_utf16_lossy(&file_buf[..end]);
    if path.trim().is_empty() {
        None
    } else {
        Some(path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClippedBltRects {
    pub dst_x: i32,
    pub dst_y: i32,
    pub dst_w: i32,
    pub dst_h: i32,
    pub src_x: i32,
    pub src_y: i32,
    pub src_w: i32,
    pub src_h: i32,
}

pub fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);
    (vx, vy, vw, vh)
}

/// Computes clipped source/destination sub-rectangles so out-of-bounds areas stay black
/// instead of stretching edge pixels.
pub fn compute_clipped_blt_rects(
    src_x: i32,
    src_y: i32,
    src_w: i32,
    src_h: i32,
    dst_w: i32,
    dst_h: i32,
    bounds: (i32, i32, i32, i32),
) -> Option<ClippedBltRects> {
    if src_w <= 0 || src_h <= 0 || dst_w <= 0 || dst_h <= 0 {
        return None;
    }
    let (bx, by, bw, bh) = bounds;
    let bx2 = bx.saturating_add(bw);
    let by2 = by.saturating_add(bh);
    let sx2 = src_x.saturating_add(src_w);
    let sy2 = src_y.saturating_add(src_h);

    let cx1 = src_x.max(bx);
    let cy1 = src_y.max(by);
    let cx2 = sx2.min(bx2);
    let cy2 = sy2.min(by2);
    if cx2 <= cx1 || cy2 <= cy1 {
        return None;
    }

    let scale_x = dst_w as f32 / src_w as f32;
    let scale_y = dst_h as f32 / src_h as f32;
    let dx1 = ((cx1 - src_x) as f32 * scale_x).round() as i32;
    let dy1 = ((cy1 - src_y) as f32 * scale_y).round() as i32;
    let dx2 = ((cx2 - src_x) as f32 * scale_x).round() as i32;
    let dy2 = ((cy2 - src_y) as f32 * scale_y).round() as i32;

    let dw = (dx2 - dx1).max(1);
    let dh = (dy2 - dy1).max(1);
    Some(ClippedBltRects {
        dst_x: dx1.clamp(0, dst_w - 1),
        dst_y: dy1.clamp(0, dst_h - 1),
        dst_w: dw.min(dst_w - dx1.max(0)),
        dst_h: dh.min(dst_h - dy1.max(0)),
        src_x: cx1,
        src_y: cy1,
        src_w: cx2 - cx1,
        src_h: cy2 - cy1,
    })
}

/// Persistent GDI DIBSection capturer for low-latency BGRA8 desktop lensing.
/// Reuses `screen_dc`, `mem_dc`, and the top-down DIB buffer across frames with
/// zero per-frame GDI allocations, `GetDIBits`, or CPU R<->B byte swaps.
pub struct FastDesktopCapturer {
    screen_dc: HDC,
    mem_dc: HDC,
    dib: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl FastDesktopCapturer {
    pub fn new() -> Option<Self> {
        unsafe {
            let screen_dc = GetDC(Some(HWND::default()));
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(Some(HWND::default()), screen_dc);
                return None;
            }
            let _ = SetStretchBltMode(mem_dc, COLORONCOLOR);
            Some(Self {
                screen_dc,
                mem_dc,
                dib: HBITMAP::default(),
                old_obj: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                width: 0,
                height: 0,
            })
        }
    }

    fn ensure_dib(&mut self, w: i32, h: i32) -> bool {
        if self.width == w && self.height == h && !self.dib.is_invalid() && !self.bits.is_null() {
            return true;
        }
        unsafe {
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
                self.dib = HBITMAP::default();
                self.old_obj = HGDIOBJ::default();
                self.bits = std::ptr::null_mut();
                self.width = 0;
                self.height = 0;
            }
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut raw_bits: *mut c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(
                Some(self.screen_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut raw_bits,
                None,
                0,
            ) else {
                return false;
            };
            if dib.is_invalid() || raw_bits.is_null() {
                if !dib.is_invalid() {
                    let _ = DeleteObject(dib.into());
                }
                return false;
            }
            self.old_obj = SelectObject(self.mem_dc, dib.into());
            self.dib = dib;
            self.bits = raw_bits as *mut u8;
            self.width = w;
            self.height = h;
            true
        }
    }

    pub fn capture_bgra(
        &mut self,
        src_x: i32,
        src_y: i32,
        src_w: i32,
        src_h: i32,
        dst_w: i32,
        dst_h: i32,
    ) -> Option<&[u8]> {
        if dst_w <= 0 || dst_h <= 0 || src_w <= 0 || src_h <= 0 {
            return None;
        }
        let bounds = virtual_screen_bounds();
        let rects = compute_clipped_blt_rects(src_x, src_y, src_w, src_h, dst_w, dst_h, bounds)?;
        if !self.ensure_dib(dst_w, dst_h) {
            return None;
        }
        unsafe {
            let _ = StretchBlt(
                self.mem_dc,
                rects.dst_x,
                rects.dst_y,
                rects.dst_w,
                rects.dst_h,
                Some(self.screen_dc),
                rects.src_x,
                rects.src_y,
                rects.src_w,
                rects.src_h,
                SRCCOPY,
            );
            let _ = GdiFlush();
            let byte_len = (dst_w as usize) * (dst_h as usize) * 4;
            Some(std::slice::from_raw_parts(self.bits, byte_len))
        }
    }
}

impl Drop for FastDesktopCapturer {
    fn drop(&mut self) {
        unsafe {
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_invalid() {
                ReleaseDC(Some(HWND::default()), self.screen_dc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_render_produces_expected_rgba_buffer() {
        let buf = BACKDROPS[0].render(32, 24);
        assert_eq!(buf.len(), 32 * 24 * 4);
    }

    #[test]
    fn clipped_blt_rects_clips_overscan_safely() {
        let r = compute_clipped_blt_rects(-50, 0, 200, 100, 100, 50, (0, 0, 1920, 1080)).unwrap();
        assert_eq!(r.src_x, 0);
        assert_eq!(r.src_w, 150);
        assert_eq!(r.dst_x, 25);
        assert_eq!(r.dst_w, 75);
    }
}
