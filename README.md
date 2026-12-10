# Screen Mirror

Ultra-low-latency, wireless Android-to-Windows screen mirroring and full remote control—no ADB, no USB cable, and no Developer Options required.

## Architecture Overview

Screen Mirror is a clean monorepo containing two native, zero-bloat applications communicating over a shared binary TCP/UDP protocol on your local Wi-Fi or mobile hotspot:

```text
ScreenMirror/
├── desktop-client/   # Native Rust Windows receiver, H.264 decoder, GPU renderer & remote controller
├── android-app/      # Native Kotlin Material 3 companion app (Min SDK 26, Target SDK 35)
├── .gitignore
└── README.md
```

### Engineering Highlights
- **Zero-Blocker Concurrency:** Network I/O, H.264 video decoding (`openh264` bundled C/C++ source — zero external FFmpeg DLLs), and GPU rendering (`winit` + `pixels`) run on dedicated threads connected via bounded latest-frame channels so stale frames are dropped rather than queued.
- **Sub-10ms Input Latency:** `TCP_NODELAY` is enabled on both video (`9000`) and control (`9001`) TCP sockets, eliminating Nagle buffering.
- **Framing & Resilience:** All video packets use strict length-prefixed framing (`[u32 BE length][u8 type][payload]`). The Android encoder caches SPS/PPS NAL units and re-transmits them before every IDR keyframe so disconnects, packet loss, and orientation rotations recover cleanly.
- **Graceful Recovery:** Disconnects cleanly release `MediaProjection`, `MediaCodec`, and sockets on Android and return the Windows receiver immediately to its pairing screen.

---

## Shared Wire Protocol

### 1. Discovery (mDNS + UDP Broadcast + QR Fallback)
- **mDNS:** Desktop advertises `_screenmirror._tcp.local.` on port `9000` with TXT records (`control_port=9001`, `pin=<4-digit>`, `name=<hostname>`).
- **UDP Beacon (Port `9876`):** Desktop broadcasts JSON every second:
  ```json
  {"name":"<hostname>","video_port":9000,"control_port":9001,"pin":"1234"}
  ```
- **QR Code Fallback:** Rendered in the desktop pairing UI and terminal encoding:
  ```text
  screenmirror://<lan_ip>:9000:9001:<pin>
  ```

### 2. Video Stream (TCP Port `9000`, Phone → Laptop)
1. **Handshake (8 bytes):**
   - 4-byte ASCII PIN (e.g. `1234`)
   - `u16` big-endian initial screen width
   - `u16` big-endian initial screen height
   - Desktop replies with 1 byte: `0x01` (accepted) or `0x00` (rejected).
2. **Framed Packets:** `[u32 BE payload_length][u8 packet_type][payload_bytes]`
   - `0x01` — SPS/PPS H.264 config NAL units
   - `0x02` — H.264 NAL video frame
   - `0x03` — Resolution update (`u16 BE width`, `u16 BE height`) on device rotation

### 3. Control Stream (TCP Port `9001`, Laptop → Phone)
1. **Handshake (4 bytes):** Phone sends the 4-byte ASCII PIN; desktop replies `0x01` (accepted) or `0x00` (rejected).
2. **Fixed 16-Byte Binary Control Packets (Big-Endian):**

| Offset | Size | Field        | Description |
|--------|------|--------------|-------------|
| 0      | 1    | `event_type` | `0x01` = Touch, `0x02` = Key, `0x03` = System Action, `0x04` = Clipboard Text |
| 1      | 1    | `action`     | `0` = Down, `1` = Move, `2` = Up |
| 2      | 4    | `norm_x`     | `f32` (`0.0..=1.0`) normalized viewport X |
| 6      | 4    | `norm_y`     | `f32` (`0.0..=1.0`) normalized viewport Y |
| 10     | 4    | `keycode`    | Android `KeyEvent` code, System Action (`1`=Back, `2`=Home, `3`=Recents), or clipboard UTF-8 byte length |
| 14     | 2    | `reserved`   | Reserved (`0x0000`) |

*(For `0x04` Clipboard Text, the 16-byte header is immediately followed by `keycode` UTF-8 bytes.)*

---

## Windows Firewall Rules

Allow Screen Mirror through Windows Defender Firewall on your Private network so your Android phone can discover and connect to the laptop. Run PowerShell **as Administrator**:

```powershell
New-NetFirewallRule -DisplayName "Screen Mirror Video (TCP 9000)"   -Direction Inbound -Protocol TCP -LocalPort 9000 -Action Allow -Profile Private
New-NetFirewallRule -DisplayName "Screen Mirror Control (TCP 9001)" -Direction Inbound -Protocol TCP -LocalPort 9001 -Action Allow -Profile Private
New-NetFirewallRule -DisplayName "Screen Mirror Discovery (UDP 9876)" -Direction Inbound -Protocol UDP -LocalPort 9876 -Action Allow -Profile Private
New-NetFirewallRule -DisplayName "Screen Mirror mDNS (UDP 5353)"    -Direction Inbound -Protocol UDP -LocalPort 5353 -Action Allow -Profile Private
```

---

## Building from Source

### Desktop Client (Windows `.exe` & `.msi`)

**Prerequisites:**
- Rust toolchain (`rustup`, stable)
- C/C++ compiler (`MSVC` Build Tools or `MinGW-w64` for `x86_64-pc-windows-gnu`)
- Optional: [WiX Toolset v3](https://wixtoolset.org/) + `cargo install cargo-wix` for `.msi` packaging

**Build:**
```powershell
cd desktop-client
.\build-release.ps1
```
Or manually:
```powershell
cd desktop-client
cargo build --release
# Output: desktop-client\target\release\screen-mirror.exe

# Optional MSI installer (requires WiX Toolset + cargo-wix):
cargo wix --nocapture
```

### Android App (`.apk`)

**Prerequisites:**
- JDK 17+
- Android SDK (API 35 platform & Build Tools 35.0.0) with `ANDROID_HOME` set or `android-app/local.properties` configured.

**Build:**
```powershell
cd android-app
.\gradlew.bat assembleDebug
# Output: android-app\app\build\outputs\apk\debug\app-debug.apk
```

---

## Usage

1. **Launch `screen-mirror.exe`** on your Windows laptop. A pairing window opens displaying your laptop name, LAN IP, 4-digit PIN, and a scannable QR code (also printed in the console).
2. **Open Screen Mirror on Android** while connected to the same Wi-Fi network or mobile hotspot.
3. *(Optional, for remote control)* Tap **Enable Remote Control** to enable **Screen Mirror Remote Control** in Android Accessibility Settings.
4. Tap **Connect** next to your discovered laptop (or scan the QR code / enter IP & PIN manually) and approve the screen capture prompt.
5. **Remote Control Mappings:**
   - **Left-click & drag:** Touch tap / drag / swipe
   - **Mouse wheel:** Smooth vertical scroll gesture
   - **Right-click:** Android Back
   - **Middle-click:** Android Home
   - **Keyboard:** Type directly into focused Android text fields (`Enter`, `Backspace`, `Tab`, `Escape` → Back, Arrow keys, `Ctrl+V` clipboard sync)
   - **`F1` / `F2` / `F3`:** Back / Home / Recents

