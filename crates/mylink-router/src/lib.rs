//! Pure, OS-agnostic and network-agnostic routing state machine for Windows -> macOS control.
//!
//! - Synchronous fast-path: `on_local_event(&mut self, ev)` returns `Disposition` in nanoseconds
//!   with zero I/O or blocking locks.
//! - Side effects are buffered as `RouterOutput` items drained by the caller.

use std::collections::{HashMap, HashSet};

use mylink_core::{
    CaptureMode, CapturedEvent, DesktopGeometry, Disposition, EdgeSide, InputEvent, KeyCode,
    KeyMapPreset, MouseButton, Point,
};
use mylink_protocol::WireMessage;

/// Configuration for the Windows Host router.
#[derive(Clone, Debug)]
pub struct RouterConfig {
    /// Which edge of the Windows virtual desktop leads to macOS.
    pub mac_edge: EdgeSide,
    /// Modifier key mapping preset when sending keys to macOS.
    pub keymap: KeyMapPreset,
    /// Pointer speed multiplier applied when moving on macOS (1.0 = auto scale by display height ratio).
    pub pointer_speed: f64,
    /// Scroll speed multiplier when sending wheel events to macOS.
    pub scroll_speed: f64,
    /// Outward pixels required at the edge before crossing (reduces accidental edge jumps).
    pub edge_resistance_px: f64,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            mac_edge: EdgeSide::Right,
            keymap: KeyMapPreset::CtrlAsCmd,
            pointer_speed: 1.0,
            scroll_speed: 1.0,
            edge_resistance_px: 6.0,
        }
    }
}

