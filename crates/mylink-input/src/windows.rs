//! Windows Host input capture (`WH_MOUSE_LL` + `WH_KEYBOARD_LL`), Per-Monitor-V2 display
//! enumeration, and crash-safe transparent-cover cursor hiding.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use anyhow::{bail, Context, Result};
use mylink_core::{
    CaptureMode, CapturedEvent, DesktopGeometry, DisplayInfo, Disposition, InputEvent, MouseButton,
    Point, Rect,
};
use tracing::{debug, info};
use windows::core::w;
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetMessageW, GetSystemMetrics, PostThreadMessageW, RegisterClassExW, SetCursor, SetCursorPos,
    SetLayeredWindowAttributes, SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, HCURSOR, HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LWA_ALPHA,
    MA_NOACTIVATE, MSG, MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WM_APP, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::{keymap, CaptureCallback, HostCapture};

const MYLINK_EXTRA_TAG: usize = 0x4D59_4C4B; // "MYLK"
const WM_MYLINK_SET_MODE: u32 = WM_APP + 10;
const COVER_SIZE: i32 = 96;

#[derive(Clone, Copy)]
struct ModeCmd {
    mode: CaptureMode,
    warp_to: Option<Point>,
}

struct HookState {
    callback: CaptureCallback,
    mode: CaptureMode,
    park: Point,
    parking: crate::park::Parking,
    returning: crate::park::ReturnGuard,
    shake: RefCell<crate::locator::Shake>,
    dragging: std::cell::Cell<u8>,
    cover_hwnd: HWND,
    pending_cmd: Arc<std::sync::Mutex<Option<ModeCmd>>>,
    /// True between queuing a mode transition and completing the tagged warp;
    /// prevents stale pre-warp coordinates or synthetic warp deltas from leaking!
    transition_fenced: Arc<AtomicBool>,
}

thread_local! {
    static HOOK_STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Ensures Per-Monitor-V2 DPI awareness so physical pixels match across mixed-DPI displays.
pub fn ensure_dpi_awareness() {
    unsafe {
        if let Err(e) = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
            debug!("SetProcessDpiAwarenessContext returned: {e}");
        }
    }
}

/// Enumerates all active Windows displays in physical pixels.
pub fn enumerate_displays() -> Result<DesktopGeometry> {
    ensure_dpi_awareness();
    let mut displays: Vec<DisplayInfo> = Vec::new();

    unsafe extern "system" fn enum_proc(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<DisplayInfo>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo as *mut _ as *mut _) }.as_bool()
        {
            let r = info.monitorInfo.rcMonitor;
            let is_primary = (info.monitorInfo.dwFlags & 1) != 0; // MONITORINFOF_PRIMARY
            let name_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..name_len]);

            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let scale =
                if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
                    .is_ok()
                {
                    (dpi_x as f64 / 96.0).max(1.0)
                } else {
                    1.0
                };

            list.push(DisplayInfo {
                id: name.clone(),
                name,
                bounds: Rect::new(
                    r.left as f64,
                    r.top as f64,
                    (r.right - r.left) as f64,
                    (r.bottom - r.top) as f64,
                ),
                scale_factor: scale,
                is_primary,
            });
        }
        BOOL(1)
    }

    let ok = unsafe {
        EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_proc),
            LPARAM(&mut displays as *mut Vec<DisplayInfo> as isize),
        )
    };
    if !ok.as_bool() || displays.is_empty() {
        bail!("EnumDisplayMonitors failed or returned no displays");
    }
    Ok(DesktopGeometry::new(displays))
}

