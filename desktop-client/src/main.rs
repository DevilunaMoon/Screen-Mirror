mod decoder;
mod discovery;
mod input;
mod network;
mod pairing_ui;
mod protocol;
mod updater;

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::bounded;
use log::{info, warn};
use pixels::{Pixels, SurfaceTexture};
use tokio::sync::Notify;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
use winit::event::{ElementState, Event, WindowEvent};
use winit::event_loop::{ControlFlow, EventLoopBuilder};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowBuilder};

use crate::decoder::spawn_decoder_thread;
use crate::discovery::{
    build_pairing_info, print_console_pairing_banner, run_udp_discovery_beacon,
    start_mdns_advertiser,
};
use crate::input::{InputController, ViewportRect};
use crate::network::{run_control_server, run_video_server};
use crate::pairing_ui::{render_pairing_screen, PAIRING_HEIGHT, PAIRING_WIDTH};
use crate::protocol::{ControlPacket, DecodedFrame, UiEvent, VideoMessage};

/// Computes the ideal logical window size and centered monitor position for the phone's
/// exact aspect ratio:
/// - Portrait (`height > width`): 82% of the active monitor's logical height
/// - Landscape (`width > height`): 80% of the active monitor's logical width
fn compute_monitor_fit(
    window: &Window,
    phone_w: u32,
    phone_h: u32,
) -> (LogicalSize<f64>, Option<LogicalPosition<f64>>) {
    let pw = phone_w.max(1) as f64;
    let ph = phone_h.max(1) as f64;
    let aspect = pw / ph;

    let monitor = window
        .current_monitor()
        .or_else(|| window.primary_monitor());

    let (mon_x, mon_y, mon_w, mon_h) = if let Some(m) = monitor {
        let sf = m.scale_factor();
        let sz = m.size().to_logical::<f64>(sf);
        let pos = m.position().to_logical::<f64>(sf);
        (pos.x, pos.y, sz.width.max(640.0), sz.height.max(480.0))
    } else {
        (0.0, 0.0, 1920.0, 1080.0)
    };

    let (mut target_w, mut target_h) = if ph >= pw {
        // Portrait: 82% of monitor logical height
        let h = (mon_h * 0.82).max(320.0);
        let w = h * aspect;
        (w, h)
    } else {
        // Landscape: 80% of monitor logical width
        let w = (mon_w * 0.80).max(320.0);
        let h = w / aspect;
        (w, h)
    };

    // Guard against clipping on unusually narrow or ultrawide monitors while keeping exact aspect ratio
    let max_w = mon_w * 0.92;
    let max_h = mon_h * 0.88;
    if target_w > max_w {
        target_w = max_w;
        target_h = target_w / aspect;
    }
    if target_h > max_h {
        target_h = max_h;
        target_w = target_h * aspect;
    }

    let target_w = target_w.round().max(200.0);
    let target_h = target_h.round().max(200.0);

    let center_x = (mon_x + (mon_w - target_w) * 0.5).max(mon_x);
    let center_y = (mon_y + (mon_h - target_h) * 0.5).max(mon_y);

    (
        LogicalSize::new(target_w, target_h),
        Some(LogicalPosition::new(center_x, center_y)),
    )
}

/// Unmaximizes, snaps the window to the exact phone aspect ratio, and centers it on screen.
fn snap_window_to_phone(window: &Window, phone_w: u32, phone_h: u32) -> PhysicalSize<u32> {
    window.set_maximized(false);
    let (logical_size, center_pos) = compute_monitor_fit(window, phone_w, phone_h);
    let _ = window.request_inner_size(logical_size);
    if let Some(pos) = center_pos {
        window.set_outer_position(pos);
    }
    let sf = window.scale_factor();
    logical_size.to_physical::<u32>(sf)
}

