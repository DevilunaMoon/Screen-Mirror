mod decoder;
mod discovery;
mod input;
mod network;
mod pairing_ui;
mod protocol;

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::bounded;
use log::{info, warn};
use pixels::{Pixels, SurfaceTexture};
use tokio::sync::Notify;
use winit::dpi::LogicalSize;
use winit::event::{Event, WindowEvent};
use winit::event_loop::{ControlFlow, EventLoop};
use winit::window::WindowBuilder;

use crate::decoder::spawn_decoder_thread;
use crate::discovery::{
    build_pairing_info, print_console_pairing_banner, run_udp_discovery_beacon,
    start_mdns_advertiser,
};
use crate::input::{InputController, ViewportRect};
use crate::network::{run_control_server, run_video_server};
use crate::pairing_ui::{render_pairing_screen, PAIRING_HEIGHT, PAIRING_WIDTH};
use crate::protocol::{ControlPacket, DecodedFrame, UiEvent, VideoMessage};

fn compute_target_window_size(phone_w: u32, phone_h: u32) -> (u32, u32) {
    let pw = phone_w.max(1) as f64;
    let ph = phone_h.max(1) as f64;
    let aspect = pw / ph;

    // Fit comfortably on a standard 1080p laptop screen while preserving exact aspect ratio
    if ph >= pw {
        let target_h = 820.0_f64.min(ph);
        let target_w = (target_h * aspect).round().max(260.0);
        (target_w as u32, target_h as u32)
    } else {
        let target_w = 1120.0_f64.min(pw);
        let target_h = (target_w / aspect).round().max(260.0);
        (target_w as u32, target_h as u32)
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let pairing_info = build_pairing_info();
    print_console_pairing_banner(&pairing_info);

    // Keep mDNS service registration alive for the lifetime of the app
    let _mdns_guard = start_mdns_advertiser(&pairing_info);

    // Bounded channels:
    // - video_tx/rx: capacity 8 for NAL units (network drops stale frames if decoder lags)
    // - frame_tx/rx: capacity 1 for latest decoded RGBA frame (decoder drops stale frames if UI lags)
    // - control_tx/rx: capacity 64 for immediate low-latency input packets
    let (video_tx, video_rx) = bounded::<VideoMessage>(8);
    let (frame_tx, frame_rx) = bounded::<DecodedFrame>(1);
    let (control_tx, control_rx) = bounded::<ControlPacket>(64);
    let (ui_tx, ui_rx) = bounded::<UiEvent>(32);

    // Spawn dedicated H.264 decoder thread
    spawn_decoder_thread(video_rx, frame_tx, frame_rx.clone());

    // Spawn dedicated Tokio async networking thread
    let net_pin = pairing_info.pin.clone();
    let net_info = pairing_info.clone();
    let wakeup = Arc::new(Notify::new());
    let wakeup_net = wakeup.clone();
    std::thread::Builder::new()
        .name("network-runtime".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("failed to build Tokio runtime");

            rt.block_on(async move {
                let udp_handle = tokio::spawn(run_udp_discovery_beacon(net_info));
                let video_handle = tokio::spawn(run_video_server(
                    net_pin.clone(),
                    video_tx,
                    ui_tx.clone(),
                    wakeup_net.clone(),
                ));
                let control_handle = tokio::spawn(run_control_server(
                    net_pin,
                    control_rx,
                    ui_tx,
                    wakeup_net,
                ));
                let _ = tokio::join!(udp_handle, video_handle, control_handle);
            });
        })
        .expect("failed to spawn network runtime thread");

    // Pre-render the pairing screen RGBA image
    let pairing_rgba = render_pairing_screen(&pairing_info);

    // Build GPU window via winit + pixels
    let event_loop = EventLoop::new().expect("failed to create event loop");
    let window = WindowBuilder::new()
        .with_title(format!(
            "Screen Mirror — {} | PIN: {}",
            pairing_info.lan_ip, pairing_info.pin
        ))
        .with_inner_size(LogicalSize::new(PAIRING_WIDTH, PAIRING_HEIGHT))
        .with_min_inner_size(LogicalSize::new(320, 320))
        .build(&event_loop)
        .expect("failed to create window");

    let initial_size = window.inner_size();
    let surface_texture =
        SurfaceTexture::new(initial_size.width.max(1), initial_size.height.max(1), &window);
    let mut pixels = Pixels::new(PAIRING_WIDTH, PAIRING_HEIGHT, surface_texture)
        .expect("failed to initialize GPU pixel surface");
    pixels.clear_color(pixels::wgpu::Color {
        r: 0.04,
        g: 0.06,
        b: 0.11,
        a: 1.0,
    });
    pixels.frame_mut().copy_from_slice(&pairing_rgba);

    let mut streaming = false;
    let mut control_connected = false;
    let mut content_w = PAIRING_WIDTH;
    let mut content_h = PAIRING_HEIGHT;
    let mut surface_w = initial_size.width.max(1);
    let mut surface_h = initial_size.height.max(1);
    let mut peer_label = String::new();
    let mut input = InputController::new(control_tx);

    let update_title = |win: &winit::window::Window,
                        is_streaming: bool,
                        has_ctrl: bool,
                        peer: &str,
                        info: &discovery::PairingInfo| {
        if is_streaming {
            let ctrl_badge = if has_ctrl {
                "Remote Control ON"
            } else {
                "View Only"
            };
            win.set_title(&format!("Screen Mirror — {} [{}]", peer, ctrl_badge));
        } else {
            win.set_title(&format!(
                "Screen Mirror — {} | PIN: {}",
                info.lan_ip, info.pin
            ));
        }
    };

    let _ = event_loop.run(|event, elwt| {
        elwt.set_control_flow(ControlFlow::WaitUntil(
            std::time::Instant::now() + Duration::from_millis(8),
        ));

        match event {
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    info!("Window closed; shutting down Screen Mirror");
                    elwt.exit();
                }
                WindowEvent::Resized(new_size) => {
                    if new_size.width > 0 && new_size.height > 0 {
                        surface_w = new_size.width;
                        surface_h = new_size.height;
                        if let Err(e) = pixels.resize_surface(surface_w, surface_h) {
                            warn!("Surface resize error: {}", e);
                        }
                        window.request_redraw();
                    }
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    let sz = window.inner_size();
                    if sz.width > 0 && sz.height > 0 {
                        surface_w = sz.width;
                        surface_h = sz.height;
                        let _ = pixels.resize_surface(surface_w, surface_h);
                        window.request_redraw();
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    let vp = ViewportRect::fit(surface_w, surface_h, content_w, content_h);
                    input.on_cursor_moved(position.x, position.y, vp, streaming);
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    let vp = ViewportRect::fit(surface_w, surface_h, content_w, content_h);
                    input.on_mouse_input(state, button, vp, streaming);
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let vp = ViewportRect::fit(surface_w, surface_h, content_w, content_h);
                    input.on_mouse_wheel(delta, vp, streaming);
                }
                WindowEvent::ModifiersChanged(mods) => {
                    input.on_modifiers_changed(mods);
                }
                WindowEvent::KeyboardInput { event, .. } => {
                    input.on_keyboard_input(&event, streaming);
                }
                WindowEvent::RedrawRequested => {
                    if let Err(e) = pixels.render() {
                        warn!("GPU render error: {}", e);
                    }
                }
                _ => {}
            },
            Event::AboutToWait => {
                let mut needs_redraw = false;

                // Process UI status events (connect/disconnect/rotation)
                while let Ok(ui_evt) = ui_rx.try_recv() {
                    match ui_evt {
                        UiEvent::VideoConnected { width, height, peer } => {
                            streaming = true;
                            peer_label = peer;
                            let (tw, th) = compute_target_window_size(width, height);
                            let _ = window.request_inner_size(LogicalSize::new(tw, th));
                            update_title(&window, streaming, control_connected, &peer_label, &pairing_info);
                        }
                        UiEvent::VideoDisconnected => {
                            streaming = false;
                            peer_label.clear();
                            content_w = PAIRING_WIDTH;
                            content_h = PAIRING_HEIGHT;
                            if let Err(e) = pixels.resize_buffer(PAIRING_WIDTH, PAIRING_HEIGHT) {
                                warn!("Failed to restore pairing buffer: {}", e);
                            } else {
                                pixels.frame_mut().copy_from_slice(&pairing_rgba);
                            }
                            let _ = window.request_inner_size(LogicalSize::new(
                                PAIRING_WIDTH,
                                PAIRING_HEIGHT,
                            ));
                            update_title(&window, streaming, control_connected, &peer_label, &pairing_info);
                            needs_redraw = true;
                        }
                        UiEvent::ControlConnected { .. } => {
                            control_connected = true;
                            update_title(&window, streaming, control_connected, &peer_label, &pairing_info);
                        }
                        UiEvent::ControlDisconnected => {
                            control_connected = false;
                            update_title(&window, streaming, control_connected, &peer_label, &pairing_info);
                        }
                    }
                }

                // Drain to the freshest decoded frame (zero backlog)
                let mut latest_frame: Option<DecodedFrame> = None;
                while let Ok(f) = frame_rx.try_recv() {
                    latest_frame = Some(f);
                }

                if let Some(frame) = latest_frame {
                    if streaming {
                        if frame.width != content_w || frame.height != content_h {
                            content_w = frame.width;
                            content_h = frame.height;
                            if let Err(e) = pixels.resize_buffer(content_w, content_h) {
                                warn!("Buffer resize error ({}x{}): {}", content_w, content_h, e);
                            } else {
                                let (tw, th) = compute_target_window_size(content_w, content_h);
                                let _ = window.request_inner_size(LogicalSize::new(tw, th));
                            }
                        }
                        let dst = pixels.frame_mut();
                        if dst.len() == frame.rgba.len() {
                            dst.copy_from_slice(&frame.rgba);
                            needs_redraw = true;
                        }
                    }
                }

                if needs_redraw {
                    window.request_redraw();
                }
            }
            _ => {}
        }
    });
}

