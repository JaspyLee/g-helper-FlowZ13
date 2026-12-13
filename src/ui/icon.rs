/// Embedded official G-Helper multi-resolution icon (`64x64`, `128x128`, `256x256`).
static FAVICON_ICO: &[u8] = include_bytes!("../../assets/favicon.ico");

/// Decodes a 32-bit uncompressed BGRA DIB entry from an ICO file matching `target_size`
/// (or the largest available 32-bit DIB entry if `target_size` is not exact).
fn decode_ico_dib(ico: &[u8], target_size: u32) -> Option<(Vec<u8>, u32, u32)> {
    if ico.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut best: Option<(u32, usize, usize)> = None;

    for i in 0..count {
        let entry = 6 + i * 16;
        if entry + 16 > ico.len() {
            break;
        }
        let w = if ico[entry] == 0 { 256 } else { ico[entry] as u32 };
        let h = if ico[entry + 1] == 0 { 256 } else { ico[entry + 1] as u32 };
        let size = u32::from_le_bytes([
            ico[entry + 8],
            ico[entry + 9],
            ico[entry + 10],
            ico[entry + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            ico[entry + 12],
            ico[entry + 13],
            ico[entry + 14],
            ico[entry + 15],
        ]) as usize;

        if w != h || offset + 40 > ico.len() || offset + size > ico.len() {
            continue;
        }
        // Check for BITMAPINFOHEADER (size = 40 = 0x28), 32bpp, BI_RGB (compression = 0)
        let hdr_size = u32::from_le_bytes([
            ico[offset],
            ico[offset + 1],
            ico[offset + 2],
            ico[offset + 3],
        ]);
        let bpp = u16::from_le_bytes([ico[offset + 14], ico[offset + 15]]);
        let comp = u32::from_le_bytes([
            ico[offset + 16],
            ico[offset + 17],
            ico[offset + 18],
            ico[offset + 19],
        ]);
        if hdr_size != 40 || bpp != 32 || comp != 0 {
            continue;
        }

        if w == target_size {
            best = Some((w, offset, size));
            break;
        }
        if best.map(|(bw, _, _)| w > bw).unwrap_or(true) {
            best = Some((w, offset, size));
        }
    }

    let (dim, offset, _size) = best?;
    let pixel_start = offset + 40;
    let pixel_bytes = (dim * dim * 4) as usize;
    if pixel_start + pixel_bytes > ico.len() {
        return None;
    }

    // ICO DIB pixel rows are stored bottom-up in BGRA order — flip vertically & convert to RGBA
    let src = &ico[pixel_start..pixel_start + pixel_bytes];
    let mut rgba = vec![0u8; pixel_bytes];
    let row_stride = (dim * 4) as usize;

    for y in 0..(dim as usize) {
        let src_row = &src[(dim as usize - 1 - y) * row_stride..(dim as usize - y) * row_stride];
        let dst_row = &mut rgba[y * row_stride..(y + 1) * row_stride];
        for x in 0..(dim as usize) {
            let i = x * 4;
            dst_row[i] = src_row[i + 2];     // R
            dst_row[i + 1] = src_row[i + 1]; // G
            dst_row[i + 2] = src_row[i];     // B
            dst_row[i + 3] = src_row[i + 3]; // A
        }
    }

    Some((rgba, dim, dim))
}

/// Crisp 64x64 RGBA icon for the Windows high-DPI system tray.
pub fn tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    decode_ico_dib(FAVICON_ICO, 64).unwrap_or_else(fallback_antialiased_icon)
}

/// Crisp 128x128 RGBA icon for the application window & taskbar.
pub fn window_icon_rgba() -> (Vec<u8>, u32, u32) {
    decode_ico_dib(FAVICON_ICO, 128).unwrap_or_else(fallback_antialiased_icon)
}

fn fallback_antialiased_icon() -> (Vec<u8>, u32, u32) {
    let dim = 64u32;
    let mut rgba = vec![0u8; (dim * dim * 4) as usize];
    for px in rgba.chunks_exact_mut(4) {
        px.copy_from_slice(&[235, 38, 60, 255]);
    }
    (rgba, dim, dim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_official_favicon_64_and_128() {
        let (rgba64, w64, h64) = tray_icon_rgba();
        assert_eq!((w64, h64), (64, 64));
        assert_eq!(rgba64.len(), 64 * 64 * 4);
        assert!(rgba64.iter().any(|&b| b > 0));

        let (rgba128, w128, h128) = window_icon_rgba();
        assert_eq!((w128, h128), (128, 128));
        assert_eq!(rgba128.len(), 128 * 128 * 4);
    }
}
