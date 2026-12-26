//! macOS Receiver input injection (`CGEventPost`), display enumeration (`CGGetActiveDisplayList`),
//! Accessibility permission check, click-count tracking, and anti-stuck-key cleanup.

use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use mylink_core::{DesktopGeometry, DisplayInfo, KeyCode, MouseButton, Point, Rect};
use tracing::{debug, warn};

use crate::keymap;

type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;
type CGDirectDisplayID = u32;
type CGEventType = u32;
type CGMouseButton = u32;
type CGEventTapLocation = u32;
type CGEventField = u32;
type CGScrollEventUnit = u32;
type CGEventFlags = u64;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM: i32 = 1;
const K_CG_HID_EVENT_TAP: CGEventTapLocation = 0;

// CGEventType constants
const K_CG_EVENT_LEFT_MOUSE_DOWN: CGEventType = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: CGEventType = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: CGEventType = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: CGEventType = 4;
const K_CG_EVENT_MOUSE_MOVED: CGEventType = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: CGEventType = 6;
const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: CGEventType = 7;
const K_CG_EVENT_FLAGS_CHANGED: CGEventType = 12;
const K_CG_EVENT_OTHER_MOUSE_DOWN: CGEventType = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: CGEventType = 26;
const K_CG_EVENT_OTHER_MOUSE_DRAGGED: CGEventType = 27;

// CGEventField constants
const K_CG_MOUSE_EVENT_NUMBER: CGEventField = 0;
const K_CG_MOUSE_EVENT_CLICK_STATE: CGEventField = 1;
const K_CG_MOUSE_EVENT_BUTTON_NUMBER: CGEventField = 3;
const K_CG_MOUSE_EVENT_DELTA_X: CGEventField = 4;
const K_CG_MOUSE_EVENT_DELTA_Y: CGEventField = 5;
const K_CG_KEYBOARD_EVENT_AUTOREPEAT: CGEventField = 8;
const K_CG_EVENT_SOURCE_USER_DATA: CGEventField = 42;

// CGScrollEventUnit
const K_CG_SCROLL_EVENT_UNIT_PIXEL: CGScrollEventUnit = 0;

// Modifier flags + device-specific left/right bits
const FLAG_SHIFT: CGEventFlags = 0x0002_0000;
const FLAG_CONTROL: CGEventFlags = 0x0004_0000;
const FLAG_ALTERNATE: CGEventFlags = 0x0008_0000;
const FLAG_COMMAND: CGEventFlags = 0x0010_0000;

const DEV_LCTL: CGEventFlags = 0x0000_0001;
const DEV_LSHIFT: CGEventFlags = 0x0000_0002;
const DEV_RSHIFT: CGEventFlags = 0x0000_0004;
const DEV_LCMD: CGEventFlags = 0x0000_0008;
const DEV_RCMD: CGEventFlags = 0x0000_0010;
const DEV_LALT: CGEventFlags = 0x0000_0020;
const DEV_RALT: CGEventFlags = 0x0000_0040;
const DEV_RCTL: CGEventFlags = 0x0000_2000;

const K_VK_SPACE: u16 = 0x31;
const K_VK_LEFT_CONTROL: u16 = 0x3B;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
/// Minimum spacing between synthetic Control/Space edges so macOS WindowServer
/// reliably commits the input-source switch instead of only flashing the HUD.
const INPUT_SWITCH_STEP_DELAY: Duration = Duration::from_millis(18);

const MYLINK_USER_DATA: i64 = 0x4D59_4C4B;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> i32;
    fn CGWarpMouseCursorPosition(point: CGPoint) -> i32;
    fn CGCursorIsVisible() -> i32;
    fn CGDisplayHideCursor(display: CGDirectDisplayID) -> i32;
    fn CGDisplayShowCursor(display: CGDirectDisplayID) -> i32;
    fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
    fn CGDisplayIsMain(display: CGDirectDisplayID) -> i32;
    fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;

    fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
    fn CGEventSourceSetLocalEventsSuppressionInterval(source: CGEventSourceRef, seconds: f64);

    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: CGEventType,
        mouse_cursor_position: CGPoint,
        mouse_button: CGMouseButton,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: CGScrollEventUnit,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    fn CGEventSetType(event: CGEventRef, event_type: CGEventType);
    fn CGEventSetFlags(event: CGEventRef, flags: CGEventFlags);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: CGEventField, value: i64);
    fn CGEventPost(tap: CGEventTapLocation, event: CGEventRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: *const c_void;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: c_int) -> c_int;
}

