use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError};
use log::{debug, info, warn};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use crate::protocol::{
    ControlPacket, UiEvent, VideoMessage, CONTROL_PORT, HANDSHAKE_ACCEPTED, HANDSHAKE_REJECTED,
    MAX_VIDEO_PACKET_LEN, PACKET_H264_NAL, PACKET_RESOLUTION_CHANGE, PACKET_SPS_PPS, VIDEO_PORT,
};

/// Sends a VideoMessage into a bounded channel, dropping stale non-SPS frames if full
/// so latency never accumulates when decoding falls behind.
fn send_video_dropping_stale(tx: &Sender<VideoMessage>, msg: VideoMessage) {
    match tx.try_send(msg) {
        Ok(()) => {}
        Err(TrySendError::Full(VideoMessage::NalFrame(_))) => {
            // Drop stale NAL frame when decoder queue is saturated
            debug!("Dropped stale H.264 NAL frame to preserve low latency");
        }
        Err(TrySendError::Full(important)) => {
            // Important control/SPS/resolution messages should not be silently dropped
            let _ = tx.send(important);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

pub async fn run_video_server(
    expected_pin: String,
    video_tx: Sender<VideoMessage>,
    ui_tx: Sender<UiEvent>,
    wakeup: Arc<Notify>,
) {
    let bind_addr = format!("0.0.0.0:{}", VIDEO_PORT);
    let listener = match TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            warn!("Failed to bind video TCP listener on {}: {}", bind_addr, e);
            return;
        }
    };
    info!("Video TCP server listening on {}", bind_addr);

    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) => {
                warn!("Video accept error: {}", e);
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };

        if let Err(e) = stream.set_nodelay(true) {
            warn!("Failed to set TCP_NODELAY on video socket: {}", e);
        }

        info!("Incoming video connection from {}", peer);
        handle_video_client(stream, peer.to_string(), &expected_pin, &video_tx, &ui_tx, &wakeup)
            .await;

        let _ = video_tx.send(VideoMessage::Disconnected);
        let _ = ui_tx.send(UiEvent::VideoDisconnected);
        wakeup.notify_one();
        info!("Video session ended ({}); ready for next connection", peer);
    }
}

async fn handle_video_client(
    mut stream: TcpStream,
    peer: String,
    expected_pin: &str,
    video_tx: &Sender<VideoMessage>,
    ui_tx: &Sender<UiEvent>,
    wakeup: &Arc<Notify>,
) {
    // 1. Handshake: 4-byte ASCII PIN + u16 BE width + u16 BE height
    let mut handshake = [0u8; 8];
    if let Err(e) = stream.read_exact(&mut handshake).await {
        warn!("Video handshake read failed from {}: {}", peer, e);
        return;
    }

    let pin_str = std::str::from_utf8(&handshake[0..4]).unwrap_or("");
    if pin_str != expected_pin {
        warn!("Rejected video client {}: invalid PIN '{}'", peer, pin_str);
        let _ = stream.write_all(&[HANDSHAKE_REJECTED]).await;
        return;
    }

    let width = u16::from_be_bytes([handshake[4], handshake[5]]) as u32;
    let height = u16::from_be_bytes([handshake[6], handshake[7]]) as u32;
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        warn!("Rejected video client {}: invalid resolution {}x{}", peer, width, height);
        let _ = stream.write_all(&[HANDSHAKE_REJECTED]).await;
        return;
    }

    if let Err(e) = stream.write_all(&[HANDSHAKE_ACCEPTED]).await {
        warn!("Failed to send handshake ACK to {}: {}", peer, e);
        return;
    }

    info!("Video client {} paired ({}x{})", peer, width, height);
    let _ = video_tx.send(VideoMessage::Connected {
        width,
        height,
        peer: peer.clone(),
    });
    let _ = ui_tx.send(UiEvent::VideoConnected {
        width,
        height,
        peer: peer.clone(),
    });
    wakeup.notify_one();

    // 2. Framed packet loop: [u32 BE length][u8 type][payload bytes]
    let mut header = [0u8; 5];
    loop {
        if let Err(e) = stream.read_exact(&mut header).await {
            info!("Video stream closed by {} ({})", peer, e);
            return;
        }

        let payload_len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let packet_type = header[4];

        if payload_len == 0 || payload_len > MAX_VIDEO_PACKET_LEN {
            warn!(
                "Invalid video packet length {} (type 0x{:02X}) from {}; closing session",
                payload_len, packet_type, peer
            );
            return;
        }

        let mut payload = vec![0u8; payload_len];
        if let Err(e) = stream.read_exact(&mut payload).await {
            info!("Video payload read interrupted from {} ({})", peer, e);
            return;
        }

        match packet_type {
            PACKET_SPS_PPS => {
                send_video_dropping_stale(video_tx, VideoMessage::SpsPps(payload));
            }
            PACKET_H264_NAL => {
                send_video_dropping_stale(video_tx, VideoMessage::NalFrame(payload));
            }
            PACKET_RESOLUTION_CHANGE => {
                if payload.len() >= 4 {
                    let new_w = u16::from_be_bytes([payload[0], payload[1]]) as u32;
                    let new_h = u16::from_be_bytes([payload[2], payload[3]]) as u32;
                    if new_w > 0 && new_h > 0 && new_w <= 8192 && new_h <= 8192 {
                        info!("Phone rotated to {}x{}", new_w, new_h);
                        let _ = video_tx.send(VideoMessage::ResolutionChanged {
                            width: new_w,
                            height: new_h,
                        });
                        let _ = ui_tx.send(UiEvent::VideoConnected {
                            width: new_w,
                            height: new_h,
                            peer: peer.clone(),
                        });
                        wakeup.notify_one();
                    }
                }
            }
            other => {
                debug!("Ignoring unknown video packet type 0x{:02X}", other);
            }
        }
    }
}

