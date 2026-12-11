use std::env;
use std::fs;
use std::path::PathBuf;

fn render_icon_bgra(size: u32) -> Vec<u8> {
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    let half = (size as f32 - 1.0) * 0.5;
    let scale = size as f32 / 32.0;

    // Bottom-up rows for BMP-in-ICO format
    for row in 0..size {
        let y = size - 1 - row;
        for x in 0..size {
            let idx = ((row * size + x) * 4) as usize;
            let cx = (x as f32 - half) / scale;
            let cy = (y as f32 - half) / scale;
            let qx = cx.abs() - 10.5;
            let qy = cy.abs() - 10.5;
            let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - 4.5;

            if dist <= 0.5 {
                let alpha = ((0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                let r_inner = cx.hypot(cy);
                let is_ring = (5.0..=8.0).contains(&r_inner) && !(cx > 2.5 && cy.abs() < 3.0);
                let is_dot = r_inner <= 2.2;
                let (r, g, b) = if is_ring || is_dot {
                    (255u8, 255u8, 255u8)
                } else {
                    // Subtle top-to-bottom indigo gradient (#6366F1 -> #4338CA)
                    let t = (y as f32 / size as f32).clamp(0.0, 1.0);
                    let r = (99.0 + (67.0 - 99.0) * t) as u8;
                    let g = (102.0 + (56.0 - 102.0) * t) as u8;
                    let b = (241.0 + (202.0 - 241.0) * t) as u8;
                    (r, g, b)
                };
                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = alpha;
            }
        }
    }
    bgra
}

fn build_ico(sizes: &[u32]) -> Vec<u8> {
    let mut images: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());

    for &size in sizes {
        let pixels = render_icon_bgra(size);
        let and_stride = (size.div_ceil(32) * 4) as usize;
        let and_mask = vec![0u8; and_stride * size as usize];

        let mut bmp = Vec::with_capacity(40 + pixels.len() + and_mask.len());
        // BITMAPINFOHEADER (40 bytes)
        bmp.extend_from_slice(&40u32.to_le_bytes()); // biSize
        bmp.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
        bmp.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
        bmp.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        bmp.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        bmp.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
        bmp.extend_from_slice(&(pixels.len() as u32).to_le_bytes()); // biSizeImage
        bmp.extend_from_slice(&0i32.to_le_bytes());
        bmp.extend_from_slice(&0i32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&pixels);
        bmp.extend_from_slice(&and_mask);

        images.push((size, bmp));
    }

    let count = images.len() as u16;
    let mut ico = Vec::new();
    // ICONDIR
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    ico.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + (count as u32) * 16u32;
    for (size, bmp) in &images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        ico.push(dim); // bWidth
        ico.push(dim); // bHeight
        ico.push(0); // bColorCount
        ico.push(0); // bReserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        ico.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        ico.extend_from_slice(&(bmp.len() as u32).to_le_bytes()); // dwBytesInRes
        ico.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset += bmp.len() as u32;
    }

    for (_, bmp) in images {
        ico.extend_from_slice(&bmp);
    }
    ico
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
        let ico_path = out_dir.join("clipoxide.ico");
        let ico_bytes = build_ico(&[16, 32, 48, 64]);
        fs::write(&ico_path, ico_bytes).expect("Failed to write generated clipoxide.ico");

        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id(ico_path.to_str().expect("valid UTF-8 ico path"), "1");
        res.set("ProductName", "ClipOxide");
        res.set("FileDescription", "ClipOxide — Clipboard Image Optimizer");
        if let Err(err) = res.compile() {
            panic!("winresource failed to compile icon resource: {err}");
        }
    }
}