/// Elevates the current macOS thread to `QOS_CLASS_USER_INTERACTIVE` so cursor
/// interpolation timers avoid background timer coalescing and E-core throttling.
pub fn elevate_thread_qos() {
    let rc = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    if rc != 0 {
        warn!("pthread_set_qos_class_self_np(USER_INTERACTIVE) failed ({rc})");
    } else {
        debug!("Elevated macOS injection thread to QOS_CLASS_USER_INTERACTIVE");
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

/// Checks whether the macOS process has Accessibility permissions required for `CGEventPost`.
pub fn is_accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Enumerates all active macOS displays in Quartz logical points.
pub fn enumerate_displays() -> Result<DesktopGeometry> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 || count == 0 {
        bail!("CGGetActiveDisplayList failed with code {err}");
    }
    let mut displays = Vec::with_capacity(count as usize);
    for &id in &ids[..count as usize] {
        let bounds = unsafe { CGDisplayBounds(id) };
        let is_primary = unsafe { CGDisplayIsMain(id) } != 0;
        let px_w = unsafe { CGDisplayPixelsWide(id) } as f64;
        let scale = if bounds.size.width > 0.0 {
            (px_w / bounds.size.width).max(1.0)
        } else {
            1.0
        };
        displays.push(DisplayInfo {
            id: format!("display-{id}"),
            name: if is_primary {
                format!("Main Display ({id})")
            } else {
                format!("Display {id}")
            },
            bounds: Rect::new(
                bounds.origin.x,
                bounds.origin.y,
                bounds.size.width,
                bounds.size.height,
            ),
            scale_factor: scale,
            is_primary,
        });
    }
    Ok(DesktopGeometry::new(displays))
}

/// Stateful macOS input injector for the Receiver.
pub struct MacInjector {
    source: CGEventSourceRef,
    cursor: Point,
    visibility: Arc<Mutex<crate::visibility::Visibility>>,
    shake: crate::locator::Shake,
    natural_scroll: bool,
    held_keys: HashSet<KeyCode>,
    held_buttons: HashSet<MouseButton>,
    caps_switch_held: bool,
    caps_space_down_at: Option<Instant>,
    last_click: Option<(MouseButton, Point, Instant, i64)>,
    scroll_acc_x: f64,
    scroll_acc_y: f64,
    delta_acc_x: f64,
    delta_acc_y: f64,
    event_number: i64,
    clicks: std::collections::HashMap<MouseButton, (i64, i64)>,
}

impl MacInjector {
    pub fn new(natural_scroll: bool) -> Result<Self> {
        if !is_accessibility_trusted() {
            warn!(
                "macOS Accessibility permission NOT granted! Go to System Settings -> Privacy & Security -> Accessibility and allow this terminal / binary."
            );
        }
        let source = unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM) };
        if source.is_null() {
            bail!("CGEventSourceCreate returned null");
        }
        unsafe {
            CGEventSourceSetLocalEventsSuppressionInterval(source, 0.0);
        }
        enable_background_cursor();
        Ok(Self {
            source,
            cursor: Point::new(100.0, 100.0),
            visibility: Default::default(),
            shake: Default::default(),
            natural_scroll,
            held_keys: HashSet::new(),
            held_buttons: HashSet::new(),
            caps_switch_held: false,
            caps_space_down_at: None,
            last_click: None,
            scroll_acc_x: 0.0,
            scroll_acc_y: 0.0,
            delta_acc_x: 0.0,
            delta_acc_y: 0.0,
            event_number: 1,
            clicks: Default::default(),
        })
    }

    fn hide_once() -> bool {
        let status = unsafe { CGDisplayHideCursor(CGMainDisplayID()) };
        if status != 0 {
            warn!("CGDisplayHideCursor failed ({status})");
        }
        status == 0
    }

    fn show_once() -> bool {
        let status = unsafe { CGDisplayShowCursor(CGMainDisplayID()) };
        if status != 0 {
            warn!("CGDisplayShowCursor failed ({status})");
        }
        status == 0
    }

    fn hide_cursor(&mut self) {
        use dispatch2::{
            DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier,
        };
        let generation = self.visibility.lock().unwrap().leave(Self::hide_once);
        // The last posted movement or a window transition can reveal the
        // cursor after the hide call returns. No continuous idle polling.
        let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
            DispatchQueueGlobalPriority::Default,
        ));
        for ms in [50, 200] {
            let weak = Arc::downgrade(&self.visibility);
            let Ok(time) = DispatchTime::try_from(Duration::from_millis(ms)) else {
                continue;
            };
            let _ = queue.after(time, move || {
                let Some(state) = weak.upgrade() else { return };
                let Ok(mut state) = state.lock() else { return };
                state.verify(
                    generation,
                    || unsafe { CGCursorIsVisible() != 0 },
                    Self::show_once,
                    || {
                        enable_background_cursor();
                        Self::hide_once()
                    },
                );
            });
        }
    }

    fn show_cursor(&mut self) {
        self.visibility.lock().unwrap().restore(Self::show_once);
    }

    pub fn focus_enter(&mut self, x: f64, y: f64) {
        self.shake = Default::default();
        self.delta_acc_x = 0.0;
        self.delta_acc_y = 0.0;
        self.scroll_acc_x = 0.0;
        self.scroll_acc_y = 0.0;
        // Position the system cursor before unhiding and posting the first mouse event.
        let status = unsafe { CGWarpMouseCursorPosition(quartz_point(x, y)) };
        if status != 0 {
            warn!("Cursor entry warp failed ({status}), using mouse event");
        }
        // Queue the absolute entry event while still hidden. If the warp
        // failed, showing first can expose the last local cursor position.
        self.move_pointer(x, y, 0.0, 0.0);
        self.show_cursor();
    }

    pub fn focus_leave(&mut self, hide_cursor: bool) {
        self.release_all();
        if hide_cursor {
            self.hide_cursor();
        } else {
            self.show_cursor();
        }
    }

    pub fn move_pointer(&mut self, x: f64, y: f64, dx: f64, dy: f64) {
        if self.held_buttons.is_empty() {
            self.shake.movement(dx, dy);
        } else {
            self.shake = Default::default();
        }
        self.cursor = Point::new(x, y);
        let pt = quartz_point(x, y);

        let (ev_type, btn) = if self.held_buttons.contains(&MouseButton::Left) {
            (K_CG_EVENT_LEFT_MOUSE_DRAGGED, 0)
        } else if self.held_buttons.contains(&MouseButton::Right) {
            (K_CG_EVENT_RIGHT_MOUSE_DRAGGED, 1)
        } else if let Some(&other) = self.held_buttons.iter().next() {
            (K_CG_EVENT_OTHER_MOUSE_DRAGGED, mouse_button_num(other))
        } else {
            (K_CG_EVENT_MOUSE_MOVED, 0)
        };

        self.delta_acc_x += dx;
        self.delta_acc_y += dy;
        let ix = self.delta_acc_x.trunc() as i64;
        let iy = self.delta_acc_y.trunc() as i64;
        self.delta_acc_x -= ix as f64;
        self.delta_acc_y -= iy as f64;

        let ev = unsafe { CGEventCreateMouseEvent(self.source, ev_type, pt, btn) };
        if ev.is_null() {
            return;
        }
        unsafe {
            CGEventSetFlags(ev, self.current_flags());
            CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_DELTA_X, ix);
            CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_DELTA_Y, iy);
            CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, MYLINK_USER_DATA);
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
        }
    }

    pub fn button(&mut self, button: MouseButton, pressed: bool) {
        if pressed {
            self.shake = Default::default();
            crate::locator::cancel();
        }
        let pt = quartz_point(self.cursor.x, self.cursor.y);
        let btn_num = mouse_button_num(button);

        let (number, click_state) = if pressed {
            self.held_buttons.insert(button);
            let now = Instant::now();
            let count = match self.last_click {
                Some((prev_btn, prev_pt, prev_time, prev_count))
                    if prev_btn == button
                        && now.duration_since(prev_time) <= Duration::from_millis(500)
                        && (prev_pt.x - self.cursor.x).abs() <= 4.0
                        && (prev_pt.y - self.cursor.y).abs() <= 4.0 =>
                {
                    (prev_count % 3) + 1
                }
                _ => 1,
            };
            self.last_click = Some((button, self.cursor, now, count));
            self.event_number += 1;
            self.clicks.insert(button, (self.event_number, count));
            (self.event_number, count)
        } else {
            self.held_buttons.remove(&button);
            let Some(click) = self.clicks.remove(&button) else {
                return;
            };
            click
        };

        let ev_type = match (button, pressed) {
            (MouseButton::Left, true) => K_CG_EVENT_LEFT_MOUSE_DOWN,
            (MouseButton::Left, false) => K_CG_EVENT_LEFT_MOUSE_UP,
            (MouseButton::Right, true) => K_CG_EVENT_RIGHT_MOUSE_DOWN,
            (MouseButton::Right, false) => K_CG_EVENT_RIGHT_MOUSE_UP,
            (_, true) => K_CG_EVENT_OTHER_MOUSE_DOWN,
            (_, false) => K_CG_EVENT_OTHER_MOUSE_UP,
        };

        let ev = unsafe { CGEventCreateMouseEvent(self.source, ev_type, pt, btn_num) };
        if ev.is_null() {
            return;
        }
        unsafe {
            CGEventSetFlags(ev, self.current_flags());
            CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, click_state);
            CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_NUMBER, number);
            if btn_num >= 2 {
                CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_BUTTON_NUMBER, btn_num as i64);
            }
            CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, MYLINK_USER_DATA);
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
        }
    }

    pub fn scroll(&mut self, dx: f64, dy: f64) {
        // Convert wheel notches into smooth pixels (~36 px per notch).
        let sign = if self.natural_scroll { -1.0 } else { 1.0 };
        self.scroll_acc_x += dx * 36.0 * sign;
        self.scroll_acc_y += dy * 36.0 * sign;
        let ix = self.scroll_acc_x.trunc() as i32;
        let iy = self.scroll_acc_y.trunc() as i32;
        if ix == 0 && iy == 0 {
            return;
        }
        self.scroll_acc_x -= ix as f64;
        self.scroll_acc_y -= iy as f64;

        let ev = unsafe {
            CGEventCreateScrollWheelEvent2(self.source, K_CG_SCROLL_EVENT_UNIT_PIXEL, 2, iy, ix, 0)
        };
        if ev.is_null() {
            return;
        }
        unsafe {
            CGEventSetFlags(ev, self.current_flags());
            CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, MYLINK_USER_DATA);
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
        }
    }

    pub fn key(&mut self, code: KeyCode, pressed: bool) {
        let repeat = pressed && !self.held_keys.insert(code);
        if !pressed && !self.held_keys.remove(&code) {
            return;
        }

        if let Some(nx) = keymap::mac_system_key(code) {
            // Only continuous controls should repeat. Repeating play or mute
            // toggles would undo the original press.
            if !repeat || nx <= 3 {
                self.post_media(nx, pressed, repeat);
            }
            return;
        }

        // Map Caps Lock to macOS's native input-source switch shortcut (Control + Space)
        // with explicit inter-event spacing so macOS both shows its native indicator
        // and reliably commits the input-source switch (even when batched together).
        if code == KeyCode::CAPS_LOCK {
            if pressed {
                if repeat {
                    return;
                }
                let ctrl_held = self.held_keys.contains(&KeyCode::LEFT_CTRL);
                self.caps_switch_held = true;
                if !ctrl_held {
                    self.post_key_event(K_VK_LEFT_CONTROL, true, true, false);
                    std::thread::sleep(INPUT_SWITCH_STEP_DELAY);
                }
                self.post_key_event(K_VK_SPACE, true, false, false);
                self.caps_space_down_at = Some(Instant::now());
            } else if self.caps_switch_held {
                if let Some(down_at) = self.caps_space_down_at.take() {
                    if let Some(rem) = INPUT_SWITCH_STEP_DELAY.checked_sub(down_at.elapsed()) {
                        std::thread::sleep(rem);
                    }
                }
                self.post_key_event(K_VK_SPACE, false, false, false);
                self.caps_switch_held = false;
                if !self.held_keys.contains(&KeyCode::LEFT_CTRL) {
                    std::thread::sleep(INPUT_SWITCH_STEP_DELAY);
                    self.post_key_event(K_VK_LEFT_CONTROL, false, true, false);
                }
            }
            return;
        }

        if pressed && repeat && code.is_modifier() {
            return;
        }

        let Some(mac_vk) = keymap::hid_to_mac_vk(code) else {
            debug!("unmapped HID key for macOS: {:?}", code);
            return;
        };

        self.post_key_event(mac_vk, pressed, code.is_modifier(), repeat);
    }

    fn post_media(&self, nx: u16, down: bool, repeat: bool) {
        use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
        use objc2_foundation::NSPoint;
        objc2::rc::autoreleasepool(|_| {
            // NX_SUBTYPE_AUX_CONTROL_BUTTONS: high word = key type,
            // low word = key state and autorepeat bit.
            let state = if down { 0xA00 } else { 0xB00 };
            let data = ((nx as isize) << 16) | state | isize::from(repeat);
            let event=NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::SystemDefined, NSPoint::new(0.,0.),
                NSEventModifierFlags::from_bits_retain(state as usize | self.current_flags() as usize),
                0.,0,None,8,data,-1);
            if let Some(cg) = event.and_then(|e| e.CGEvent()) {
                let ev = std::ptr::from_ref(&*cg).cast_mut().cast();
                unsafe {
                    CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, MYLINK_USER_DATA);
                    CGEventPost(K_CG_HID_EVENT_TAP, ev);
                }
            } else {
                warn!("Unable to create macOS system key event");
            }
        });
    }

    fn post_key_event(&self, mac_vk: u16, pressed: bool, is_mod: bool, repeat: bool) {
        let ev = unsafe { CGEventCreateKeyboardEvent(self.source, mac_vk, pressed) };
        if ev.is_null() {
            return;
        }
        unsafe {
            if is_mod {
                CGEventSetType(ev, K_CG_EVENT_FLAGS_CHANGED);
            } else {
                CGEventSetIntegerValueField(ev, K_CG_KEYBOARD_EVENT_AUTOREPEAT, i64::from(repeat));
            }
            let function_flag = if matches!(
                mac_vk,
                0x7A | 0x78 | 0x63 | 0x76 | 0x60 | 0x61 | 0x62 | 0x64 | 0x65 | 0x6D | 0x67 | 0x6F
            ) {
                1 << 23
            } else {
                0
            };
            CGEventSetFlags(ev, self.current_flags() | function_flag);
            CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, MYLINK_USER_DATA);
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
        }
    }

    /// Releases every key and mouse button currently held remotely (anti-stuck-keys).
    pub fn release_all(&mut self) {
        crate::locator::cancel();
        self.shake = Default::default();
        self.last_click = None;
        self.caps_space_down_at = None;
        let keys: Vec<KeyCode> = self.held_keys.iter().copied().collect();
        for k in keys {
            if k == KeyCode::CAPS_LOCK {
                self.held_keys.remove(&KeyCode::CAPS_LOCK);
                if self.caps_switch_held {
                    self.post_key_event(K_VK_SPACE, false, false, false);
                    self.caps_switch_held = false;
                    if !self.held_keys.contains(&KeyCode::LEFT_CTRL) {
                        self.post_key_event(K_VK_LEFT_CONTROL, false, true, false);
                    }
                }
            } else {
                self.key(k, false);
            }
        }
        self.held_keys.clear();
        self.caps_switch_held = false;

        let buttons: Vec<MouseButton> = self.held_buttons.iter().copied().collect();
        for b in buttons {
            self.button(b, false);
        }
        self.held_buttons.clear();
    }

    fn current_flags(&self) -> CGEventFlags {
        let mut flags: CGEventFlags = 0;
        if self.caps_switch_held {
            flags |= FLAG_CONTROL | DEV_LCTL;
        }
        for &k in &self.held_keys {
            match k {
                KeyCode::LEFT_CTRL => flags |= FLAG_CONTROL | DEV_LCTL,
                KeyCode::RIGHT_CTRL => flags |= FLAG_CONTROL | DEV_RCTL,
                KeyCode::LEFT_SHIFT => flags |= FLAG_SHIFT | DEV_LSHIFT,
                KeyCode::RIGHT_SHIFT => flags |= FLAG_SHIFT | DEV_RSHIFT,
                KeyCode::LEFT_ALT => flags |= FLAG_ALTERNATE | DEV_LALT,
                KeyCode::RIGHT_ALT => flags |= FLAG_ALTERNATE | DEV_RALT,
                KeyCode::LEFT_GUI => flags |= FLAG_COMMAND | DEV_LCMD,
                KeyCode::RIGHT_GUI => flags |= FLAG_COMMAND | DEV_RCMD,
                _ => {}
            }
        }
        flags
    }
}