/// Side effects produced by the router for the runtime to execute asynchronously.
#[derive(Clone, Debug, PartialEq)]
pub enum RouterOutput {
    /// Switch local Windows capture mode (hide/park vs restore cursor).
    SetCaptureMode {
        mode: CaptureMode,
        /// When returning to `Local`, warp the Windows cursor to this coordinate.
        warp_to: Option<Point>,
    },
    /// Send a protocol frame to the connected macOS receiver.
    Send(WireMessage),
    /// Focus status notification for logging / UI.
    FocusChanged { remote: bool, epoch: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyRoute {
    Local,
    Remote(KeyCode),
}

/// Pure routing state machine owned by the Windows Host.
#[derive(Debug)]
pub struct HostRouter {
    cfg: RouterConfig,
    win_geom: DesktopGeometry,
    mac_geom: Option<DesktopGeometry>,
    connected: bool,
    remote_focus: bool,
    epoch: u64,
    /// Tracked cursor position on macOS while `remote_focus == true`.
    remote_cursor: Point,
    /// Accumulated outward push against the crossing edge (for edge resistance).
    edge_push_acc: f64,
    /// Track currently pressed physical keys on Windows and where their DOWN was routed.
    pressed_keys: HashMap<KeyCode, KeyRoute>,
    /// Track physical modifier/normal keys currently down (for emergency hotkey detection).
    physical_down: HashSet<KeyCode>,
    /// Track currently pressed mouse buttons and whether they belong to Remote.
    pressed_buttons: HashMap<MouseButton, bool>,
    /// Buffered outputs to be drained by the runtime.
    outputs: Vec<RouterOutput>,
}

impl HostRouter {
    pub fn new(cfg: RouterConfig, win_geom: DesktopGeometry) -> Self {
        Self {
            cfg,
            win_geom,
            mac_geom: None,
            connected: false,
            remote_focus: false,
            epoch: 0,
            remote_cursor: Point::default(),
            edge_push_acc: 0.0,
            pressed_keys: HashMap::new(),
            physical_down: HashSet::new(),
            pressed_buttons: HashMap::new(),
            outputs: Vec::new(),
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote_focus
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn remote_cursor(&self) -> Point {
        self.remote_cursor
    }

    pub fn drain_outputs(&mut self) -> Vec<RouterOutput> {
        std::mem::take(&mut self.outputs)
    }

    pub fn update_windows_geometry(&mut self, geom: DesktopGeometry) {
        self.win_geom = geom;
    }

    pub fn on_peer_connected(&mut self, mac_geom: DesktopGeometry) {
        self.mac_geom = Some(mac_geom);
        self.connected = true;
        self.edge_push_acc = 0.0;
    }

    pub fn update_mac_geometry(&mut self, mac_geom: DesktopGeometry) {
        self.mac_geom = Some(mac_geom);
        if self.remote_focus {
            if let Some(ref g) = self.mac_geom {
                self.remote_cursor = g.clamp_to_nearest_display(self.remote_cursor);
            }
        }
    }

    /// Called when the QUIC link drops or heartbeat times out.
    /// Immediately reclaims local Windows control and clears remote state.
    pub fn on_peer_disconnected(&mut self) {
        self.connected = false;
        self.mac_geom = None;
        self.edge_push_acc = 0.0;
        if self.remote_focus {
            let return_pos = self.win_geom.primary_bounds().center();
            self.force_local(Some(return_pos), false);
        }
    }

    /// Toggle focus programmatically (e.g., via shortcut).
    pub fn toggle_focus(&mut self) {
        if !self.connected {
            return;
        }
        if self.remote_focus {
            let return_pos = self.map_mac_to_win_return(self.remote_cursor);
            self.leave_remote(return_pos);
        } else if let Some(ref mac) = self.mac_geom {
            let entry = mac.primary_bounds().center();
            self.enter_remote(entry);
        }
    }

    /// Synchronous hook callback handler. Must stay allocation-light and non-blocking.
    pub fn on_local_event(&mut self, captured: &CapturedEvent) -> Disposition {
        match captured.event {
            InputEvent::Key { code, pressed } => self.handle_key(code, pressed),
            InputEvent::Button { button, pressed } => self.handle_button(button, pressed),
            InputEvent::Scroll { dx, dy } => self.handle_scroll(dx, dy),
            InputEvent::PointerDelta { dx, dy } => {
                self.handle_pointer(dx, dy, captured.cursor)
            }
        }
    }

    fn handle_key(&mut self, code: KeyCode, pressed: bool) -> Disposition {
        if pressed {
            self.physical_down.insert(code);
        } else {
            self.physical_down.remove(&code);
        }

        // Emergency escape chord: Ctrl + Alt + Shift + Esc -> always reclaim local control!
        if pressed && code == KeyCode::ESCAPE && self.is_emergency_modifiers_held() {
            if self.remote_focus {
                let return_pos = self.win_geom.primary_bounds().center();
                self.leave_remote(return_pos);
            }
            return Disposition::Swallow;
        }

        // Quick focus toggle chord: Ctrl + Alt + Shift + Tab (handy when edge crossing is blocked)
        if pressed && code == KeyCode::keyboard(0x2B) && self.is_emergency_modifiers_held() {
            self.toggle_focus();
            return Disposition::Swallow;
        }

        if pressed {
            // Key repeat or fresh down: preserve original DOWN destination to prevent stuck keys.
            if let Some(&route) = self.pressed_keys.get(&code) {
                return match route {
                    KeyRoute::Local => Disposition::Pass,
                    KeyRoute::Remote(mapped) => {
                        self.outputs.push(RouterOutput::Send(WireMessage::Key {
                            epoch: self.epoch,
                            code: mapped,
                            pressed: true,
                        }));
                        Disposition::Swallow
                    }
                };
            }

            if self.remote_focus && self.connected {
                let mapped = map_key_win_to_mac(self.cfg.keymap, code);
                self.pressed_keys.insert(code, KeyRoute::Remote(mapped));
                self.outputs.push(RouterOutput::Send(WireMessage::Key {
                    epoch: self.epoch,
                    code: mapped,
                    pressed: true,
                }));
                Disposition::Swallow
            } else {
                self.pressed_keys.insert(code, KeyRoute::Local);
                Disposition::Pass
            }
        } else {
            // Key UP: always deliver to the same device that received Key DOWN!
            match self.pressed_keys.remove(&code) {
                Some(KeyRoute::Remote(mapped)) => {
                    if self.connected {
                        self.outputs.push(RouterOutput::Send(WireMessage::Key {
                            epoch: self.epoch,
                            code: mapped,
                            pressed: false,
                        }));
                    }
                    Disposition::Swallow
                }
                Some(KeyRoute::Local) | None => Disposition::Pass,
            }
        }
    }

    fn handle_button(&mut self, button: MouseButton, pressed: bool) -> Disposition {
        if pressed {
            if self.remote_focus && self.connected {
                self.pressed_buttons.insert(button, true);
                self.outputs.push(RouterOutput::Send(WireMessage::Button {
                    epoch: self.epoch,
                    button,
                    pressed: true,
                }));
                Disposition::Swallow
            } else {
                self.pressed_buttons.insert(button, false);
                Disposition::Pass
            }
        } else {
            let was_remote = self.pressed_buttons.remove(&button).unwrap_or(false);
            if was_remote {
                if self.connected {
                    self.outputs.push(RouterOutput::Send(WireMessage::Button {
                        epoch: self.epoch,
                        button,
                        pressed: false,
                    }));
                }
                Disposition::Swallow
            } else {
                Disposition::Pass
            }
        }
    }

    fn handle_scroll(&mut self, dx: f64, dy: f64) -> Disposition {
        if self.remote_focus && self.connected {
            self.outputs.push(RouterOutput::Send(WireMessage::Scroll {
                epoch: self.epoch,
                dx: dx * self.cfg.scroll_speed,
                dy: dy * self.cfg.scroll_speed,
            }));
            Disposition::Swallow
        } else {
            Disposition::Pass
        }
    }

    fn handle_pointer(&mut self, dx: f64, dy: f64, cursor: Option<Point>) -> Disposition {
        if !self.connected {
            return Disposition::Pass;
        }

        if !self.remote_focus {
            // Block edge crossing while any local mouse button is held (e.g., dragging a window).
            if self.pressed_buttons.values().any(|&is_remote| !is_remote) {
                self.edge_push_acc = 0.0;
                return Disposition::Pass;
            }

            let Some(pos) = cursor else {
                return Disposition::Pass;
            };

            let u = self.win_geom.union_bounds();
            let (at_edge, outward) = match self.cfg.mac_edge {
                EdgeSide::Right => (pos.x >= u.right() - 2.0, dx),
                EdgeSide::Left => (pos.x <= u.left() + 1.0, -dx),
                EdgeSide::Top => (pos.y <= u.top() + 1.0, -dy),
                EdgeSide::Bottom => (pos.y >= u.bottom() - 2.0, dy),
            };

            if at_edge && outward > 0.0 {
                self.edge_push_acc += outward;
                if self.edge_push_acc >= self.cfg.edge_resistance_px {
                    let entry = self.map_win_to_mac_entry(pos);
                    self.enter_remote(entry);
                    return Disposition::Swallow;
                }
            } else if !at_edge {
                self.edge_push_acc = 0.0;
            }
            Disposition::Pass
        } else {
            // Currently controlling macOS: integrate scaled delta on macOS geometry.
            let Some(ref mac) = self.mac_geom else {
                return Disposition::Swallow;
            };

            let scale = self.effective_pointer_scale(mac);
            let sdx = dx * scale;
            let sdy = dy * scale;
            let raw_next = Point::new(self.remote_cursor.x + sdx, self.remote_cursor.y + sdy);
            let mac_union = mac.union_bounds();
            let return_edge = self.cfg.mac_edge.opposite();

            // Do not cross back while dragging on macOS (any remote mouse button held).
            let any_remote_button = self.pressed_buttons.values().any(|&is_remote| is_remote);
            let crossed_back = if any_remote_button {
                false
            } else {
                match return_edge {
                    EdgeSide::Left => raw_next.x < mac_union.left() && sdx < 0.0,
                    EdgeSide::Right => raw_next.x >= mac_union.right() && sdx > 0.0,
                    EdgeSide::Top => raw_next.y < mac_union.top() && sdy < 0.0,
                    EdgeSide::Bottom => raw_next.y >= mac_union.bottom() && sdy > 0.0,
                }
            };

            if crossed_back {
                let overshoot = match return_edge {
                    EdgeSide::Left => mac_union.left() - raw_next.x,
                    EdgeSide::Right => raw_next.x - mac_union.right(),
                    EdgeSide::Top => mac_union.top() - raw_next.y,
                    EdgeSide::Bottom => raw_next.y - mac_union.bottom(),
                };
                self.edge_push_acc += overshoot.max(1.0);
                if self.edge_push_acc >= self.cfg.edge_resistance_px * scale.max(0.5) {
                    let return_pos = self.map_mac_to_win_return(self.remote_cursor);
                    self.leave_remote(return_pos);
                    return Disposition::Swallow;
                }
            } else {
                self.edge_push_acc = 0.0;
            }

            let clamped = mac.clamp_to_nearest_display(raw_next);
            self.remote_cursor = clamped;
            self.outputs.push(RouterOutput::Send(WireMessage::PointerMove {
                epoch: self.epoch,
                x: clamped.x,
                y: clamped.y,
                dx: sdx,
                dy: sdy,
            }));
            Disposition::Swallow
        }
    }

    fn enter_remote(&mut self, entry: Point) {
        self.epoch += 1;
        self.remote_focus = true;
        self.edge_push_acc = 0.0;
        self.remote_cursor = entry;

        self.outputs.push(RouterOutput::SetCaptureMode {
            mode: CaptureMode::Remote,
            warp_to: None,
        });
        self.outputs.push(RouterOutput::Send(WireMessage::FocusEnter {
            epoch: self.epoch,
            x: entry.x,
            y: entry.y,
        }));
        self.outputs.push(RouterOutput::FocusChanged {
            remote: true,
            epoch: self.epoch,
        });
    }

    fn leave_remote(&mut self, return_pos: Point) {
        self.force_local(Some(return_pos), true);
    }

    fn force_local(&mut self, warp_to: Option<Point>, notify_peer: bool) {
        self.epoch += 1;
        self.remote_focus = false;
        self.edge_push_acc = 0.0;

        // Release any remotely held keys/buttons on the receiver to prevent stuck keys.
        if notify_peer && self.connected {
            let remote_keys: Vec<KeyCode> = self
                .pressed_keys
                .values()
                .filter_map(|r| match r {
                    KeyRoute::Remote(k) => Some(*k),
                    KeyRoute::Local => None,
                })
                .collect();
            for code in remote_keys {
                self.outputs.push(RouterOutput::Send(WireMessage::Key {
                    epoch: self.epoch,
                    code,
                    pressed: false,
                }));
            }
            let remote_buttons: Vec<MouseButton> = self
                .pressed_buttons
                .iter()
                .filter_map(|(&b, &is_remote)| is_remote.then_some(b))
                .collect();
            for button in remote_buttons {
                self.outputs.push(RouterOutput::Send(WireMessage::Button {
                    epoch: self.epoch,
                    button,
                    pressed: false,
                }));
            }
            self.outputs.push(RouterOutput::Send(WireMessage::FocusLeave {
                epoch: self.epoch,
            }));
        }

        // Remove remote-routed records so subsequent physical releases pass harmlessly.
        self.pressed_keys
            .retain(|_, route| matches!(route, KeyRoute::Local));
        self.pressed_buttons.retain(|_, is_remote| !*is_remote);

        self.outputs.push(RouterOutput::SetCaptureMode {
            mode: CaptureMode::Local,
            warp_to,
        });
        self.outputs.push(RouterOutput::FocusChanged {
            remote: false,
            epoch: self.epoch,
        });
    }

    fn effective_pointer_scale(&self, mac: &DesktopGeometry) -> f64 {
        let win_h = self.win_geom.primary_bounds().h.max(1.0);
        let mac_h = mac.primary_bounds().h.max(1.0);
        (mac_h / win_h) * self.cfg.pointer_speed
    }

    fn map_win_to_mac_entry(&self, win_pos: Point) -> Point {
        let Some(ref mac) = self.mac_geom else {
            return Point::default();
        };
        let wu = self.win_geom.union_bounds();
        let mu = mac.union_bounds();

        let p = match self.cfg.mac_edge {
            EdgeSide::Right => {
                let ratio = ((win_pos.y - wu.top()) / wu.h.max(1.0)).clamp(0.0, 1.0);
                Point::new(mu.left() + 1.0, mu.top() + ratio * mu.h)
            }
            EdgeSide::Left => {
                let ratio = ((win_pos.y - wu.top()) / wu.h.max(1.0)).clamp(0.0, 1.0);
                Point::new(mu.right() - 2.0, mu.top() + ratio * mu.h)
            }
            EdgeSide::Top => {
                let ratio = ((win_pos.x - wu.left()) / wu.w.max(1.0)).clamp(0.0, 1.0);
                Point::new(mu.left() + ratio * mu.w, mu.bottom() - 2.0)
            }
            EdgeSide::Bottom => {
                let ratio = ((win_pos.x - wu.left()) / wu.w.max(1.0)).clamp(0.0, 1.0);
                Point::new(mu.left() + ratio * mu.w, mu.top() + 1.0)
            }
        };
        mac.clamp_to_nearest_display(p)
    }

    fn map_mac_to_win_return(&self, mac_pos: Point) -> Point {
        let wu = self.win_geom.union_bounds();
        let mu = self
            .mac_geom
            .as_ref()
            .map(|g| g.union_bounds())
            .unwrap_or(wu);

        let p = match self.cfg.mac_edge {
            EdgeSide::Right => {
                let ratio = ((mac_pos.y - mu.top()) / mu.h.max(1.0)).clamp(0.0, 1.0);
                Point::new(wu.right() - 4.0, wu.top() + ratio * wu.h)
            }
            EdgeSide::Left => {
                let ratio = ((mac_pos.y - mu.top()) / mu.h.max(1.0)).clamp(0.0, 1.0);
                Point::new(wu.left() + 4.0, wu.top() + ratio * wu.h)
            }
            EdgeSide::Top => {
                let ratio = ((mac_pos.x - mu.left()) / mu.w.max(1.0)).clamp(0.0, 1.0);
                Point::new(wu.left() + ratio * wu.w, wu.top() + 4.0)
            }
            EdgeSide::Bottom => {
                let ratio = ((mac_pos.x - mu.left()) / mu.w.max(1.0)).clamp(0.0, 1.0);
                Point::new(wu.left() + ratio * wu.w, wu.bottom() - 4.0)
            }
        };
        self.win_geom.clamp_to_nearest_display(p)
    }

    fn is_emergency_modifiers_held(&self) -> bool {
        let ctrl = self.physical_down.contains(&KeyCode::LEFT_CTRL)
            || self.physical_down.contains(&KeyCode::RIGHT_CTRL);
        let alt = self.physical_down.contains(&KeyCode::LEFT_ALT)
            || self.physical_down.contains(&KeyCode::RIGHT_ALT);
        let shift = self.physical_down.contains(&KeyCode::LEFT_SHIFT)
            || self.physical_down.contains(&KeyCode::RIGHT_SHIFT);
        ctrl && alt && shift
    }
}

/// Maps a Windows physical HID key to the target macOS HID key according to user preset.
pub fn map_key_win_to_mac(preset: KeyMapPreset, code: KeyCode) -> KeyCode {
    match preset {
        KeyMapPreset::CtrlAsCmd => match code {
            KeyCode::LEFT_CTRL => KeyCode::LEFT_GUI,
            KeyCode::RIGHT_CTRL => KeyCode::RIGHT_GUI,
            KeyCode::LEFT_GUI => KeyCode::LEFT_CTRL,
            KeyCode::RIGHT_GUI => KeyCode::RIGHT_CTRL,
            other => other,
        },
        KeyMapPreset::AltAsCmd => match code {
            KeyCode::LEFT_ALT => KeyCode::LEFT_GUI,
            KeyCode::RIGHT_ALT => KeyCode::RIGHT_GUI,
            KeyCode::LEFT_GUI => KeyCode::LEFT_ALT,
            KeyCode::RIGHT_GUI => KeyCode::RIGHT_ALT,
            other => other,
        },
        KeyMapPreset::Physical => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mylink_core::{DisplayInfo, Rect};

    fn test_geoms() -> (DesktopGeometry, DesktopGeometry) {
        let win = DesktopGeometry::new(vec![DisplayInfo {
            id: "win-1".into(),
            name: "Win 1440p".into(),
            bounds: Rect::new(0.0, 0.0, 2560.0, 1440.0),
            scale_factor: 1.5,
            is_primary: true,
        }]);
        let mac = DesktopGeometry::new(vec![DisplayInfo {
            id: "mac-1".into(),
            name: "MacBook".into(),
            bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
            scale_factor: 2.0,
            is_primary: true,
        }]);
        (win, mac)
    }

    #[test]
    fn crosses_right_edge_and_returns_cleanly() {
        let (win, mac) = test_geoms();
        let mut router = HostRouter::new(
            RouterConfig {
                mac_edge: EdgeSide::Right,
                edge_resistance_px: 4.0,
                ..Default::default()
            },
            win,
        );
        router.on_peer_connected(mac);

        // Moving inside Windows passes locally.
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta { dx: 10.0, dy: 0.0 },
            cursor: Some(Point::new(1000.0, 720.0)),
        });
        assert_eq!(d, Disposition::Pass);
        assert!(!router.is_remote());

        // Pushing past right edge crosses to macOS.
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta { dx: 8.0, dy: 0.0 },
            cursor: Some(Point::new(2559.0, 720.0)),
        });
        assert_eq!(d, Disposition::Swallow);
        assert!(router.is_remote());
        let outs = router.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            RouterOutput::SetCaptureMode {
                mode: CaptureMode::Remote,
                ..
            }
        )));
        assert!(outs.iter().any(|o| matches!(
            o,
            RouterOutput::Send(WireMessage::FocusEnter { y, .. }) if (*y - 491.0).abs() < 2.0
        )));

        // Move inside macOS.
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta { dx: 100.0, dy: 20.0 },
            cursor: None,
        });
        assert_eq!(d, Disposition::Swallow);
        let _ = router.drain_outputs();
        assert!(router.remote_cursor().x > 50.0);

        // Push back left across macOS left edge -> immediately returns to Windows!
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta { dx: -500.0, dy: 0.0 },
            cursor: None,
        });
        assert_eq!(d, Disposition::Swallow);
        assert!(!router.is_remote());
        let outs = router.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            RouterOutput::Send(WireMessage::FocusLeave { .. })
        )));
        assert!(outs.iter().any(|o| matches!(
            o,
            RouterOutput::SetCaptureMode {
                mode: CaptureMode::Local,
                warp_to: Some(_),
            }
        )));
    }

    #[test]
    fn keymap_and_anti_stuck_keys_on_disconnect() {
        let (win, mac) = test_geoms();
        let mut router = HostRouter::new(
            RouterConfig {
                keymap: KeyMapPreset::CtrlAsCmd,
                edge_resistance_px: 0.0,
                ..Default::default()
            },
            win,
        );
        router.on_peer_connected(mac);
        router.toggle_focus();
        let _ = router.drain_outputs();
        assert!(router.is_remote());

        // Press Left Ctrl on Windows -> should send Left GUI (Command) to macOS.
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::Key {
                code: KeyCode::LEFT_CTRL,
                pressed: true,
            },
            cursor: None,
        });
        assert_eq!(d, Disposition::Swallow);
        let outs = router.drain_outputs();
        assert!(outs.contains(&RouterOutput::Send(WireMessage::Key {
            epoch: router.epoch(),
            code: KeyCode::LEFT_GUI,
            pressed: true,
        })));

        // Press emergency escape chord (Ctrl + Alt + Shift + Esc) -> reclaims Windows & releases held keys!
        for k in [KeyCode::LEFT_ALT, KeyCode::LEFT_SHIFT, KeyCode::ESCAPE] {
            router.on_local_event(&CapturedEvent {
                event: InputEvent::Key {
                    code: k,
                    pressed: true,
                },
                cursor: None,
            });
        }
        assert!(!router.is_remote());
        let outs = router.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            RouterOutput::Send(WireMessage::Key {
                code: KeyCode::LEFT_GUI,
                pressed: false,
                ..
            })
        )));
    }

    #[test]
    fn button_hold_blocks_accidental_edge_return() {
        let (win, mac) = test_geoms();
        let mut router = HostRouter::new(
            RouterConfig {
                edge_resistance_px: 0.0,
                ..Default::default()
            },
            win,
        );
        router.on_peer_connected(mac);
        router.toggle_focus();
        let _ = router.drain_outputs();

        // Hold left button on macOS
        router.on_local_event(&CapturedEvent {
            event: InputEvent::Button {
                button: MouseButton::Left,
                pressed: true,
            },
            cursor: None,
        });
        // Try dragging way past left edge -> must stay on macOS!
        router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta { dx: -5000.0, dy: 0.0 },
            cursor: None,
        });
        assert!(router.is_remote());
    }
}
