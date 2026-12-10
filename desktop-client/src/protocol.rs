use serde::{Deserialize, Serialize};

pub const VIDEO_PORT: u16 = 9000;
pub const CONTROL_PORT: u16 = 9001;
pub const DISCOVERY_UDP_PORT: u16 = 9876;
pub const MDNS_SERVICE_TYPE: &str = "_screenmirror._tcp.local.";

pub const HANDSHAKE_ACCEPTED: u8 = 0x01;
pub const HANDSHAKE_REJECTED: u8 = 0x00;

/// Video stream packet types (Phone -> Laptop on TCP 9000)
pub const PACKET_SPS_PPS: u8 = 0x01;
pub const PACKET_H264_NAL: u8 = 0x02;
pub const PACKET_RESOLUTION_CHANGE: u8 = 0x03;

/// Maximum allowed framed payload size (8 MiB safety guard against corrupt length prefixes)
pub const MAX_VIDEO_PACKET_LEN: usize = 8 * 1024 * 1024;

/// Control stream event types (Laptop -> Phone on TCP 9001)
pub const EVENT_TOUCH: u8 = 0x01;
pub const EVENT_KEY: u8 = 0x02;
pub const EVENT_SYSTEM_ACTION: u8 = 0x03;
pub const EVENT_CLIPBOARD_TEXT: u8 = 0x04;

/// Touch / key actions
pub const ACTION_DOWN: u8 = 0;
pub const ACTION_MOVE: u8 = 1;
pub const ACTION_UP: u8 = 2;

/// System action IDs (carried in `keycode` field when `event_type == EVENT_SYSTEM_ACTION`)
pub const SYSTEM_BACK: u32 = 1;
pub const SYSTEM_HOME: u32 = 2;
pub const SYSTEM_RECENTS: u32 = 3;

/// UDP Discovery JSON payload broadcast on port 9876
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub name: String,
    pub video_port: u16,
    pub control_port: u16,
    pub pin: String,
}

impl DiscoveryBeacon {
    pub fn qr_uri(&self, lan_ip: &str) -> String {
        format!(
            "screenmirror://{}:{}:{}:{}",
            lan_ip, self.video_port, self.control_port, self.pin
        )
    }
}

/// Fixed 16-byte big-endian control packet (plus optional UTF-8 tail for clipboard sync)
#[derive(Debug, Clone)]
pub struct ControlPacket {
    pub event_type: u8,
    pub action: u8,
    pub norm_x: f32,
    pub norm_y: f32,
    pub keycode: u32,
    pub reserved: u16,
    pub payload: Vec<u8>,
}

impl ControlPacket {
    pub fn touch(action: u8, norm_x: f32, norm_y: f32) -> Self {
        Self {
            event_type: EVENT_TOUCH,
            action,
            norm_x: norm_x.clamp(0.0, 1.0),
            norm_y: norm_y.clamp(0.0, 1.0),
            keycode: 0,
            reserved: 0,
            payload: Vec::new(),
        }
    }

    pub fn key(action: u8, android_keycode: u32) -> Self {
        Self {
            event_type: EVENT_KEY,
            action,
            norm_x: 0.0,
            norm_y: 0.0,
            keycode: android_keycode,
            reserved: 0,
            payload: Vec::new(),
        }
    }

    pub fn system_action(action_id: u32) -> Self {
        Self {
            event_type: EVENT_SYSTEM_ACTION,
            action: ACTION_DOWN,
            norm_x: 0.0,
            norm_y: 0.0,
            keycode: action_id,
            reserved: 0,
            payload: Vec::new(),
        }
    }

    pub fn clipboard_text(text: &str) -> Self {
        let bytes = text.as_bytes().to_vec();
        let len = bytes.len().min(65535) as u32;
        Self {
            event_type: EVENT_CLIPBOARD_TEXT,
            action: 0,
            norm_x: 0.0,
            norm_y: 0.0,
            keycode: len,
            reserved: 0,
            payload: bytes[..len as usize].to_vec(),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(16 + self.payload.len());
        buf.push(self.event_type);
        buf.push(self.action);
        buf.extend_from_slice(&self.norm_x.to_be_bytes());
        buf.extend_from_slice(&self.norm_y.to_be_bytes());
        buf.extend_from_slice(&self.keycode.to_be_bytes());
        buf.extend_from_slice(&self.reserved.to_be_bytes());
        if !self.payload.is_empty() {
            buf.extend_from_slice(&self.payload);
        }
        buf
    }
}

/// Messages flowing from the video TCP receiver to the H.264 decoder thread
#[derive(Debug, Clone)]
pub enum VideoMessage {
    Connected { width: u32, height: u32, peer: String },
    ResolutionChanged { width: u32, height: u32 },
    SpsPps(Vec<u8>),
    NalFrame(Vec<u8>),
    Disconnected,
}

/// Decoded RGBA frame flowing from the H.264 decoder thread to the GPU render loop
#[derive(Debug)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// UI status events sent to the window loop
#[derive(Debug, Clone)]
pub enum UiEvent {
    VideoConnected { width: u32, height: u32, peer: String },
    VideoDisconnected,
    ControlConnected { peer: String },
    ControlDisconnected,
    UpdateAvailable { version: String, download_url: String },
    UpdateStatus(String),
    UpdateReadyToExit,
}