impl Drop for MacInjector {
    fn drop(&mut self) {
        self.release_all();
        self.show_cursor();
        if !self.source.is_null() {
            unsafe { CFRelease(self.source) };
        }
    }
}

/// Allows this background/CLI process to hide/show the global macOS cursor via
/// `CGDisplayHideCursor`/`CGDisplayShowCursor` without foreground app activation.
fn enable_background_cursor() {
    type MainConnFn = unsafe extern "C" fn() -> c_int;
    type SetPropFn = unsafe extern "C" fn(c_int, c_int, *const c_void, *const c_void) -> c_int;

    unsafe {
        let mut conn_sym = dlsym(RTLD_DEFAULT, b"CGSMainConnectionID\0".as_ptr().cast());
        if conn_sym.is_null() {
            conn_sym = dlsym(RTLD_DEFAULT, b"_CGSDefaultConnection\0".as_ptr().cast());
        }
        let prop_sym = dlsym(RTLD_DEFAULT, b"CGSSetConnectionProperty\0".as_ptr().cast());
        if conn_sym.is_null() || prop_sym.is_null() {
            warn!("CGS cursor property symbols unavailable; background cursor hiding may fail");
            return;
        }
        let main_conn: MainConnFn = std::mem::transmute(conn_sym);
        let set_prop: SetPropFn = std::mem::transmute(prop_sym);
        let cid = main_conn();
        let key = CFStringCreateWithCString(
            std::ptr::null(),
            b"SetsCursorInBackground\0".as_ptr().cast(),
            K_CF_STRING_ENCODING_UTF8,
        );
        if key.is_null() {
            warn!("Failed to create CFString for SetsCursorInBackground");
            return;
        }
        let status = set_prop(cid, cid, key, kCFBooleanTrue);
        CFRelease(key);
        if status != 0 {
            warn!("CGSSetConnectionProperty(SetsCursorInBackground) failed ({status})");
        } else {
            debug!("Enabled macOS SetsCursorInBackground on CGS connection {cid}");
        }
    }
}

/// Preserve smooth sub-pixel f32 precision without integer `.floor()` stepping.
/// WindowServer stores cursor coordinates as f32; casting cleanly avoids out-of-bounds jitter.
fn quartz_point(x: f64, y: f64) -> CGPoint {
    CGPoint {
        x: (x as f32) as f64,
        y: (y as f32) as f64,
    }
}

fn mouse_button_num(btn: MouseButton) -> CGMouseButton {
    match btn {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
        MouseButton::Other(n) => n as u32,
    }
}