/// Active Windows low-level capture handle.
pub struct WinHostCapture {
    thread_id: AtomicU32,
    running: Arc<AtomicBool>,
    pending_cmd: Arc<std::sync::Mutex<Option<ModeCmd>>>,
    transition_fenced: Arc<AtomicBool>,
    handle: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl WinHostCapture {
    pub fn start(callback: CaptureCallback) -> Result<Self> {
        ensure_dpi_awareness();
        let geom = enumerate_displays()?;
        let park = geom.primary_bounds().center();

        let running = Arc::new(AtomicBool::new(true));
        let pending_cmd = Arc::new(std::sync::Mutex::new(None));
        let transition_fenced = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<u32>>(1);

        let running_clone = running.clone();
        let pending_clone = pending_cmd.clone();
        let fenced_clone = transition_fenced.clone();

        let join = thread::Builder::new()
            .name("mylink-win-hook".into())
            .spawn(move || {
                run_hook_thread(
                    callback,
                    park,
                    running_clone,
                    pending_clone,
                    fenced_clone,
                    ready_tx,
                );
            })
            .context("failed to spawn Windows hook thread")?;

        let tid = ready_rx
            .recv()
            .context("Windows hook thread exited before initialization")??;

        info!(
            "Windows capture started on thread {tid} (park at {:.0},{:.0})",
            park.x, park.y
        );
        Ok(Self {
            thread_id: AtomicU32::new(tid),
            running,
            pending_cmd,
            transition_fenced,
            handle: std::sync::Mutex::new(Some(join)),
        })
    }
}

impl HostCapture for WinHostCapture {
    fn displays(&self) -> Result<DesktopGeometry> {
        enumerate_displays()
    }

    fn set_mode(&self, mode: CaptureMode, warp_to: Option<Point>) -> Result<()> {
        if !self.running.load(Ordering::Acquire) {
            return Ok(());
        }
        // Fence mouse moves immediately until the hook thread completes the tagged warp,
        // so pre-warp stale positions never leak across the Local <-> Remote boundary.
        self.transition_fenced.store(true, Ordering::Release);
        if let Ok(mut slot) = self.pending_cmd.lock() {
            *slot = Some(ModeCmd { mode, warp_to });
        }
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                if let Err(e) = PostThreadMessageW(tid, WM_MYLINK_SET_MODE, WPARAM(0), LPARAM(0)) {
                    self.transition_fenced.store(false, Ordering::Release);
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }

    fn stop(&self) {
        if !self.running.swap(false, Ordering::AcqRel) {
            return;
        }
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut guard) = self.handle.lock() {
            if let Some(h) = guard.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for WinHostCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_hook_thread(
    callback: CaptureCallback,
    park: Point,
    running: Arc<AtomicBool>,
    pending_cmd: Arc<std::sync::Mutex<Option<ModeCmd>>>,
    transition_fenced: Arc<AtomicBool>,
    ready_tx: crossbeam_channel::Sender<Result<u32>>,
) {
    ensure_dpi_awareness();
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }

    let tid = unsafe { GetCurrentThreadId() };
    let cover_hwnd = match create_cover_window() {
        Ok(hwnd) => hwnd,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    HOOK_STATE.with(|cell| {
        *cell.borrow_mut() = Some(HookState {
            callback,
            mode: CaptureMode::Local,
            park,
            parking: Default::default(),
            returning: Default::default(),
            shake: Default::default(),
            dragging: Default::default(),
            cover_hwnd,
            pending_cmd,
            transition_fenced,
        });
    });

    let hmod = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let mouse_hook = unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(low_level_mouse_proc),
            HINSTANCE(hmod.0),
            0,
        )
    };
    let kbd_hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(low_level_keyboard_proc),
            HINSTANCE(hmod.0),
            0,
        )
    };