/// Computes an aspect-ratio-locked physical window size during manual user resizing
/// so gray/black sidebars never appear.
fn lock_manual_resize(
    new_w: u32,
    new_h: u32,
    prev_w: u32,
    prev_h: u32,
    content_w: u32,
    content_h: u32,
) -> Option<PhysicalSize<u32>> {
    if new_w == 0 || new_h == 0 || content_w == 0 || content_h == 0 {
        return None;
    }
    let aspect = content_w as f64 / content_h as f64;
    let dw = (new_w as i64 - prev_w as i64).abs();
    let dh = (new_h as i64 - prev_h as i64).abs();

    let (locked_w, locked_h) = if dw >= dh {
        let w = new_w.max(200);
        let h = ((w as f64) / aspect).round().max(200.0) as u32;
        (w, h)
    } else {
        let h = new_h.max(200);
        let w = ((h as f64) * aspect).round().max(200.0) as u32;
        (w, h)
    };

    if (locked_w as i64 - new_w as i64).abs() <= 2 && (locked_h as i64 - new_h as i64).abs() <= 2 {
        None
    } else {
        Some(PhysicalSize::new(locked_w, locked_h))
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // Remove any leftover *.old binary from a previous self-update
    updater::cleanup_old_binary();

    let pairing_info = build_pairing_info();
    print_console_pairing_banner(&pairing_info);

    // Keep mDNS service registration alive for the lifetime of the app
    let _mdns_guard = start_mdns_advertiser(&pairing_info);

    // Build winit event loop with user-event wakeup so decoded frames render with zero polling delay
    let event_loop = EventLoopBuilder::<()>::with_user_event()
        .build()
        .expect("failed to create event loop");
    let render_wakeup = event_loop.create_proxy();

    // Bounded channels:
    // - video_tx/rx: capacity 8 for NAL units (network drops stale frames if decoder lags)
    // - frame_tx/rx: capacity 1 for latest decoded RGBA frame (decoder drops stale frames if UI lags)
    // - control_tx/rx: capacity 64 for immediate low-latency input packets
    let (video_tx, video_rx) = bounded::<VideoMessage>(8);
    let (frame_tx, frame_rx) = bounded::<DecodedFrame>(1);
    let (control_tx, control_rx) = bounded::<ControlPacket>(64);
    let (ui_tx, ui_rx) = bounded::<UiEvent>(32);

    // Spawn dedicated H.264 decoder thread
    spawn_decoder_thread(video_rx, frame_tx, frame_rx.clone(), render_wakeup.clone());

    // Spawn non-blocking GitHub Release update checker
    updater::spawn_update_checker(ui_tx.clone(), render_wakeup.clone());

    // Spawn dedicated Tokio async networking thread
    let net_pin = pairing_info.pin.clone();
    let net_info = pairing_info.clone();
    let ui_tx_net = ui_tx.clone();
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
                    ui_tx_net.clone(),
                    wakeup_net.clone(),
                ));
                let control_handle = tokio::spawn(run_control_server(
                    net_pin,
                    control_rx,
                    ui_tx_net,
                    wakeup_net,
                ));
                let _ = tokio::join!(udp_handle, video_handle, control_handle);
            });
        })
        .expect("failed to spawn network runtime thread");

    // Pre-render the pairing screen RGBA image
    let pairing_rgba = render_pairing_screen(&pairing_info);

    let window = WindowBuilder::new()
        .with_title(format!(
            "Screen Mirror — {} | PIN: {}",
            pairing_info.lan_ip, pairing_info.pin
        ))
        .with_inner_size(LogicalSize::new(PAIRING_WIDTH, PAIRING_HEIGHT))
        .with_min_inner_size(LogicalSize::new(200, 200))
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
    let mut last_snap_size: Option<PhysicalSize<u32>> = None;
    let mut peer_label = String::new();
    let mut available_update: Option<(String, String)> = None;
    let mut update_status: Option<String> = None;
    let mut update_in_progress = false;
    let mut input = InputController::new(control_tx);

    let update_title = |win: &Window,
                        is_streaming: bool,
                        has_ctrl: bool,
                        peer: &str,
                        info: &discovery::PairingInfo,
                        avail: &Option<(String, String)>,
                        status: &Option<String>| {
        let base = if is_streaming {
            let ctrl_badge = if has_ctrl {
                "Remote Control ON"
            } else {
                "View Only"
            };
            format!("Screen Mirror — {} [{}]", peer, ctrl_badge)
        } else {
            format!("Screen Mirror — {} | PIN: {}", info.lan_ip, info.pin)
        };

        if let Some(st) = status {
            win.set_title(&format!("{} [{}]", base, st));
        } else if let Some((ver, _)) = avail {
            win.set_title(&format!(
                "{} [Update Available: {} — Press U to Update Now]",
                base, ver
            ));
        } else {
            win.set_title(&base);
        }
    };

    let _ = event_loop.run(|event, elwt| {
        elwt.set_control_flow(ControlFlow::WaitUntil(
            std::time::Instant::now() + Duration::from_millis(8),
        ));

        match event {
            Event::UserEvent(()) => {
                // Woken immediately by decoder thread; AboutToWait will drain and render
            }
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    info!("Window closed; shutting down Screen Mirror");
                    elwt.exit();
                }
                WindowEvent::Resized(new_size) => {
                    if new_size.width > 0 && new_size.height > 0 {
                        let prev_w = surface_w;
                        let prev_h = surface_h;
                        surface_w = new_size.width;
                        surface_h = new_size.height;

                        if let Err(e) = pixels.resize_surface(surface_w, surface_h) {
                            warn!("Surface resize error: {}", e);
                        }

                        // Lock aspect ratio on manual resize while streaming so sidebars never appear
                        let is_self_snap = last_snap_size.map_or(false, |s| {
                            (s.width as i64 - surface_w as i64).abs() <= 2
                                && (s.height as i64 - surface_h as i64).abs() <= 2
                        });
                        if is_self_snap {
                            last_snap_size = None;
                        } else if streaming && !window.is_maximized() {
                            if let Some(locked) = lock_manual_resize(
                                surface_w, surface_h, prev_w, prev_h, content_w, content_h,
                            ) {
                                last_snap_size = Some(locked);
                                let _ = window.request_inner_size(locked);
                            }
                        } else if streaming && window.is_maximized() {
                            // Unmaximize back to exact phone aspect ratio
                            let snapped = snap_window_to_phone(&window, content_w, content_h);
                            last_snap_size = Some(snapped);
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
                        if streaming {
                            let snapped = snap_window_to_phone(&window, content_w, content_h);
                            last_snap_size = Some(snapped);
                        }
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
                    // Trigger self-update when 'U' is pressed on pairing screen (or anytime when available and not streaming)
                    if event.state == ElementState::Pressed
                        && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyU))
                        && !streaming
                        && !update_in_progress
                    {
                        if let Some((ver, url)) = available_update.clone() {
                            update_in_progress = true;
                            update_status = Some(format!("Downloading {}...", ver));
                            update_title(
                                &window,
                                streaming,
                                control_connected,
                                &peer_label,
                                &pairing_info,
                                &available_update,
                                &update_status,
                            );
                            updater::spawn_self_update(
                                ver,
                                url,
                                ui_tx.clone(),
                                render_wakeup.clone(),
                            );
                            return;
                        }
                    }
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

                // Process UI status events (connect / disconnect / rotation)
                while let Ok(ui_evt) = ui_rx.try_recv() {
                    match ui_evt {
                        UiEvent::VideoConnected { width, height, peer } => {
                            streaming = true;
                            peer_label = peer;
                            content_w = width;
                            content_h = height;
                            if let Err(e) = pixels.resize_buffer(content_w, content_h) {
                                warn!("Buffer resize error ({}x{}): {}", content_w, content_h, e);
                            }
                            let snapped = snap_window_to_phone(&window, content_w, content_h);
                            last_snap_size = Some(snapped);
                            let sz = window.inner_size();
                            if sz.width > 0 && sz.height > 0 {
                                surface_w = sz.width;
                                surface_h = sz.height;
                                let _ = pixels.resize_surface(surface_w, surface_h);
                            }
                            update_title(
                                &window,
                                streaming,
                                control_connected,
                                &peer_label,
                                &pairing_info,
                                &available_update,
                                &update_status,
                            );
                            needs_redraw = true;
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
                            window.set_maximized(false);
                            last_snap_size = None;
                            let _ = window.request_inner_size(LogicalSize::new(
                                PAIRING_WIDTH,
                                PAIRING_HEIGHT,
                            ));
                            update_title(
                                &window,
                                streaming,
                                control_connected,
                                &peer_label,
                                &pairing_info,
                                &available_update,
                                &update_status,
                            );
                            needs_redraw = true;
                        }
                        UiEvent::ControlConnected { peer } => {
                            info!("Remote control active from {}", peer);
                            control_connected = true;
                            update_title(
                                &window,
                                streaming,
                                control_connected,
                                &peer_label,
                                &pairing_info,
                                &available_update,
                                &update_status,
                            );
                        }
                        UiEvent::ControlDisconnected => {
                            control_connected = false;
                            update_title(
                                &window,
                                streaming,
                                control_connected,
                                &peer_label,
                                &pairing_info,
                                &available_update,
                                &update_status,
                            );
                        }
                        UiEvent::UpdateAvailable { version, download_url } => {
                            available_update = Some((version, download_url));
                            update_title(
                                &window,
                                streaming,
                                control_connected,
                                &peer_label,
                                &pairing_info,
                                &available_update,
                                &update_status,
                            );
                        }
                        UiEvent::UpdateStatus(msg) => {
                            update_status = Some(msg);
                            update_title(
                                &window,
                                streaming,
                                control_connected,
                                &peer_label,
                                &pairing_info,
                                &available_update,
                                &update_status,
                            );
                        }
                        UiEvent::UpdateReadyToExit => {
                            info!("Exiting old version after launching updated Screen Mirror");
                            elwt.exit();
                        }
                    }
                }

                // Drain ALL queued unread frames from the decoder channel before drawing
                // so GPU rendering never falls behind real-time
                let mut latest_frame: Option<DecodedFrame> = None;
                while let Ok(newer) = frame_rx.try_recv() {
                    latest_frame = Some(newer);
                }

                if let Some(frame) = latest_frame {
                    if streaming {
                        if frame.width != content_w || frame.height != content_h {
                            content_w = frame.width;
                            content_h = frame.height;
                            if let Err(e) = pixels.resize_buffer(content_w, content_h) {
                                warn!("Buffer resize error ({}x{}): {}", content_w, content_h, e);
                            } else {
                                let snapped = snap_window_to_phone(&window, content_w, content_h);
                                last_snap_size = Some(snapped);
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
