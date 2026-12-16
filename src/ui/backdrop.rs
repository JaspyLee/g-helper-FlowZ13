//! Procedural refractive wallpapers for Liquid Glass surfaces.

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
            // Faint starfield / particles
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
                    let rim_col = if i % 2 == 0 { hex(0xEB263C) } else { hex(0x38BDF8) };
                    let body = mix(hex(0x090B10), hex(0x232836), s * 0.65);
                    let sheen = mix(body, rim_col, hl * 0.45);
                    c = mix(c, mix(sheen, [0.92; 3], hl * 0.35), smooth(1.0, 0.95, d.abs()));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_render_produces_expected_rgba_buffer() {
        let buf = BACKDROPS[0].render(32, 24);
        assert_eq!(buf.len(), 32 * 24 * 4);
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
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let mut file_buf = vec![0u16; 1024];
    let filter: Vec<u16> = "Images (*.png;*.jpg;*.jpeg;*.bmp)\0*.png;*.jpg;*.jpeg;*.bmp\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Select Glassy Backdrop Image\0".encode_utf16().collect();

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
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
    let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
    let path = String::from_utf16_lossy(&file_buf[..end]);
    if path.trim().is_empty() {
        None
    } else {
        Some(path)
    }
}
