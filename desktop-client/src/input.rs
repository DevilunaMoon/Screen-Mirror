use crossbeam_channel::Sender;
use log::debug;
use winit::event::{ElementState, KeyEvent, Modifiers, MouseButton, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

use crate::protocol::{
    ControlPacket, ACTION_DOWN, ACTION_MOVE, ACTION_UP, SYSTEM_BACK, SYSTEM_HOME, SYSTEM_RECENTS,
};

/// Active letterboxed video viewport rectangle inside the physical window (in physical pixels)
#[derive(Debug, Clone, Copy)]
pub struct ViewportRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl ViewportRect {
    /// Computes an aspect-ratio-preserving centered viewport inside `win_w x win_h`
    pub fn fit(win_w: u32, win_h: u32, content_w: u32, content_h: u32) -> Self {
        let ww = win_w.max(1) as f32;
        let wh = win_h.max(1) as f32;
        let cw = content_w.max(1) as f32;
        let ch = content_h.max(1) as f32;

        let win_aspect = ww / wh;
        let content_aspect = cw / ch;

        if win_aspect > content_aspect {
            let h = wh;
            let w = h * content_aspect;
            Self {
                x: (ww - w) * 0.5,
                y: 0.0,
                width: w,
                height: h,
            }
        } else {
            let w = ww;
            let h = w / content_aspect;
            Self {
                x: 0.0,
                y: (wh - h) * 0.5,
                width: w,
                height: h,
            }
        }
    }

    /// Maps window physical coordinates `(px, py)` into normalized `(0.0..=1.0, 0.0..=1.0)`
    /// strictly within the active video viewport. Returns `None` if outside the viewport.
    pub fn normalize(&self, px: f64, py: f64) -> Option<(f32, f32)> {
        let x = px as f32;
        let y = py as f32;
        if x < self.x || x > self.x + self.width || y < self.y || y > self.y + self.height {
            return None;
        }
        let nx = ((x - self.x) / self.width.max(1.0)).clamp(0.0, 1.0);
        let ny = ((y - self.y) / self.height.max(1.0)).clamp(0.0, 1.0);
        Some((nx, ny))
    }

    /// Clamps window physical coordinates to the active video viewport (used while dragging)
    pub fn normalize_clamped(&self, px: f64, py: f64) -> (f32, f32) {
        let nx = (((px as f32) - self.x) / self.width.max(1.0)).clamp(0.0, 1.0);
        let ny = (((py as f32) - self.y) / self.height.max(1.0)).clamp(0.0, 1.0);
        (nx, ny)
    }
}

pub struct InputController {
    control_tx: Sender<ControlPacket>,
    cursor_px: (f64, f64),
    left_pressed: bool,
    modifiers: Modifiers,
}

impl InputController {
    pub fn new(control_tx: Sender<ControlPacket>) -> Self {
        Self {
            control_tx,
            cursor_px: (0.0, 0.0),
            left_pressed: false,
            modifiers: Modifiers::default(),
        }
    }

    fn send(&self, pkt: ControlPacket) {
        let _ = self.control_tx.try_send(pkt);
    }

    pub fn on_modifiers_changed(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
    }

    pub fn on_cursor_moved(&mut self, x: f64, y: f64, viewport: ViewportRect, streaming: bool) {
        self.cursor_px = (x, y);
        if streaming && self.left_pressed {
            let (nx, ny) = viewport.normalize_clamped(x, y);
            self.send(ControlPacket::touch(ACTION_MOVE, nx, ny));
        }
    }

    pub fn on_mouse_input(
        &mut self,
        state: ElementState,
        button: MouseButton,
        viewport: ViewportRect,
        streaming: bool,
    ) {
        if !streaming {
            return;
        }

        match button {
            MouseButton::Left => match state {
                ElementState::Pressed => {
                    if let Some((nx, ny)) = viewport.normalize(self.cursor_px.0, self.cursor_px.1) {
                        self.left_pressed = true;
                        self.send(ControlPacket::touch(ACTION_DOWN, nx, ny));
                    }
                }
                ElementState::Released => {
                    if self.left_pressed {
                        self.left_pressed = false;
                        let (nx, ny) =
                            viewport.normalize_clamped(self.cursor_px.0, self.cursor_px.1);
                        self.send(ControlPacket::touch(ACTION_UP, nx, ny));
                    }
                }
            },
            MouseButton::Right if state == ElementState::Pressed => {
                self.send(ControlPacket::system_action(SYSTEM_BACK));
            }
            MouseButton::Middle if state == ElementState::Pressed => {
                self.send(ControlPacket::system_action(SYSTEM_HOME));
            }
            _ => {}
        }
    }

    /// Maps mouse wheel ticks to a smooth vertical swipe gesture anchored at cursor X
    pub fn on_mouse_wheel(&mut self, delta: MouseScrollDelta, viewport: ViewportRect, streaming: bool) {
        if !streaming {
            return;
        }
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(pos) => (pos.y as f32) / 40.0,
        };
        if dy.abs() < 0.05 {
            return;
        }

        let (cx, cy) = viewport.normalize_clamped(self.cursor_px.0, self.cursor_px.1);
        let swipe_span = (dy.abs() * 0.14).clamp(0.08, 0.35);
        let start_y = cy.clamp(0.2, 0.8);
        let end_y = if dy > 0.0 {
            (start_y + swipe_span).clamp(0.05, 0.95)
        } else {
            (start_y - swipe_span).clamp(0.05, 0.95)
        };

        let tx = self.control_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.try_send(ControlPacket::touch(ACTION_DOWN, cx, start_y));
            const STEPS: usize = 5;
            for i in 1..=STEPS {
                std::thread::sleep(std::time::Duration::from_millis(12));
                let t = i as f32 / STEPS as f32;
                let y = start_y + (end_y - start_y) * t;
                let _ = tx.try_send(ControlPacket::touch(ACTION_MOVE, cx, y));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            let _ = tx.try_send(ControlPacket::touch(ACTION_UP, cx, end_y));
        });
    }

    pub fn on_keyboard_input(&mut self, event: &KeyEvent, streaming: bool) {
        if !streaming || event.state != ElementState::Pressed {
            return;
        }

        // Ctrl+V -> Send laptop clipboard text to Android
        if self.modifiers.state().control_key() {
            if matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if let Ok(text) = cb.get_text() {
                        if !text.is_empty() {
                            debug!("Syncing {} clipboard chars to Android", text.len());
                            self.send(ControlPacket::clipboard_text(&text));
                        }
                    }
                }
                return;
            }
        }

        // System shortcut keys
        match event.logical_key {
            Key::Named(NamedKey::Escape) | Key::Named(NamedKey::F1) => {
                self.send(ControlPacket::system_action(SYSTEM_BACK));
                return;
            }
            Key::Named(NamedKey::F2) => {
                self.send(ControlPacket::system_action(SYSTEM_HOME));
                return;
            }
            Key::Named(NamedKey::F3) => {
                self.send(ControlPacket::system_action(SYSTEM_RECENTS));
                return;
            }
            _ => {}
        }

        if let Some(android_code) = map_key_to_android_keycode(event) {
            self.send(ControlPacket::key(ACTION_DOWN, android_code));
            self.send(ControlPacket::key(ACTION_UP, android_code));
        }
    }
}

