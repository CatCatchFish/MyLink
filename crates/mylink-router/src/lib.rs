//! Pure, OS-agnostic and network-agnostic routing state machine for Windows -> macOS control.
//!
//! - Synchronous fast-path: `on_local_event(&mut self, ev)` returns `Disposition` in nanoseconds
//!   with zero I/O or blocking locks.
//! - Side effects are buffered as `RouterOutput` items drained by the caller.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use mylink_core::{
    CaptureMode, CapturedEvent, DesktopGeometry, Disposition, EdgeSide, InputEvent, KeyCode,
    KeyMapPreset, MouseButton, Point, Rect,
};
use mylink_protocol::WireMessage;

#[derive(Default, Debug, Clone)]
struct EdgePush {
    distance: f64,
    last: Option<Instant>,
}

impl EdgePush {
    fn push(
        &mut self,
        outward: f64,
        normal: f64,
        along: f64,
        resistance: f64,
        now: Instant,
    ) -> bool {
        if resistance <= 0. {
            return true;
        }
        if self
            .last
            .is_none_or(|t| now.duration_since(t) > Duration::from_millis(100))
        {
            self.distance = 0.;
        }
        self.last = Some(now);
        // Sliding along the seam should not accumulate tiny outward errors.
        if normal < 8. && along > normal * 2. {
            self.distance = 0.;
            return false;
        }
        self.distance += outward;
        let threshold = if normal < 5. {
            resistance.max(8.)
        } else {
            resistance
        };
        self.distance >= threshold
    }
}

fn axes(edge: EdgeSide, dx: f64, dy: f64) -> (f64, f64) {
    match edge {
        EdgeSide::Left | EdgeSide::Right => (dx.abs(), dy.abs()),
        _ => (dy.abs(), dx.abs()),
    }
}

/// Configuration for the Windows Host router.
#[derive(Clone, Debug)]
pub struct RouterConfig {
    /// Which edge of the Windows virtual desktop leads to macOS.
    pub mac_edge: EdgeSide,
    /// Modifier key mapping preset when sending keys to macOS.
    pub keymap: KeyMapPreset,
    pub mac_function_row: bool,
    /// Pointer speed multiplier applied when moving on macOS (1.0 = auto scale by display height ratio).
    pub pointer_speed: f64,
    /// Scroll speed multiplier when sending wheel events to macOS.
    pub scroll_speed: f64,
    /// Outward pixels required at the edge before crossing (reduces accidental edge jumps).
    pub edge_resistance_px: f64,
    /// Normalized alignment shift of macOS along the shared edge (`-0.85..=0.85`, `0.0` = aligned).
    /// Positive shifts macOS down (for Left/Right edges) or right (for Top/Bottom edges).
    pub edge_offset: f64,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            mac_edge: EdgeSide::Right,
            keymap: KeyMapPreset::CtrlAsCmd,
            mac_function_row: true,
            pointer_speed: 1.0,
            scroll_speed: 1.0,
            edge_resistance_px: 2.0,
            edge_offset: 0.0,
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
    Suppressed,
}

/// Pure routing state machine owned by the Windows Host.
#[derive(Debug)]
pub struct HostRouter {
    cfg: RouterConfig,
    win_geom: DesktopGeometry,
    mac_geom: Option<DesktopGeometry>,
    connected: bool,
    paused: bool,
    remote_focus: bool,
    epoch: u64,
    /// Tracked cursor position on macOS while `remote_focus == true`.
    remote_cursor: Point,
    /// Accumulated outward push against the crossing edge (for edge resistance).
    edge_push: EdgePush,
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
            paused: false,
            remote_focus: false,
            epoch: 0,
            remote_cursor: Point::default(),
            edge_push: EdgePush::default(),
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

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.edge_push = EdgePush::default();
        if paused && self.remote_focus {
            let return_pos = self.map_mac_to_win_return(self.remote_cursor);
            self.leave_remote(return_pos);
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn remote_cursor(&self) -> Point {
        self.remote_cursor
    }

    pub fn config(&self) -> &RouterConfig {
        &self.cfg
    }

    pub fn update_config(&mut self, mut cfg: RouterConfig) {
        cfg.edge_offset = if cfg.edge_offset.is_finite() {
            cfg.edge_offset.clamp(-0.85, 0.85)
        } else {
            0.0
        };
        self.cfg = cfg;
        self.edge_push = EdgePush::default();
    }

    pub fn win_geometry(&self) -> &DesktopGeometry {
        &self.win_geom
    }

    pub fn mac_geometry(&self) -> Option<&DesktopGeometry> {
        self.mac_geom.as_ref()
    }

    pub fn take_outputs(&mut self) -> std::vec::Drain<'_, RouterOutput> {
        self.outputs.drain(..)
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
        self.edge_push = EdgePush::default();
    }