pub async fn run_control_server(
    expected_pin: String,
    control_rx: Receiver<ControlPacket>,
    ui_tx: Sender<UiEvent>,
    wakeup: Arc<Notify>,
) {
    let bind_addr = format!("0.0.0.0:{}", CONTROL_PORT);
    let listener = match TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            warn!("Failed to bind control TCP listener on {}: {}", bind_addr, e);
            return;
        }
    };
    info!("Control TCP server listening on {}", bind_addr);

    // Bridge crossbeam Receiver -> tokio mpsc so writes are fully async
    let (async_tx, mut async_rx) = tokio::sync::mpsc::channel::<ControlPacket>(128);
    std::thread::Builder::new()
        .name("control-bridge".into())
        .spawn(move || {
            while let Ok(pkt) = control_rx.recv() {
                if async_tx.blocking_send(pkt).is_err() {
                    break;
                }
            }
        })
        .expect("failed to spawn control bridge thread");

    loop {
        // Drain any stale queued input events while no phone is connected
        while async_rx.try_recv().is_ok() {}

        let (mut stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) => {
                warn!("Control accept error: {}", e);
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };

        if let Err(e) = stream.set_nodelay(true) {
            warn!("Failed to set TCP_NODELAY on control socket: {}", e);
        }

        // Verify 4-byte PIN handshake
        let mut pin_buf = [0u8; 4];
        if let Err(e) = stream.read_exact(&mut pin_buf).await {
            warn!("Control handshake read failed from {}: {}", peer, e);
            continue;
        }
        let pin_str = std::str::from_utf8(&pin_buf).unwrap_or("");
        if pin_str != expected_pin {
            warn!("Rejected control client {}: invalid PIN", peer);
            let _ = stream.write_all(&[HANDSHAKE_REJECTED]).await;
            continue;
        }
        if let Err(e) = stream.write_all(&[HANDSHAKE_ACCEPTED]).await {
            warn!("Failed to ACK control client {}: {}", peer, e);
            continue;
        }

        info!("Control channel connected from {}", peer);
        let _ = ui_tx.send(UiEvent::ControlConnected {
            peer: peer.to_string(),
        });
        wakeup.notify_one();

        let (mut rd, mut wr) = stream.into_split();
        let mut eof_buf = [0u8; 16];

        loop {
            tokio::select! {
                maybe_pkt = async_rx.recv() => {
                    match maybe_pkt {
                        Some(pkt) => {
                            let bytes = pkt.encode();
                            if let Err(e) = wr.write_all(&bytes).await {
                                info!("Control write failed ({}): {}", peer, e);
                                break;
                            }
                        }
                        None => return,
                    }
                }
                read_res = rd.read(&mut eof_buf) => {
                    match read_res {
                        Ok(0) => {
                            info!("Control client {} disconnected cleanly", peer);
                            break;
                        }
                        Ok(_) => {
                            // Ignore any keepalive bytes from phone
                        }
                        Err(e) => {
                            info!("Control client {} read error: {}", peer, e);
                            break;
                        }
                    }
                }
            }
        }

        let _ = ui_tx.send(UiEvent::ControlDisconnected);
        wakeup.notify_one();
    }
}

