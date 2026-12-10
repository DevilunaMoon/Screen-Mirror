use crossbeam_channel::{Receiver, Sender, TrySendError};
use log::{debug, info, warn};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use winit::event_loop::EventLoopProxy;

use crate::protocol::{DecodedFrame, VideoMessage};

/// Spawns the dedicated H.264 decoding thread.
/// Decodes incoming NAL units via bundled OpenH264, converts YUV420p -> RGBA,
/// drops any stale queued frame, and immediately wakes the GPU render thread.
pub fn spawn_decoder_thread(
    video_rx: Receiver<VideoMessage>,
    frame_tx: Sender<DecodedFrame>,
    frame_rx_drain: Receiver<DecodedFrame>,
    render_wakeup: EventLoopProxy<()>,
) {
    std::thread::Builder::new()
        .name("h264-decoder".into())
        .spawn(move || {
            let mut decoder = match Decoder::new() {
                Ok(d) => d,
                Err(e) => {
                    warn!("Failed to initialize OpenH264 decoder: {:?}", e);
                    return;
                }
            };
            let mut cached_sps_pps: Option<Vec<u8>> = None;
            let mut rgba_scratch: Vec<u8> = Vec::new();

            info!("H.264 decoder thread started (OpenH264 bundled, zero-backlog mode)");

            while let Ok(msg) = video_rx.recv() {
                match msg {
                    VideoMessage::Connected { width, height, peer } => {
                        info!("Decoder resetting for new stream {} ({}x{})", peer, width, height);
                        cached_sps_pps = None;
                        while frame_rx_drain.try_recv().is_ok() {}
                        if let Ok(fresh) = Decoder::new() {
                            decoder = fresh;
                        }
                        let _ = render_wakeup.send_event(());
                    }
                    VideoMessage::ResolutionChanged { width, height } => {
                        info!("Decoder resetting for rotation ({}x{})", width, height);
                        cached_sps_pps = None;
                        while frame_rx_drain.try_recv().is_ok() {}
                        if let Ok(fresh) = Decoder::new() {
                            decoder = fresh;
                        }
                        let _ = render_wakeup.send_event(());
                    }
                    VideoMessage::Disconnected => {
                        cached_sps_pps = None;
                        while frame_rx_drain.try_recv().is_ok() {}
                        let _ = render_wakeup.send_event(());
                    }
                    VideoMessage::SpsPps(config) => {
                        cached_sps_pps = Some(config.clone());
                        if let Err(e) = decoder.decode(&config) {
                            debug!("SPS/PPS prime notice: {:?}", e);
                        }
                    }
                    VideoMessage::NalFrame(nal) => {
                        if let Err(e) = decode_and_publish(
                            &mut decoder,
                            &nal,
                            &mut rgba_scratch,
                            &frame_tx,
                            &frame_rx_drain,
                            &render_wakeup,
                        ) {
                            debug!("Frame decode error (re-priming SPS/PPS): {:?}", e);
                            if let Some(ref sps) = cached_sps_pps {
                                let _ = decoder.decode(sps);
                                let _ = decode_and_publish(
                                    &mut decoder,
                                    &nal,
                                    &mut rgba_scratch,
                                    &frame_tx,
                                    &frame_rx_drain,
                                    &render_wakeup,
                                );
                            }
                        }
                    }
                }
            }
        })
        .expect("failed to spawn H.264 decoder thread");
}

fn decode_and_publish(
    decoder: &mut Decoder,
    nal: &[u8],
    rgba_scratch: &mut Vec<u8>,
    frame_tx: &Sender<DecodedFrame>,
    frame_rx_drain: &Receiver<DecodedFrame>,
    render_wakeup: &EventLoopProxy<()>,
) -> Result<(), openh264::Error> {
    if let Some(yuv) = decoder.decode(nal)? {
        let (w, h) = yuv.dimensions();
        if w == 0 || h == 0 {
            return Ok(());
        }
        let byte_len = w * h * 4;
        rgba_scratch.resize(byte_len, 255);
        yuv.write_rgba8(rgba_scratch);

        let frame = DecodedFrame {
            width: w as u32,
            height: h as u32,
            rgba: rgba_scratch.clone(),
        };

        // Drain any stale unread frame so the renderer always receives only the latest image
        match frame_tx.try_send(frame) {
            Ok(()) => {}
            Err(TrySendError::Full(newest)) => {
                while frame_rx_drain.try_recv().is_ok() {}
                let _ = frame_tx.try_send(newest);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }

        // Immediately wake the winit event loop so there is zero polling delay
        let _ = render_wakeup.send_event(());
    }
    Ok(())
}