    pub fn update_mac_geometry(&mut self, mac_geom: DesktopGeometry) {
        self.mac_geom = Some(mac_geom);
        if self.remote_focus {
            if let Some(ref g) = self.mac_geom {
                self.remote_cursor = g.clamp_to_nearest_display(self.remote_cursor);
            }
        }
    }

    /// Called when the receiver link drops or heartbeat times out.
    /// Immediately reclaims local Windows control and clears remote state.
    pub fn on_peer_disconnected(&mut self) {
        self.connected = false;
        self.edge_push = EdgePush::default();
        if self.remote_focus {
            let return_pos = self.map_mac_to_win_return(self.remote_cursor);
            self.force_local(Some(return_pos), false);
        }
        self.mac_geom = None;
    }

    /// Toggle focus programmatically (e.g., via shortcut).
    pub fn toggle_focus(&mut self) {
        if !self.connected
            || self.paused
            || (!self.remote_focus && !self.pressed_buttons.is_empty())
        {
            return;
        }
        if self.remote_focus {
            let return_pos = self.map_mac_to_win_return(self.remote_cursor);
            self.leave_remote(return_pos);
        } else if let Some(ref mac) = self.mac_geom {
            let source = self.win_geom.union_bounds();
            let entry = opposite_edge(
                source,
                mac,
                self.cfg.mac_edge,
                source.center(),
                -self.cfg.edge_offset,
            );
            self.enter_remote(entry);
        }
    }

    /// Synchronous hook callback handler. Must stay allocation-light and non-blocking.
    pub fn on_local_event(&mut self, captured: &CapturedEvent) -> Disposition {
        match captured.event {
            InputEvent::Key { code, pressed } => self.handle_key(code, pressed),
            InputEvent::Button { button, pressed } => self.handle_button(button, pressed),
            InputEvent::Scroll { dx, dy } => self.handle_scroll(dx, dy),
            InputEvent::PointerDelta { dx, dy } => self.handle_pointer(dx, dy, captured.cursor),
        }
    }