    let (mouse_hook, kbd_hook) = match (mouse_hook, kbd_hook) {
        (Ok(m), Ok(k)) => (m, k),
        (m, k) => {
            if let Ok(h) = m {
                unsafe {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
            if let Ok(h) = k {
                unsafe {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
            unsafe {
                let _ = DestroyWindow(cover_hwnd);
            }
            HOOK_STATE.with(|c| *c.borrow_mut() = None);
            let _ = ready_tx.send(Err(anyhow::anyhow!("failed to install Windows LL hooks")));
            return;
        }
    };

    let _ = ready_tx.send(Ok(tid));

    let mut msg = MSG::default();
    while running.load(Ordering::Acquire) {
        let ret = unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        if msg.message == crate::locator::win::SHOW && msg.hwnd.0.is_null() {
            crate::locator::win::animate(msg.wParam.0);
            continue;
        }
        if msg.message == WM_MYLINK_SET_MODE {
            apply_pending_mode();
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    crate::locator::cancel();
    // Always restore cursor cover before exit.
    unsafe {
        let _ = ShowWindow(cover_hwnd, SW_HIDE);
        let _ = UnhookWindowsHookEx(mouse_hook);
        let _ = UnhookWindowsHookEx(kbd_hook);
        let _ = DestroyWindow(cover_hwnd);
    }
    HOOK_STATE.with(|c| *c.borrow_mut() = None);
}

fn apply_pending_mode() {
    HOOK_STATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(state) = borrow.as_mut() else {
            return;
        };
        let cmd = state.pending_cmd.lock().ok().and_then(|mut g| g.take());
        let Some(cmd) = cmd else {
            state.transition_fenced.store(false, Ordering::Release);
            return;
        };
        if cmd.mode == state.mode && cmd.warp_to.is_none() {
            state.transition_fenced.store(false, Ordering::Release);
            return;
        }

        crate::locator::cancel();
        *state.shake.get_mut() = Default::default();
        state.dragging.set(0);
        match cmd.mode {
            CaptureMode::Remote => {
                state.returning = Default::default();
                // Position the transparent cover window over the park point, then warp
                // with a TAGGED SendInput so our own hook ignores the warp delta 100%!
                let px = state.park.x.round() as i32;
                let py = state.park.y.round() as i32;
                unsafe {
                    let _ = SetWindowPos(
                        state.cover_hwnd,
                        HWND_TOPMOST,
                        px - COVER_SIZE / 2,
                        py - COVER_SIZE / 2,
                        COVER_SIZE,
                        COVER_SIZE,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                let mut before = POINT::default();
                if unsafe { GetCursorPos(&mut before) }.is_ok() {
                    state.parking.begin(
                        Point::new(before.x as f64, before.y as f64),
                        Point::new(px as f64, py as f64),
                        std::time::Instant::now(),
                    );
                }
                warp_cursor_tagged(px, py);
                state.mode = CaptureMode::Remote;
                state.transition_fenced.store(false, Ordering::Release);
                debug!("Windows capture -> Remote (parked & hidden at {px},{py})");
            }
            CaptureMode::Local => {
                state.parking = Default::default();
                state.returning = Default::default();
                inject_menu_mask();
                if let Some(target) = cmd.warp_to {
                    let tx = target.x.round() as i32;
                    let ty = target.y.round() as i32;
                    // SendInput can be queued behind hardware moves. Position
                    // synchronously while the center cover is still in place.
                    if !restore_cursor(tx, ty) {
                        tracing::warn!("Windows cursor return position could not be verified");
                    }
                    state.returning.begin(
                        state.park,
                        Point::new(tx as f64, ty as f64),
                        std::time::Instant::now(),
                    );
                }
                state.mode = CaptureMode::Local;
                unsafe {
                    let _ = ShowWindow(state.cover_hwnd, SW_HIDE);
                }
                state.transition_fenced.store(false, Ordering::Release);
                debug!("Windows capture -> Local");
            }
        }
    });
}

fn restore_cursor(x: i32, y: i32) -> bool {
    let at_target = || {
        let mut pos = POINT::default();
        unsafe { GetCursorPos(&mut pos) }.is_ok() && pos.x == x && pos.y == y
    };
    let _ = unsafe { SetCursorPos(x, y) };
    if at_target() {
        return true;
    }
    // A clipped desktop or a competing move can prevent exact placement.
    // Retry once, but never trap the user behind a hidden cursor.
    warp_cursor_tagged(x, y);
    at_target()
}

/// Moves the Windows cursor to virtual-desktop physical pixel `(x, y)` using `SendInput`
/// stamped with `MYLINK_EXTRA_TAG`, so `low_level_mouse_proc` skips it completely and
/// never leaks a massive synthetic warp delta into the router!
fn warp_cursor_tagged(x: i32, y: i32) {
    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(2);
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(2);

    // Aim at the middle of the target pixel in the normalized desktop.
    let normalize = |value: i32, origin: i32, size: i32| {
        (((value - origin) as f64 + 0.5) * 65536. / size as f64).clamp(0., 65535.) as i32
    };
    let nx = normalize(x, vx, vw);
    let ny = normalize(y, vy, vh);

    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: MYLINK_EXTRA_TAG,
            },
        },
    };
    unsafe {
        if SendInput(&[input], std::mem::size_of::<INPUT>() as i32) != 1 {
            // Keep the transition fence up during fallback positioning.
            let _ = SetCursorPos(x, y);
        }
    }
}

/// Injects unassigned VK 0xE8 (menu mask) to prevent Windows Start Menu / app menu bar
/// from activating when returning from remote control while Alt/Win was involved.
fn inject_menu_mask() {
    let make = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0xE8),
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: MYLINK_EXTRA_TAG,
            },
        },
    };
    let inputs = [make(false), make(true)];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn create_cover_window() -> Result<HWND> {
    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_SETCURSOR => {
                unsafe { SetCursor(HCURSOR::default()) };
                LRESULT(1)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    let hinst = unsafe { GetModuleHandleW(None) }?;
    let class_name = w!("MyLinkCursorCover");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: HINSTANCE(hinst.0),
        lpszClassName: class_name,
        ..Default::default()
    };
    let _ = unsafe { RegisterClassExW(&wc) };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class_name,
            w!(""),
            WS_POPUP,
            0,
            0,
            COVER_SIZE,
            COVER_SIZE,
            HWND::default(),
            None,
            HINSTANCE(hinst.0),
            None,
        )
    }
    .context("CreateWindowExW for cursor cover failed")?;

    // Alpha = 1 (effectively invisible) so Windows hit-tests the cover for WM_SETCURSOR.
    unsafe {
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)
            .context("SetLayeredWindowAttributes failed")?;
    }
    Ok(hwnd)
}

