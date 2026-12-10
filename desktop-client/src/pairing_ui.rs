use qrcode::{Color, QrCode};

use crate::discovery::PairingInfo;
use crate::protocol::{CONTROL_PORT, VIDEO_PORT};

pub const PAIRING_WIDTH: u32 = 480;
pub const PAIRING_HEIGHT: u32 = 680;

/// Renders a crisp, high-contrast pairing screen (QR code + LAN IP + PIN) into an RGBA buffer.
pub fn render_pairing_screen(info: &PairingInfo) -> Vec<u8> {
    let w = PAIRING_WIDTH as usize;
    let h = PAIRING_HEIGHT as usize;
    let mut buf = vec![0u8; w * h * 4];

    // Background: deep slate (#0F172A)
    fill_rect(&mut buf, w, h, 0, 0, w, h, [15, 23, 42, 255]);

    // Card container (#1E293B) with subtle accent border (#334155)
    fill_rect(&mut buf, w, h, 28, 24, w - 56, h - 48, [51, 65, 85, 255]);
    fill_rect(&mut buf, w, h, 30, 26, w - 60, h - 52, [30, 41, 59, 255]);

    // Top accent bar (#38BDF8)
    fill_rect(&mut buf, w, h, 30, 26, w - 60, 5, [56, 189, 248, 255]);

    // Title
    draw_text_centered(&mut buf, w, h, 54, "SCREEN MIRROR", 3, [248, 250, 252, 255]);
    draw_text_centered(
        &mut buf,
        w,
        h,
        88,
        "SCAN WITH ANDROID APP",
        2,
        [148, 163, 184, 255],
    );

    // QR Code in white card
    if let Ok(code) = QrCode::new(info.qr_uri.as_bytes()) {
        let modules = code.width();
        let quiet = 3usize;
        let total_modules = modules + quiet * 2;
        let target_px = 264usize;
        let scale = (target_px / total_modules).max(2);
        let qr_px = total_modules * scale;
        let start_x = (w.saturating_sub(qr_px)) / 2;
        let start_y = 124usize;

        fill_rect(&mut buf, w, h, start_x, start_y, qr_px, qr_px, [255, 255, 255, 255]);

        for my in 0..modules {
            for mx in 0..modules {
                if code[(mx, my)] == Color::Dark {
                    let px = start_x + (mx + quiet) * scale;
                    let py = start_y + (my + quiet) * scale;
                    fill_rect(&mut buf, w, h, px, py, scale, scale, [15, 23, 42, 255]);
                }
            }
        }
    }

    // Pairing metadata panel
    fill_rect(&mut buf, w, h, 54, 412, w - 108, 134, [15, 23, 42, 255]);

    let host_upper = truncate_ascii(&info.host_name.to_uppercase(), 22);
    let ip_line = format!("IP: {}", info.lan_ip);
    let pin_line = format!("PIN: {}", info.pin);
    let ports_line = format!("TCP {} / {}", VIDEO_PORT, CONTROL_PORT);

    draw_text_centered(&mut buf, w, h, 428, &host_upper, 2, [226, 232, 240, 255]);
    draw_text_centered(&mut buf, w, h, 456, &ip_line, 2, [56, 189, 248, 255]);
    draw_text_centered(&mut buf, w, h, 488, &pin_line, 3, [74, 222, 128, 255]);
    draw_text_centered(&mut buf, w, h, 524, &ports_line, 1, [148, 163, 184, 255]);

    // Status & controls hint
    draw_text_centered(
        &mut buf,
        w,
        h,
        568,
        "LISTENING ON WI-FI / HOTSPOT",
        2,
        [250, 204, 21, 255],
    );
    draw_text_centered(
        &mut buf,
        w,
        h,
        604,
        "R-CLICK: BACK   M-CLICK: HOME",
        1,
        [148, 163, 184, 255],
    );
    draw_text_centered(
        &mut buf,
        w,
        h,
        622,
        "F1: BACK   F2: HOME   F3: RECENTS",
        1,
        [148, 163, 184, 255],
    );

    buf
}

fn truncate_ascii(s: &str, max_len: usize) -> String {
    s.chars()
        .filter(|c| c.is_ascii())
        .take(max_len)
        .collect()
}

fn fill_rect(
    buf: &mut [u8],
    buf_w: usize,
    buf_h: usize,
    x: usize,
    y: usize,
    rw: usize,
    rh: usize,
    color: [u8; 4],
) {
    let x_end = (x + rw).min(buf_w);
    let y_end = (y + rh).min(buf_h);
    for py in y..y_end {
        let row_offset = py * buf_w * 4;
        for px in x..x_end {
            let idx = row_offset + px * 4;
            buf[idx..idx + 4].copy_from_slice(&color);
        }
    }
}

fn draw_text_centered(
    buf: &mut [u8],
    buf_w: usize,
    buf_h: usize,
    y: usize,
    text: &str,
    scale: usize,
    color: [u8; 4],
) {
    let char_advance = 6 * scale;
    let total_w = text.len().saturating_mul(char_advance).saturating_sub(scale);
    let start_x = buf_w.saturating_sub(total_w) / 2;

    for (i, ch) in text.chars().enumerate() {
        let glyph = glyph_5x7(ch);
        let gx = start_x + i * char_advance;
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits >> (4 - col)) & 1 == 1 {
                    fill_rect(
                        buf,
                        buf_w,
                        buf_h,
                        gx + col * scale,
                        y + row * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
    }
}

/// Minimal crisp 5x7 uppercase/numeric bitmap font
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        _ => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    }
}

