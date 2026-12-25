//! Shared platform-independent domain types for MyLink.
//!
//! All keyboard events use USB HID Usage codes (`(usage_page << 16) | usage_id`)
//! so Windows capture, routing state machine, wire protocol, and macOS injection
//! share a single unambiguous key representation.

use serde::{Deserialize, Serialize};

/// 2D point in logical or physical coordinate space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned display rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn left(&self) -> f64 {
        self.x
    }

    pub fn top(&self) -> f64 {
        self.y
    }

    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.left() && p.x < self.right() && p.y >= self.top() && p.y < self.bottom()
    }

    /// Clamps a point strictly inside `[left, right - eps] x [top, bottom - eps]`.
    pub fn clamp(&self, p: Point) -> Point {
        let max_x = (self.right() - 1.0).max(self.left());
        let max_y = (self.bottom() - 1.0).max(self.top());
        Point::new(p.x.clamp(self.left(), max_x), p.y.clamp(self.top(), max_y))
    }
}

/// Metadata for a single OS display.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub bounds: Rect,
    pub scale_factor: f64,
    pub is_primary: bool,
}

/// Multi-display virtual desktop geometry helper.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopGeometry {
    pub displays: Vec<DisplayInfo>,
}

impl DesktopGeometry {
    pub fn new(displays: Vec<DisplayInfo>) -> Self {
        Self { displays }
    }

    /// Bounding rectangle enclosing all active displays.
    pub fn union_bounds(&self) -> Rect {
        if self.displays.is_empty() {
            return Rect::new(0.0, 0.0, 1920.0, 1080.0);
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for d in &self.displays {
            min_x = min_x.min(d.bounds.left());
            min_y = min_y.min(d.bounds.top());
            max_x = max_x.max(d.bounds.right());
            max_y = max_y.max(d.bounds.bottom());
        }
        Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(1.0),
            (max_y - min_y).max(1.0),
        )
    }

    /// Primary display (falls back to first display or default 1920x1080).
    pub fn primary_bounds(&self) -> Rect {
        self.displays
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| self.displays.first())
            .map(|d| d.bounds)
            .unwrap_or_else(|| Rect::new(0.0, 0.0, 1920.0, 1080.0))
    }

    /// Finds the display containing `p`, or the nearest display by Euclidean distance.
    pub fn nearest_display(&self, p: Point) -> Rect {
        if let Some(d) = self.displays.iter().find(|d| d.bounds.contains(p)) {
            return d.bounds;
        }
        self.displays
            .iter()
            .min_by(|a, b| {
                let da = dist_sq_to_rect(p, a.bounds);
                let db = dist_sq_to_rect(p, b.bounds);
                da.total_cmp(&db)
            })
            .map(|d| d.bounds)
            .unwrap_or_else(|| self.union_bounds())
    }

    /// Clamps `p` onto the nearest active display (handles L-shaped multi-monitor layouts).
    pub fn clamp_to_nearest_display(&self, p: Point) -> Point {
        self.nearest_display(p).clamp(p)
    }

    /// Returns the coordinate range along the specified outer edge of the desktop.
    /// For `Left`/`Right` returns `(min_y, max_y)`; for `Top`/`Bottom` returns `(min_x, max_x)`.
    pub fn edge_span(&self, side: EdgeSide) -> (f64, f64) {
        let u = self.union_bounds();
        match side {
            EdgeSide::Left | EdgeSide::Right => (u.top(), u.bottom()),
            EdgeSide::Top | EdgeSide::Bottom => (u.left(), u.right()),
        }
    }
}

fn dist_sq_to_rect(p: Point, r: Rect) -> f64 {
    let cx = p.x.clamp(r.left(), r.right());
    let cy = p.y.clamp(r.top(), r.bottom());
    let dx = p.x - cx;
    let dy = p.y - cy;
    dx * dx + dy * dy
}

/// Which edge of the Windows desktop leads to the macOS screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EdgeSide {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

impl EdgeSide {
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

/// Key mapping presets for controlling macOS from a Windows keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyMapPreset {
    /// Windows Ctrl <-> macOS Command (recommended for Ctrl+C/V/W/T muscle memory).
    #[default]
    CtrlAsCmd,
    /// Windows Alt <-> macOS Command, Windows Win <-> macOS Option (matches Mac thumb position).
    AltAsCmd,
    /// No modifier remapping: Win -> Cmd, Alt -> Option, Ctrl -> Ctrl.
    Physical,
}

/// USB HID Usage key code: `(usage_page << 16) | usage_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct KeyCode(pub u32);

impl KeyCode {
    pub const PAGE_KEYBOARD: u16 = 0x07;
    pub const PAGE_CONSUMER: u16 = 0x0C;

    pub const fn new(page: u16, usage: u16) -> Self {
        Self(((page as u32) << 16) | (usage as u32))
    }

    pub const fn keyboard(usage: u16) -> Self {
        Self::new(Self::PAGE_KEYBOARD, usage)
    }

    pub const fn consumer(usage: u16) -> Self {
        Self::new(Self::PAGE_CONSUMER, usage)
    }

    pub const fn page(self) -> u16 {
        (self.0 >> 16) as u16
    }

    pub const fn usage(self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    pub const fn is_modifier(self) -> bool {
        self.page() == Self::PAGE_KEYBOARD && self.usage() >= 0xE0 && self.usage() <= 0xE7
    }

    // Standard modifiers (USB HID Keyboard/Keypad page 0x07)
    pub const LEFT_CTRL: Self = Self::keyboard(0xE0);
    pub const LEFT_SHIFT: Self = Self::keyboard(0xE1);
    pub const LEFT_ALT: Self = Self::keyboard(0xE2);
    pub const LEFT_GUI: Self = Self::keyboard(0xE3);
    pub const RIGHT_CTRL: Self = Self::keyboard(0xE4);
    pub const RIGHT_SHIFT: Self = Self::keyboard(0xE5);
    pub const RIGHT_ALT: Self = Self::keyboard(0xE6);
    pub const RIGHT_GUI: Self = Self::keyboard(0xE7);

    // Control / navigation keys
    pub const ESCAPE: Self = Self::keyboard(0x29);
    pub const CAPS_LOCK: Self = Self::keyboard(0x39);

    /// Synthetic key injected locally on Windows before releasing Alt/Win after swallowing
    /// a shortcut or crossing edge, preventing Start Menu / app menu bar activation.
    pub const MENU_MASK: Self = Self::new(0xFFAC, 0x0001);
}

/// Mouse buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u8),
}

/// Platform-independent captured input event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    PointerDelta {
        dx: f64,
        dy: f64,
    },
    Button {
        button: MouseButton,
        pressed: bool,
    },
    /// Scroll amount in wheel notches (`dy > 0` = scroll up, `dx > 0` = scroll left).
    Scroll {
        dx: f64,
        dy: f64,
    },
    Key {
        code: KeyCode,
        pressed: bool,
    },
}

/// Event delivered synchronously from the native Windows hook thread to the router.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedEvent {
    pub event: InputEvent,
    /// Current Windows cursor position in physical pixels when in `Local` mode.
    pub cursor: Option<Point>,
}

/// Decision returned synchronously by the router to the native hook callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Let Windows process the event locally.
    Pass,
    /// Swallow the event locally (forwarded to macOS or consumed by hotkey).
    Swallow,
}

/// Local capture mode on the Windows host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// Normal Windows operation; cursor visible and free.
    Local,
    /// Controlling macOS; Windows cursor hidden and parked, all input swallowed.
    Remote,
}

/// Role of a MyLink peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeerRole {
    Host,
    Receiver,
}