/// Maps winit keys to Android `android.view.KeyEvent` keycodes
fn map_key_to_android_keycode(event: &KeyEvent) -> Option<u32> {
    if let Key::Named(named) = event.logical_key {
        return match named {
            NamedKey::Enter => Some(66),      // KEYCODE_ENTER
            NamedKey::Backspace => Some(67),  // KEYCODE_DEL
            NamedKey::Delete => Some(112),    // KEYCODE_FORWARD_DEL
            NamedKey::Tab => Some(61),        // KEYCODE_TAB
            NamedKey::Space => Some(62),      // KEYCODE_SPACE
            NamedKey::ArrowUp => Some(19),    // KEYCODE_DPAD_UP
            NamedKey::ArrowDown => Some(20),  // KEYCODE_DPAD_DOWN
            NamedKey::ArrowLeft => Some(21),  // KEYCODE_DPAD_LEFT
            NamedKey::ArrowRight => Some(22), // KEYCODE_DPAD_RIGHT
            NamedKey::Home => Some(122),      // KEYCODE_MOVE_HOME
            NamedKey::End => Some(123),       // KEYCODE_MOVE_END
            _ => None,
        };
    }

    if let PhysicalKey::Code(code) = event.physical_key {
        return match code {
            KeyCode::Digit0 => Some(7),
            KeyCode::Digit1 => Some(8),
            KeyCode::Digit2 => Some(9),
            KeyCode::Digit3 => Some(10),
            KeyCode::Digit4 => Some(11),
            KeyCode::Digit5 => Some(12),
            KeyCode::Digit6 => Some(13),
            KeyCode::Digit7 => Some(14),
            KeyCode::Digit8 => Some(15),
            KeyCode::Digit9 => Some(16),
            KeyCode::KeyA => Some(29),
            KeyCode::KeyB => Some(30),
            KeyCode::KeyC => Some(31),
            KeyCode::KeyD => Some(32),
            KeyCode::KeyE => Some(33),
            KeyCode::KeyF => Some(34),
            KeyCode::KeyG => Some(35),
            KeyCode::KeyH => Some(36),
            KeyCode::KeyI => Some(37),
            KeyCode::KeyJ => Some(38),
            KeyCode::KeyK => Some(39),
            KeyCode::KeyL => Some(40),
            KeyCode::KeyM => Some(41),
            KeyCode::KeyN => Some(42),
            KeyCode::KeyO => Some(43),
            KeyCode::KeyP => Some(44),
            KeyCode::KeyQ => Some(45),
            KeyCode::KeyR => Some(46),
            KeyCode::KeyS => Some(47),
            KeyCode::KeyT => Some(48),
            KeyCode::KeyU => Some(49),
            KeyCode::KeyV => Some(50),
            KeyCode::KeyW => Some(51),
            KeyCode::KeyX => Some(52),
            KeyCode::KeyY => Some(53),
            KeyCode::KeyZ => Some(54),
            KeyCode::Comma => Some(55),
            KeyCode::Period => Some(56),
            KeyCode::Minus => Some(69),
            KeyCode::Equal => Some(70),
            KeyCode::BracketLeft => Some(71),
            KeyCode::BracketRight => Some(72),
            KeyCode::Backslash => Some(73),
            KeyCode::Semicolon => Some(74),
            KeyCode::Quote => Some(75),
            KeyCode::Slash => Some(76),
            _ => None,
        };
    }

    None
}

