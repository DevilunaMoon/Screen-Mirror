#[cfg(windows)]
fn generate_ico(path: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Generate a crisp 32x32 32-bit BGRA icon: dark indigo rounded screen with cyan inner frame
    const W: usize = 32;
    const H: usize = 32;
    let mut pixels = vec![0u8; W * H * 4];

    for y in 0..H {
        // BMP inside ICO is stored bottom-up
        let src_y = H - 1 - y;
        for x in 0..W {
            let idx = (y * W + x) * 4;
            let in_outer = x >= 2 && x < W - 2 && y >= 4 && y < H - 4;
            let in_bezel = x >= 4 && x < W - 4 && y >= 6 && y < H - 6;
            let in_phone = x >= 11 && x < 21 && y >= 8 && y < 24;
            let in_phone_screen = x >= 12 && x < 20 && y >= 10 && y < 22;

            let (b, g, r, a) = if in_phone_screen {
                (245, 198, 56, 255) // Bright cyan-blue phone screen
            } else if in_phone {
                (38, 30, 26, 255) // Dark phone body
            } else if in_bezel {
                let grad = (src_y * 3) as u8;
                (140u8.saturating_add(grad / 2), 62, 34, 255) // Deep indigo laptop display
            } else if in_outer {
                (210, 140, 70, 255) // Accent bezel border
            } else {
                (0, 0, 0, 0) // Transparent
            };

            pixels[idx] = b;
            pixels[idx + 1] = g;
            pixels[idx + 2] = r;
            pixels[idx + 3] = a;
        }
    }

    let and_mask_row_bytes = ((W + 31) / 32) * 4;
    let and_mask = vec![0u8; and_mask_row_bytes * H];
    let dib_header_size: u32 = 40;
    let image_size = dib_header_size + pixels.len() as u32 + and_mask.len() as u32;

    let mut file = std::fs::File::create(path)?;
    // ICONDIR (6 bytes)
    file.write_all(&0u16.to_le_bytes())?; // reserved
    file.write_all(&1u16.to_le_bytes())?; // type = 1 (ICO)
    file.write_all(&1u16.to_le_bytes())?; // count = 1
    // ICONDIRENTRY (16 bytes)
    file.write_all(&[W as u8, H as u8, 0, 0])?;
    file.write_all(&1u16.to_le_bytes())?; // color planes
    file.write_all(&32u16.to_le_bytes())?; // bpp
    file.write_all(&image_size.to_le_bytes())?;
    file.write_all(&22u32.to_le_bytes())?; // offset = 6 + 16
    // BITMAPINFOHEADER (40 bytes)
    file.write_all(&dib_header_size.to_le_bytes())?;
    file.write_all(&(W as i32).to_le_bytes())?;
    file.write_all(&((H * 2) as i32).to_le_bytes())?; // height * 2 for XOR + AND masks
    file.write_all(&1u16.to_le_bytes())?; // planes
    file.write_all(&32u16.to_le_bytes())?; // bpp
    file.write_all(&0u32.to_le_bytes())?; // BI_RGB
    file.write_all(&(pixels.len() as u32).to_le_bytes())?;
    file.write_all(&0i32.to_le_bytes())?;
    file.write_all(&0i32.to_le_bytes())?;
    file.write_all(&0u32.to_le_bytes())?;
    file.write_all(&0u32.to_le_bytes())?;
    file.write_all(&pixels)?;
    file.write_all(&and_mask)?;
    Ok(())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    {
        let out_dir = std::env::var("OUT_DIR").unwrap();
        let ico_path = std::path::Path::new(&out_dir).join("screen-mirror.ico");
        let _ = generate_ico(&ico_path);

        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "Screen Mirror");
        res.set("FileDescription", "Wireless Android-to-Windows Screen Mirror & Remote Control");
        res.set("CompanyName", "DevilunaMoon");
        res.set("LegalCopyright", "Copyright (c) 2026 DevilunaMoon");
        res.set("FileVersion", "1.0.0.0");
        res.set("ProductVersion", "1.0.0");
        if ico_path.exists() {
            res.set_icon(ico_path.to_str().unwrap());
        }
        if let Err(e) = res.compile() {
            println!("cargo:warning=Could not embed Windows resources: {}", e);
        }
    }
}