    fn handle_key(&mut self, code: KeyCode, pressed: bool) -> Disposition {
        if pressed {
            self.physical_down.insert(code);
        } else {
            self.physical_down.remove(&code);
        }

        // Emergency escape chord: Ctrl + Alt + Shift + Esc -> always reclaim local control!
        if pressed
            && !self.pressed_keys.contains_key(&code)
            && code == KeyCode::ESCAPE
            && self.is_emergency_modifiers_held()
        {
            self.pressed_keys.insert(code, KeyRoute::Suppressed);
            if self.remote_focus {
                let return_pos = self.win_geom.primary_bounds().center();
                self.leave_remote(return_pos);
            }
            return Disposition::Swallow;
        }

        // Quick focus toggle chord: Ctrl + Alt + Shift + Tab (handy when edge crossing is blocked)
        if pressed
            && !self.pressed_keys.contains_key(&code)
            && code == KeyCode::keyboard(0x2B)
            && self.is_emergency_modifiers_held()
        {
            self.pressed_keys.insert(code, KeyRoute::Suppressed);
            self.toggle_focus();
            return Disposition::Swallow;
        }

        if pressed {
            // Key repeat or fresh down: preserve original DOWN destination to prevent stuck keys.
            if let Some(&route) = self.pressed_keys.get(&code) {
                return match route {
                    // A held local F-key must stop repeating when focus leaves
                    // Windows. Its eventual release still belongs to Windows.
                    KeyRoute::Local if self.remote_focus && is_function_key(code) => {
                        Disposition::Swallow
                    }
                    KeyRoute::Local => Disposition::Pass,
                    KeyRoute::Suppressed => Disposition::Swallow,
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
                let mapped = if self.cfg.mac_function_row
                    && is_function_key(code)
                    && !self.physical_down.iter().any(|k| k.is_modifier())
                {
                    mac_function(code)
                } else {
                    map_key_win_to_mac(self.cfg.keymap, code)
                };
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
                Some(KeyRoute::Suppressed) => Disposition::Swallow,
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
                if self.connected && self.remote_focus {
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
        if !self.connected || self.paused {
            return Disposition::Pass;
        }

        if !self.remote_focus {
            // Block edge crossing while any local mouse button is held (e.g., dragging a window).
            if !self.pressed_buttons.is_empty() {
                self.edge_push = EdgePush::default();
                return Disposition::Pass;
            }

            let Some(pos) = cursor else {
                return Disposition::Pass;
            };

            let u = self.win_geom.union_bounds();
            let proposed = Point::new(pos.x + dx, pos.y + dy);

            // Only trigger crossing when the proposed cursor step actually crosses
            // past the configured outer boundary of the Windows desktop.
            let outward = match self.cfg.mac_edge {
                EdgeSide::Right if dx > 0.0 => {
                    if pos.x >= u.right() - 1.5 {
                        dx
                    } else {
                        (proposed.x - (u.right() - 1.0)).max(0.0)
                    }
                }
                EdgeSide::Left if dx < 0.0 => {
                    if pos.x <= u.left() + 0.5 {
                        -dx
                    } else {
                        (u.left() - proposed.x).max(0.0)
                    }
                }
                EdgeSide::Top if dy < 0.0 => {
                    if pos.y <= u.top() + 0.5 {
                        -dy
                    } else {
                        (u.top() - proposed.y).max(0.0)
                    }
                }
                EdgeSide::Bottom if dy > 0.0 => {
                    if pos.y >= u.bottom() - 1.5 {
                        dy
                    } else {
                        (proposed.y - (u.bottom() - 1.0)).max(0.0)
                    }
                }
                _ => 0.0,
            };

            if outward > 0.0 {
                let (normal, along) = axes(self.cfg.mac_edge, dx, dy);
                if self.edge_push.push(
                    outward,
                    normal,
                    along,
                    self.cfg.edge_resistance_px,
                    Instant::now(),
                ) {
                    let crossing = edge_intersection(u, self.cfg.mac_edge, pos, proposed);
                    if !self
                        .win_geom
                        .displays
                        .iter()
                        .any(|d| d.bounds.contains(crossing))
                    {
                        self.edge_push = EdgePush::default();
                        return Disposition::Pass;
                    }
                    let entry = opposite_edge(
                        u,
                        self.mac_geom.as_ref().unwrap(),
                        self.cfg.mac_edge,
                        crossing,
                        -self.cfg.edge_offset,
                    );
                    self.enter_remote(entry);
                    return Disposition::Swallow;
                }
            } else {
                self.edge_push = EdgePush::default();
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
            let overshoot = if any_remote_button {
                0.0
            } else {
                match return_edge {
                    EdgeSide::Left if sdx < 0.0 => {
                        if self.remote_cursor.x <= mac_union.left() + 0.5 {
                            -sdx
                        } else {
                            (mac_union.left() - raw_next.x).max(0.0)
                        }
                    }
                    EdgeSide::Right if sdx > 0.0 => {
                        if self.remote_cursor.x >= mac_union.right() - 1.5 {
                            sdx
                        } else {
                            (raw_next.x - (mac_union.right() - 1.0)).max(0.0)
                        }
                    }
                    EdgeSide::Top if sdy < 0.0 => {
                        if self.remote_cursor.y <= mac_union.top() + 0.5 {
                            -sdy
                        } else {
                            (mac_union.top() - raw_next.y).max(0.0)
                        }
                    }
                    EdgeSide::Bottom if sdy > 0.0 => {
                        if self.remote_cursor.y >= mac_union.bottom() - 1.5 {
                            sdy
                        } else {
                            (raw_next.y - (mac_union.bottom() - 1.0)).max(0.0)
                        }
                    }
                    _ => 0.0,
                }
            };

            if overshoot > 0.0 {
                let (normal, along) = axes(return_edge, dx, dy);
                let threshold = self.cfg.edge_resistance_px * scale.max(0.5);
                let crossing =
                    edge_intersection(mac_union, return_edge, self.remote_cursor, raw_next);
                if !mac.displays.iter().any(|d| d.bounds.contains(crossing)) {
                    self.edge_push = EdgePush::default();
                } else if self.edge_push.push(
                    overshoot / scale,
                    normal,
                    along,
                    threshold / scale,
                    Instant::now(),
                ) {
                    // The last sampled point may still be well inside the Mac.
                    // Finish the move at the seam before releasing focus.
                    self.outputs
                        .push(RouterOutput::Send(WireMessage::PointerMove {
                            epoch: self.epoch,
                            x: crossing.x,
                            y: crossing.y,
                            dx: crossing.x - self.remote_cursor.x,
                            dy: crossing.y - self.remote_cursor.y,
                        }));
                    self.remote_cursor = crossing;
                    let return_pos = self.map_mac_to_win_return(crossing);
                    self.leave_remote(return_pos);
                    return Disposition::Swallow;
                }
            } else {
                self.edge_push = EdgePush::default();
            }

            let clamped = mac.clamp_to_nearest_display(raw_next);
            self.remote_cursor = clamped;
            self.outputs
                .push(RouterOutput::Send(WireMessage::PointerMove {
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
        self.edge_push = EdgePush::default();
        self.remote_cursor = entry;

        self.outputs.push(RouterOutput::SetCaptureMode {
            mode: CaptureMode::Remote,
            warp_to: None,
        });
        self.outputs
            .push(RouterOutput::Send(WireMessage::FocusEnter {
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
        self.edge_push = EdgePush::default();

        // FocusLeave releases all remote inputs. Keep swallowing repeats
        // and unmatched releases until the physical key is up.
        if notify_peer && self.connected {
            let epoch = self.epoch - 1;
            for route in self.pressed_keys.values() {
                if let KeyRoute::Remote(code) = route {
                    self.outputs.push(RouterOutput::Send(WireMessage::Key {
                        epoch,
                        code: *code,
                        pressed: false,
                    }));
                }
            }
            for (&button, &remote) in &self.pressed_buttons {
                if remote {
                    self.outputs.push(RouterOutput::Send(WireMessage::Button {
                        epoch,
                        button,
                        pressed: false,
                    }));
                }
            }
            self.outputs
                .push(RouterOutput::Send(WireMessage::FocusLeave {
                    epoch: self.epoch,
                }));
        }
        for route in self.pressed_keys.values_mut() {
            if matches!(route, KeyRoute::Remote(_)) {
                *route = KeyRoute::Suppressed;
            }
        }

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

    fn map_mac_to_win_return(&self, mac_pos: Point) -> Point {
        let mac = self
            .mac_geom
            .as_ref()
            .expect("remote focus requires a peer");
        opposite_edge(
            mac.union_bounds(),
            &self.win_geom,
            self.cfg.mac_edge.opposite(),
            mac_pos,
            self.cfg.edge_offset,
        )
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

// Intersect the actual travel segment with the last addressable pixel.
// Do not carry velocity past the seam: the next hardware sample drives motion.
fn edge_intersection(r: Rect, side: EdgeSide, from: Point, to: Point) -> Point {
    let (start, end, edge) = match side {
        EdgeSide::Left => (from.x, to.x, r.left()),
        EdgeSide::Right => (from.x, to.x, r.right() - 1.),
        EdgeSide::Top => (from.y, to.y, r.top()),
        EdgeSide::Bottom => (from.y, to.y, r.bottom() - 1.),
    };
    let t = if start == end {
        0.
    } else {
        ((edge - start) / (end - start)).clamp(0., 1.)
    };
    r.clamp(match side {
        EdgeSide::Left | EdgeSide::Right => Point::new(edge, from.y + t * (to.y - from.y)),
        _ => Point::new(from.x + t * (to.x - from.x), edge),
    })
}

fn opposite_edge(
    source: Rect,
    dest: &DesktopGeometry,
    side: EdgeSide,
    crossing: Point,
    offset: f64,
) -> Point {
    let d = dest.union_bounds();
    let shift = if offset.is_finite() {
        offset.clamp(-0.85, 0.85)
    } else {
        0.0
    };
    let map = |v: f64, a: f64, len: f64, b: f64, size: f64, delta: f64| {
        let norm = ((v - a) / (len - 1.).max(1.) + delta).clamp(0., 1.);
        b + norm * (size - 1.).max(0.)
    };
    let entry = match side {
        EdgeSide::Left => Point::new(
            d.right() - 1.,
            map(crossing.y, source.top(), source.h, d.top(), d.h, shift),
        ),
        EdgeSide::Right => Point::new(
            d.left(),
            map(crossing.y, source.top(), source.h, d.top(), d.h, shift),
        ),
        EdgeSide::Top => Point::new(
            map(crossing.x, source.left(), source.w, d.left(), d.w, shift),
            d.bottom() - 1.,
        ),
        EdgeSide::Bottom => Point::new(
            map(crossing.x, source.left(), source.w, d.left(), d.w, shift),
            d.top(),
        ),
    };
    // The nearest display in a staggered layout may be on an internal
    // seam. Project only along the selected outer edge, never inward.
    dest.displays
        .iter()
        .map(|display| display.bounds.clamp(entry))
        .filter(|p| match side {
            EdgeSide::Left | EdgeSide::Right => p.x == entry.x,
            EdgeSide::Top | EdgeSide::Bottom => p.y == entry.y,
        })
        .min_by(|a, b| {
            let distance = |p: &Point| (p.x - entry.x).abs() + (p.y - entry.y).abs();
            distance(a).total_cmp(&distance(b))
        })
        .unwrap_or(entry)
}

fn is_function_key(code: KeyCode) -> bool {
    code.page() == KeyCode::PAGE_KEYBOARD && (0x3A..=0x45).contains(&code.usage())
}

fn mac_function(code: KeyCode) -> KeyCode {
    KeyCode::consumer(match code.usage() {
        0x3A => 0x70,
        0x3B => 0x6F, // F1/F2 display brightness
        0x40 => 0xB6,
        0x41 => 0xCD,
        0x42 => 0xB5, // F7..F9 transport
        0x43 => 0xE2,
        0x44 => 0xEA,
        0x45 => 0xE9, // F10..F12 audio
        _ => return code,
    })
}

/// Map physical keys according to the modifier preset.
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
    fn edge_filters_grazing_and_stale_pressure_but_accepts_deliberate_pushes() {
        let now = Instant::now();
        let mut push = EdgePush::default();
        for _ in 0..30 {
            assert!(!push.push(2., 2., 8., 2., now));
        }
        assert!(!push.push(4., 4., 0., 2., now));
        let later = now + Duration::from_millis(150);
        assert!(!push.push(4., 4., 0., 2., later));
        assert!(push.push(4., 4., 0., 2., later));
        assert!(EdgePush::default().push(2., 20., 1., 2., now));
        assert!(EdgePush::default().push(2., 20., 50., 2., now));
        assert!(EdgePush::default().push(1., 1., 10., 0., now));
        assert!(!EdgePush::default().push(10., 20., 1., 12., now));
    }

    #[test]
    fn function_row_follows_focus_and_keeps_chords_and_release_destination() {
        let (win, mac) = test_geoms();
        let mut r = HostRouter::new(RouterConfig::default(), win);
        r.on_peer_connected(mac);
        let f5 = KeyCode::keyboard(0x3e);
        assert_eq!(r.handle_key(f5, true), Disposition::Pass);
        r.toggle_focus();
        assert_eq!(r.handle_key(f5, true), Disposition::Swallow);
        assert_eq!(r.handle_key(f5, false), Disposition::Pass);
        r.drain_outputs();
        for (idx, usage) in [0x70, 0x6f, 0, 0, 0, 0, 0xb6, 0xcd, 0xb5, 0xe2, 0xea, 0xe9]
            .into_iter()
            .enumerate()
        {
            let raw = KeyCode::keyboard(0x3a + idx as u16);
            let expected = if usage == 0 {
                raw
            } else {
                KeyCode::consumer(usage)
            };
            for pressed in [true, false] {
                assert_eq!(r.handle_key(raw, pressed), Disposition::Swallow);
                assert_eq!(
                    r.drain_outputs(),
                    vec![RouterOutput::Send(WireMessage::Key {
                        epoch: r.epoch(),
                        code: expected,
                        pressed
                    })]
                );
            }
        }
        let f12 = KeyCode::keyboard(0x45);
        r.handle_key(KeyCode::LEFT_CTRL, true);
        r.handle_key(f12, true);
        r.handle_key(KeyCode::LEFT_CTRL, false);
        r.handle_key(f12, false);
        assert_eq!(
            r.drain_outputs()
                .iter()
                .filter(|o| matches!(o,RouterOutput::Send(WireMessage::Key{code,..}) if *code==f12))
                .count(),
            2
        );
        r.cfg.mac_function_row = false;
        r.handle_key(f12, true);
        assert!(
            matches!(r.drain_outputs()[0], RouterOutput::Send(WireMessage::Key {code,..}) if code==f12)
        );
        r.toggle_focus();
        assert_eq!(r.handle_key(f12, false), Disposition::Swallow);
        assert_eq!(r.handle_key(f12, true), Disposition::Pass);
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
            event: InputEvent::PointerDelta {
                dx: 100.0,
                dy: 20.0,
            },
            cursor: None,
        });
        assert_eq!(d, Disposition::Swallow);
        let _ = router.drain_outputs();
        assert!(router.remote_cursor().x > 50.0);

        // Push back left across macOS left edge -> immediately returns to Windows!
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta {
                dx: -500.0,
                dy: 0.0,
            },
            cursor: None,
        });
        assert_eq!(d, Disposition::Swallow);
        assert!(!router.is_remote());
        let outs = router.drain_outputs();
        assert!(outs
            .iter()
            .any(|o| matches!(o, RouterOutput::Send(WireMessage::FocusLeave { .. }))));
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
            event: InputEvent::PointerDelta {
                dx: -5000.0,
                dy: 0.0,
            },
            cursor: None,
        });
        assert!(router.is_remote());
    }

    #[test]
    fn fast_swipe_near_left_edge_enters_at_mac_right_edge_and_never_mid_screen() {
        let (win, mac) = test_geoms();
        let mut router = HostRouter::new(
            RouterConfig {
                mac_edge: EdgeSide::Left,
                edge_resistance_px: 2.0,
                ..Default::default()
            },
            win,
        );
        router.on_peer_connected(mac);

        // Fast movement in the middle of Windows screen must NEVER cross.
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta {
                dx: -300.0,
                dy: 0.0,
            },
            cursor: Some(Point::new(800.0, 720.0)),
        });
        assert_eq!(d, Disposition::Pass);
        assert!(!router.is_remote());

        // Fast swipe from x=10 with dx=-20 crosses Left edge smoothly and enters near Mac right edge.
        let d = router.on_local_event(&CapturedEvent {
            event: InputEvent::PointerDelta { dx: -20.0, dy: 0.0 },
            cursor: Some(Point::new(10.0, 720.0)),
        });
        assert_eq!(d, Disposition::Swallow);
        assert!(router.is_remote());
        // Must appear near Mac right edge (1512), never teleported into the middle!
        assert!(
            router.remote_cursor().x > 1480.0 && router.remote_cursor().x <= 1511.0,
            "unexpected mac entry x={}",
            router.remote_cursor().x
        );
    }

    #[test]
    fn hotkey_repeat_and_orphan_releases_stay_suppressed() {
        let (win, mac) = test_geoms();
        let mut router = HostRouter::new(Default::default(), win);
        router.on_peer_connected(mac);
        let key = |code, pressed| CapturedEvent {
            event: InputEvent::Key { code, pressed },
            cursor: None,
        };
        for code in [KeyCode::LEFT_CTRL, KeyCode::LEFT_ALT, KeyCode::LEFT_SHIFT] {
            assert_eq!(router.on_local_event(&key(code, true)), Disposition::Pass);
        }
        let tab = KeyCode::keyboard(0x2B);
        for _ in 0..8 {
            assert_eq!(router.on_local_event(&key(tab, true)), Disposition::Swallow);
            assert!(router.is_remote());
        }
        assert_eq!(
            router.on_local_event(&key(tab, false)),
            Disposition::Swallow
        );
        let a = KeyCode::keyboard(4);
        router.on_local_event(&key(a, true));
        router.on_peer_disconnected();
        assert_eq!(router.on_local_event(&key(a, true)), Disposition::Swallow);
        assert_eq!(router.on_local_event(&key(a, false)), Disposition::Swallow);
        assert_eq!(router.on_local_event(&key(a, true)), Disposition::Pass);
    }

    #[test]
    fn returns_on_all_edges_and_releases_drag_on_escape() {
        for (side, dx, dy) in [
            (EdgeSide::Right, -5000., 0.),
            (EdgeSide::Left, 5000., 0.),
            (EdgeSide::Top, 0., 5000.),
            (EdgeSide::Bottom, 0., -5000.),
        ] {
            let (win, mac) = test_geoms();
            let mut r = HostRouter::new(
                RouterConfig {
                    mac_edge: side,
                    ..Default::default()
                },
                win,
            );
            r.on_peer_connected(mac);
            r.toggle_focus();
            r.on_local_event(&CapturedEvent {
                event: InputEvent::PointerDelta { dx, dy },
                cursor: None,
            });
            assert!(!r.is_remote());
            r.toggle_focus();
            let epoch = r.epoch();
            let button = |pressed| CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Left,
                    pressed,
                },
                cursor: None,
            };
            r.on_local_event(&button(true));
            for code in [
                KeyCode::LEFT_CTRL,
                KeyCode::LEFT_ALT,
                KeyCode::LEFT_SHIFT,
                KeyCode::ESCAPE,
            ] {
                r.on_local_event(&CapturedEvent {
                    event: InputEvent::Key {
                        code,
                        pressed: true,
                    },
                    cursor: None,
                });
            }
            assert!(!r.is_remote());
            assert!(r
                .drain_outputs()
                .contains(&RouterOutput::Send(WireMessage::Button {
                    epoch,
                    button: MouseButton::Left,
                    pressed: false
                })));
            assert_eq!(r.on_local_event(&button(false)), Disposition::Swallow);
            assert!(r.drain_outputs().is_empty());
        }
    }

    #[test]
    fn left_mac_swipe_tracks_diagonal_intersection_in_both_directions() {
        let (mut win, mut mac) = test_geoms();
        win.displays[0].bounds = Rect::new(0., 0., 2560., 1600.);
        mac.displays[0].bounds = Rect::new(0., 0., 1440., 900.);
        let mut r = HostRouter::new(
            RouterConfig {
                mac_edge: EdgeSide::Left,
                ..Default::default()
            },
            win,
        );
        r.on_peer_connected(mac);
        r.on_local_event(&CapturedEvent {
            cursor: Some(Point::new(20., 700.)),
            event: InputEvent::PointerDelta {
                dx: -200.,
                dy: 100.,
            },
        });
        assert_eq!(r.remote_cursor().x, 1439.);
        assert!((r.remote_cursor().y - 710. * 899. / 1599.).abs() < 1e-6);
        r.drain_outputs();
        r.on_local_event(&CapturedEvent {
            cursor: None,
            event: InputEvent::PointerDelta { dx: -100., dy: 0. },
        });
        r.drain_outputs();
        r.on_local_event(&CapturedEvent {
            cursor: None,
            event: InputEvent::PointerDelta { dx: 500., dy: 0. },
        });
        let out = r.drain_outputs();
        assert!(matches!(
            out[0],
            RouterOutput::Send(WireMessage::PointerMove { x: 1439., .. })
        ));
        assert!(matches!(
            out[1],
            RouterOutput::Send(WireMessage::FocusLeave { .. })
        ));
        assert!(out.iter().any(|e| matches!(e,RouterOutput::SetCaptureMode{mode:CaptureMode::Local,warp_to:Some(p)} if p.x==0. && (p.y-710.).abs()<1e-6)));
    }

    #[test]
    fn edge_mapping_preserves_corners_and_negative_origins() {
        let (win, mut mac) = test_geoms();
        mac.displays[0].bounds = Rect::new(-1440., -900., 1440., 900.);
        let r = win.union_bounds();
        for (side, expected) in [
            (EdgeSide::Left, Point::new(-1., -1.)),
            (EdgeSide::Right, Point::new(-1440., -1.)),
            (EdgeSide::Top, Point::new(-1., -1.)),
            (EdgeSide::Bottom, Point::new(-1., -900.)),
        ] {
            assert_eq!(
                opposite_edge(
                    r,
                    &mac,
                    side,
                    Point::new(r.right() - 1., r.bottom() - 1.),
                    0.0
                ),
                expected
            );
        }
    }

    #[test]
    fn shortcut_and_disconnect_use_the_shared_edge() {
        let (win, mac) = test_geoms();
        let mut r = HostRouter::new(
            RouterConfig {
                mac_edge: EdgeSide::Left,
                ..Default::default()
            },
            win,
        );
        r.on_peer_connected(mac);
        r.toggle_focus();
        assert_eq!(r.remote_cursor().x, 1511.);
        r.drain_outputs();
        r.on_peer_disconnected();
        assert!(r.drain_outputs().iter().any(|o| matches!(
            o, RouterOutput::SetCaptureMode {
                mode: CaptureMode::Local, warp_to: Some(p),
            } if p.x == 0.
        )));
    }

    #[test]
    fn staggered_displays_never_land_on_an_internal_seam() {
        let (mut win, mac) = test_geoms();
        win.displays[0].bounds = Rect::new(0., 0., 1000., 1000.);
        let mut left = win.displays[0].clone();
        left.bounds = Rect::new(-100., 0., 100., 200.);
        left.is_primary = false;
        win.displays.push(left);
        let entry = opposite_edge(
            mac.union_bounds(),
            &win,
            EdgeSide::Right,
            Point::new(1511., 981.),
            0.,
        );
        assert_eq!(entry, Point::new(-100., 199.));
        let mut router = HostRouter::new(
            RouterConfig {
                mac_edge: EdgeSide::Left,
                ..Default::default()
            },
            win,
        );
        router.on_peer_connected(mac);
        let event = CapturedEvent {
            cursor: Some(Point::new(0., 900.)),
            event: InputEvent::PointerDelta { dx: -200., dy: 0. },
        };
        assert_eq!(router.on_local_event(&event), Disposition::Pass);
        assert!(!router.is_remote());
    }

    #[test]
    fn edge_offset_aligns_crossing_symmetrically_and_updates_live() {
        let (mut win, mut mac) = test_geoms();
        win.displays[0].bounds = Rect::new(0., 0., 2560., 1600.);
        mac.displays[0].bounds = Rect::new(0., 0., 1440., 900.);
        let mut r = HostRouter::new(
            RouterConfig {
                mac_edge: EdgeSide::Left,
                edge_resistance_px: 0.0,
                edge_offset: 0.25,
                ..Default::default()
            },
            win,
        );
        r.on_peer_connected(mac);

        // Crossing at Windows y = 50% (799.5) with Mac shifted down by +25% enters Mac at y = 25%.
        r.on_local_event(&CapturedEvent {
            cursor: Some(Point::new(0., 799.5)),
            event: InputEvent::PointerDelta { dx: -10., dy: 0. },
        });
        assert!(r.is_remote());
        assert!((r.remote_cursor().y - 0.25 * 899.).abs() < 1e-3);
        r.drain_outputs();

        // Returning horizontally lands right back at Windows y = 50% (799.5).
        r.on_local_event(&CapturedEvent {
            cursor: None,
            event: InputEvent::PointerDelta { dx: 100., dy: 0. },
        });
        assert!(!r.is_remote());
        let outs = r.drain_outputs();
        assert!(outs.iter().any(|o| matches!(
            o,
            RouterOutput::SetCaptureMode {
                mode: CaptureMode::Local,
                warp_to: Some(p),
            } if p.x == 0. && (p.y - 799.5).abs() < 1e-3
        )));

        // Live config update moves Mac to Right edge with centered offset.
        r.update_config(RouterConfig {
            mac_edge: EdgeSide::Right,
            edge_offset: 0.0,
            ..Default::default()
        });
        assert_eq!(r.config().mac_edge, EdgeSide::Right);
        assert_eq!(r.config().edge_offset, 0.0);
    }
}