unsafe extern "system" fn low_level_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) };
    }
    let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    if info.dwExtraInfo == MYLINK_EXTRA_TAG {
        return unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) };
    }

    let msg = wparam.0 as u32;
    let swallow = HOOK_STATE.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return false;
        };
        let Some(state) = borrow.as_ref() else {
            return false;
        };

        let captured = match msg {
            WM_MOUSEMOVE => {
                // While a mode switch warp is in flight on this thread's message queue,
                // swallow transient mouse events so pre-warp coordinates cannot leak!
                if state.transition_fenced.load(Ordering::Acquire) {
                    return true;
                }
                let pt = Point::new(info.pt.x as f64, info.pt.y as f64);
                // Always compute delta against the real pre-move cursor position (`GetCursorPos`).
                // At screen edges (e.g. x=0), Windows keeps `cur.x=0` while `info.pt.x` goes
                // negative, so every pixel of outward push is measured accurately without sticking!
                let mut cur_pt = POINT::default();
                let cur = if unsafe { GetCursorPos(&mut cur_pt) }.is_ok() {
                    Point::new(cur_pt.x as f64, cur_pt.y as f64)
                } else if state.mode == CaptureMode::Remote {
                    state.park
                } else {
                    pt
                };
                if state.mode == CaptureMode::Local && state.returning.stale(cur, pt) {
                    return true;
                }
                // A hardware sample can have been generated on the opposite
                // side of the tagged park warp from the GetCursorPos reading.
                let base = state.parking.sample_origin(cur, pt);
                let dx = pt.x - base.x;
                let dy = pt.y - base.y;
                if dx == 0.0 && dy == 0.0 {
                    return state.mode == CaptureMode::Remote;
                }
                match state.mode {
                    CaptureMode::Local => CapturedEvent {
                        event: InputEvent::PointerDelta { dx, dy },
                        cursor: Some(cur),
                    },
                    CaptureMode::Remote => CapturedEvent {
                        event: InputEvent::PointerDelta { dx, dy },
                        cursor: None,
                    },
                }
            }
            WM_LBUTTONDOWN => CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Left,
                    pressed: true,
                },
                cursor: None,
            },
            WM_LBUTTONUP => CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Left,
                    pressed: false,
                },
                cursor: None,
            },
            WM_RBUTTONDOWN => CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Right,
                    pressed: true,
                },
                cursor: None,
            },
            WM_RBUTTONUP => CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Right,
                    pressed: false,
                },
                cursor: None,
            },
            WM_MBUTTONDOWN => CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Middle,
                    pressed: true,
                },
                cursor: None,
            },
            WM_MBUTTONUP => CapturedEvent {
                event: InputEvent::Button {
                    button: MouseButton::Middle,
                    pressed: false,
                },
                cursor: None,
            },
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let xbtn = ((info.mouseData >> 16) & 0xFFFF) as u16;
                let button = match xbtn {
                    1 => MouseButton::Back,
                    2 => MouseButton::Forward,
                    other => MouseButton::Other(other as u8),
                };
                CapturedEvent {
                    event: InputEvent::Button {
                        button,
                        pressed: msg == WM_XBUTTONDOWN,
                    },
                    cursor: None,
                }
            }
            WM_MOUSEWHEEL => {
                let raw = ((info.mouseData >> 16) & 0xFFFF) as i16;
                CapturedEvent {
                    event: InputEvent::Scroll {
                        dx: 0.0,
                        dy: raw as f64 / 120.0,
                    },
                    cursor: None,
                }
            }
            WM_MOUSEHWHEEL => {
                let raw = ((info.mouseData >> 16) & 0xFFFF) as i16;
                // Windows positive HWHEEL scrolls right; normalize so dx > 0 scrolls left.
                CapturedEvent {
                    event: InputEvent::Scroll {
                        dx: -(raw as f64) / 120.0,
                        dy: 0.0,
                    },
                    cursor: None,
                }
            }
            _ => return false,
        };

        let disp = (state.callback)(&captured);
        if state.mode == CaptureMode::Local && disp == Disposition::Pass {
            match captured.event {
                InputEvent::PointerDelta { dx, dy } if state.dragging.get() == 0 => {
                    state.shake.borrow_mut().movement(dx, dy)
                }
                InputEvent::Button { pressed, .. } => {
                    let n = state.dragging.get();
                    state.dragging.set(if pressed {
                        n.saturating_add(1)
                    } else {
                        n.saturating_sub(1)
                    });
                    *state.shake.borrow_mut() = Default::default();
                    if pressed {
                        crate::locator::cancel();
                    }
                }
                _ => {}
            }
        }
        disp == Disposition::Swallow
    });

    if swallow {
        LRESULT(1)
    } else {
        unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) }
    }
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) };
    }
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    if info.dwExtraInfo == MYLINK_EXTRA_TAG {
        return unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) };
    }

    let msg = wparam.0 as u32;
    let pressed = match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => true,
        WM_KEYUP | WM_SYSKEYUP => false,
        _ => return unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) },
    };

    let extended = (info.flags & LLKHF_EXTENDED) != Default::default();
    let Some(hid) = keymap::win_scancode_to_hid(info.scanCode, extended, info.vkCode) else {
        if HOOK_STATE.with(|cell| {
            cell.try_borrow()
                .is_ok_and(|s| s.as_ref().is_some_and(|s| s.mode == CaptureMode::Remote))
        }) {
            return LRESULT(1);
        }
        return unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) };
    };

    let swallow = HOOK_STATE.with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return false;
        };
        let Some(state) = borrow.as_ref() else {
            return false;
        };
        let captured = CapturedEvent {
            event: InputEvent::Key { code: hid, pressed },
            cursor: None,
        };
        (state.callback)(&captured) == Disposition::Swallow
    });

    if swallow {
        LRESULT(1)
    } else {
        unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) }
    }
}

#[test]
fn remote_function_row_suppresses_both_windows_messages() {
    HOOK_STATE.with(|cell| {
        *cell.borrow_mut() = Some(HookState {
            callback: Arc::new(|_| Disposition::Swallow),
            mode: CaptureMode::Remote,
            park: Point::new(0., 0.),
            parking: Default::default(),
            returning: Default::default(),
            shake: Default::default(),
            dragging: Default::default(),
            cover_hwnd: HWND::default(),
            pending_cmd: Default::default(),
            transition_fenced: Default::default(),
        });
    });
    for vk in 0x70..=0x7b {
        let key = KBDLLHOOKSTRUCT {
            vkCode: vk,
            ..Default::default()
        };
        for msg in [WM_KEYDOWN, WM_KEYUP] {
            let result = unsafe {
                low_level_keyboard_proc(0, WPARAM(msg as usize), LPARAM(&key as *const _ as isize))
            };
            assert_eq!(result.0, 1);
        }
    }
    HOOK_STATE.with(|cell| *cell.borrow_mut() = None);
}
