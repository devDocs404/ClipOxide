/// Pure-Rust decoder for Windows `CF_DIB` and `CF_DIBV5` clipboard buffers.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;

#[inline]
fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, String> {
    bytes
        .get(offset..offset + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| "DIB buffer truncated (u16)".to_string())
}

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, String> {
    bytes
        .get(offset..offset + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "DIB buffer truncated (u32)".to_string())
}

#[inline]
fn read_i32_le(bytes: &[u8], offset: usize) -> Result<i32, String> {
    bytes
        .get(offset..offset + 4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "DIB buffer truncated (i32)".to_string())
}

#[inline]
fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else {
        ((val as u64 * 255 + (max_val as u64 / 2)) / max_val as u64).min(255) as u8
    }
}

/// Decodes a Windows `CF_DIB` (`BITMAPINFOHEADER`) or `CF_DIBV5` (`BITMAPV5HEADER`) payload into RGBA8.
pub fn decode_dib(data: &[u8]) -> Result<DecodedImage, String> {
    if data.len() < 40 {
        return Err("DIB buffer smaller than BITMAPINFOHEADER (40 bytes)".to_string());
    }

    let bi_size = read_u32_le(data, 0)? as usize;
    if bi_size < 40 || bi_size > data.len() {
        return Err(format!("Invalid DIB header size: {bi_size}"));
    }

    let raw_width = read_i32_le(data, 4)?;
    let raw_height = read_i32_le(data, 8)?;
    if raw_width <= 0 || raw_height == 0 {
        return Err(format!("Invalid DIB dimensions: {raw_width}x{raw_height}"));
    }

    let width = raw_width as u32;
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();
    if width > 16_384 || height > 16_384 || (width as u64) * (height as u64) > 100_000_000 {
        return Err(format!("DIB dimensions exceed safety limits: {width}x{height}"));
    }

    let planes = read_u16_le(data, 12)?;
    if planes != 1 {
        return Err(format!("Unsupported DIB plane count: {planes}"));
    }

    let bpp = read_u16_le(data, 14)?;
    let compression = read_u32_le(data, 16)?;
    let clr_used = read_u32_le(data, 32)? as usize;

    let mut pixel_offset = bi_size;

    let (r_mask, g_mask, b_mask, a_mask) = match (bpp, compression) {
        (24, BI_RGB) => {
            pixel_offset += clr_used * 4;
            (0, 0, 0, 0)
        }
        (32, BI_RGB) => {
            pixel_offset += clr_used * 4;
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000)
        }
        (32, BI_BITFIELDS) => {
            if bi_size >= 56 {
                // BITMAPV4HEADER / BITMAPV5HEADER embed the masks starting at offset 40.
                let r = read_u32_le(data, 40)?;
                let g = read_u32_le(data, 44)?;
                let b = read_u32_le(data, 48)?;
                let a = read_u32_le(data, 52)?;
                pixel_offset += clr_used * 4;
                (r, g, b, a)
            } else {
                // BITMAPINFOHEADER (40 bytes) places 3 DWORD color masks right after the header.
                let r = read_u32_le(data, 40)?;
                let g = read_u32_le(data, 44)?;
                let b = read_u32_le(data, 48)?;
                pixel_offset = bi_size + 12 + clr_used * 4;
                (r, g, b, 0)
            }
        }
        _ => {
            return Err(format!(
                "Unsupported DIB format: bpp={bpp}, compression={compression}"
            ));
        }
    };

    let stride = ((width as usize) * (bpp as usize / 8) + 3) & !3;
    let needed = pixel_offset
        .checked_add(stride.checked_mul(height as usize).ok_or("DIB size overflow")?)
        .ok_or("DIB offset overflow")?;
    if data.len() < needed {
        return Err(format!(
            "DIB pixel buffer truncated: have {} bytes, need {needed}",
            data.len()
        ));
    }

    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or("Image dimension overflow")?;
    let mut rgba = vec![0u8; pixel_count * 4];
    let mut all_alpha_zero = true;

    for dst_y in 0..height as usize {
        let src_y = if top_down {
            dst_y
        } else {
            (height as usize) - 1 - dst_y
        };
        let row_start = pixel_offset + src_y * stride;
        let row = &data[row_start..row_start + stride];
        let dst_row_start = dst_y * (width as usize) * 4;

        if bpp == 24 {
            all_alpha_zero = false;
            for x in 0..width as usize {
                let s = x * 3;
                let d = dst_row_start + x * 4;
                rgba[d] = row[s + 2];
                rgba[d + 1] = row[s + 1];
                rgba[d + 2] = row[s];
                rgba[d + 3] = 255;
            }
        } else {
            // 32-bit
            for x in 0..width as usize {
                let s = x * 4;
                let d = dst_row_start + x * 4;
                let px = u32::from_le_bytes([row[s], row[s + 1], row[s + 2], row[s + 3]]);
                rgba[d] = extract_channel(px, r_mask);
                rgba[d + 1] = extract_channel(px, g_mask);
                rgba[d + 2] = extract_channel(px, b_mask);
                let a = if a_mask == 0 {
                    255
                } else {
                    extract_channel(px, a_mask)
                };
                if a != 0 {
                    all_alpha_zero = false;
                }
                rgba[d + 3] = a;
            }
        }
    }

    // Many Windows apps (GDI / Snipping Tool) emit 32-bit BI_RGB with alpha=0 for opaque pixels.
    if bpp == 32 && all_alpha_zero {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_header(
        buf: &mut Vec<u8>,
        bi_size: u32,
        w: i32,
        h: i32,
        bpp: u16,
        compression: u32,
    ) {
        buf.extend_from_slice(&bi_size.to_le_bytes());
        buf.extend_from_slice(&w.to_le_bytes());
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // planes
        buf.extend_from_slice(&bpp.to_le_bytes());
        buf.extend_from_slice(&compression.to_le_bytes());
        buf.extend_from_slice(&[0u8; 20]); // rest of 40-byte BITMAPINFOHEADER
    }

    #[test]
    fn decodes_32bit_bottom_up_zero_alpha_as_opaque() {
        let mut buf = Vec::new();
        write_header(&mut buf, 40, 2, 2, 32, BI_RGB);
        // Bottom row first (row 1): Blue, White
        buf.extend_from_slice(&[255, 0, 0, 0]); // B=255,G=0,R=0,A=0
        buf.extend_from_slice(&[255, 255, 255, 0]);
        // Top row (row 0): Red, Green
        buf.extend_from_slice(&[0, 0, 255, 0]);
        buf.extend_from_slice(&[0, 255, 0, 0]);

        let img = decode_dib(&buf).expect("decode 32-bit bottom-up");
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(
            img.rgba,
            vec![
                255, 0, 0, 255, // top-left: Red
                0, 255, 0, 255, // top-right: Green
                0, 0, 255, 255, // bottom-left: Blue
                255, 255, 255, 255 // bottom-right: White
            ]
        );
    }

    #[test]
    fn decodes_32bit_top_down_bitfields_with_real_alpha() {
        let mut buf = Vec::new();
        // BITMAPV5HEADER size = 124
        write_header(&mut buf, 124, 2, -1, 32, BI_BITFIELDS);
        // Offsets 40..56: R, G, B, A masks
        buf.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        buf.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        buf.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        buf.extend_from_slice(&0xFF00_0000u32.to_le_bytes());
        // Pad remaining header up to 124 bytes
        buf.resize(124, 0);
        // Pixels: semi-transparent red, transparent pixel
        buf.extend_from_slice(&[0, 0, 255, 128]);
        buf.extend_from_slice(&[0, 0, 0, 0]);

        let img = decode_dib(&buf).expect("decode 32-bit V5 bitfields");
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 1);
        assert_eq!(img.rgba, vec![255, 0, 0, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn decodes_24bit_padded_bgr() {
        let mut buf = Vec::new();
        // Width = 1 -> 3 bytes + 1 padding byte = 4-byte stride
        write_header(&mut buf, 40, 1, 2, 24, BI_RGB);
        // Bottom row: green + 1 byte pad
        buf.extend_from_slice(&[0, 255, 0, 0]);
        // Top row: red + 1 byte pad
        buf.extend_from_slice(&[0, 0, 255, 0]);

        let img = decode_dib(&buf).expect("decode 24-bit padded");
        assert_eq!(img.width, 1);
        assert_eq!(img.height, 2);
        assert_eq!(img.rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn rejects_excessive_dimensions() {
        let mut buf = Vec::new();
        write_header(&mut buf, 40, 50_000, 50_000, 32, BI_RGB);
        let err = decode_dib(&buf).unwrap_err();
        assert!(err.contains("safety limits"));
    }
}
