//! Windows Host input capture (`WH_MOUSE_LL` + `WH_KEYBOARD_LL`), Per-Monitor-V2 display
//! enumeration, and crash-safe transparent-cover cursor hiding.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, bail};
use mylink_core::{
    CaptureMode, CapturedEvent, DesktopGeometry, DisplayInfo, Disposition, InputEvent,
    MouseButton, Point, Rect,
};
use tracing::{debug, info, warn};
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
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, HCURSOR, HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    LWA_ALPHA, MA_NOACTIVATE, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, RegisterClassExW,
    SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetCursor, SetCursorPos,
    SetLayeredWindowAttributes, SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::{CaptureCallback, HostCapture, keymap};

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
    last_local: Option<Point>,
    cover_hwnd: HWND,
    pending_cmd: Arc<std::sync::Mutex<Option<ModeCmd>>>,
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
            let scale = if unsafe {
                GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
            }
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
    handle: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl WinHostCapture {
    pub fn start(callback: CaptureCallback) -> Result<Self> {
        ensure_dpi_awareness();
        let geom = enumerate_displays()?;
        let park = geom.primary_bounds().center();

        let running = Arc::new(AtomicBool::new(true));
        let pending_cmd = Arc::new(std::sync::Mutex::new(None));
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<u32>>(1);

        let running_clone = running.clone();
        let pending_clone = pending_cmd.clone();

        let join = thread::Builder::new()
            .name("mylink-win-hook".into())
            .spawn(move || {
                run_hook_thread(callback, park, running_clone, pending_clone, ready_tx);
            })
            .context("failed to spawn Windows hook thread")?;

        let tid = ready_rx
            .recv()
            .context("Windows hook thread exited before initialization")??;

        info!("Windows capture started on thread {tid} (park at {:.0},{:.0})", park.x, park.y);
        Ok(Self {
            thread_id: AtomicU32::new(tid),
            running,
            pending_cmd,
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
        if let Ok(mut slot) = self.pending_cmd.lock() {
            *slot = Some(ModeCmd { mode, warp_to });
        }
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_MYLINK_SET_MODE, WPARAM(0), LPARAM(0));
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

    let mut initial_pt = POINT::default();
    let initial_pos = if unsafe { GetCursorPos(&mut initial_pt) }.is_ok() {
        Some(Point::new(initial_pt.x as f64, initial_pt.y as f64))
    } else {
        None
    };

    HOOK_STATE.with(|cell| {
        *cell.borrow_mut() = Some(HookState {
            callback,
            mode: CaptureMode::Local,
            park,
            last_local: initial_pos,
            cover_hwnd,
            pending_cmd,
        });
    });

    let hmod = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let mouse_hook = unsafe {
        SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), HINSTANCE(hmod.0), 0)
    };
    let kbd_hook = unsafe {
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), HINSTANCE(hmod.0), 0)
    };

    let (mouse_hook, kbd_hook) = match (mouse_hook, kbd_hook) {
        (Ok(m), Ok(k)) => (m, k),
        (m, k) => {
            if let Ok(h) = m {
                unsafe { let _ = UnhookWindowsHookEx(h); }
            }
            if let Ok(h) = k {
                unsafe { let _ = UnhookWindowsHookEx(h); }
            }
            unsafe { let _ = DestroyWindow(cover_hwnd); }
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
        if msg.message == WM_MYLINK_SET_MODE {
            apply_pending_mode();
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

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
            return;
        };
        if cmd.mode == state.mode && cmd.warp_to.is_none() {
            return;
        }

        match cmd.mode {
            CaptureMode::Remote => {
                // Position the transparent cover window over the park point, then park cursor inside it.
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
                    let _ = SetCursorPos(px, py);
                }
                state.mode = CaptureMode::Remote;
                state.last_local = None;
                debug!("Windows capture -> Remote (parked & hidden at {px},{py})");
            }
            CaptureMode::Local => {
                state.mode = CaptureMode::Local;
                inject_menu_mask();
                if let Some(target) = cmd.warp_to {
                    let tx = target.x.round() as i32;
                    let ty = target.y.round() as i32;
                    unsafe {
                        let _ = SetCursorPos(tx, ty);
                    }
                    state.last_local = Some(Point::new(tx as f64, ty as f64));
                }
                unsafe {
                    let _ = ShowWindow(state.cover_hwnd, SW_HIDE);
                }
                debug!("Windows capture -> Local");
            }
        }
    });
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
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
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
        let mut borrow = cell.borrow_mut();
        let Some(state) = borrow.as_mut() else {
            return false;
        };

        let captured = match msg {
            WM_MOUSEMOVE => {
                let pt = Point::new(info.pt.x as f64, info.pt.y as f64);
                match state.mode {
                    CaptureMode::Local => {
                        let prev = state.last_local.unwrap_or(pt);
                        state.last_local = Some(pt);
                        let dx = pt.x - prev.x;
                        let dy = pt.y - prev.y;
                        CapturedEvent {
                            event: InputEvent::PointerDelta { dx, dy },
                            cursor: Some(pt),
                        }
                    }
                    CaptureMode::Remote => {
                        // In WH_MOUSE_LL, GetCursorPos returns the current (pre-move) cursor
                        // position, while info.pt is the proposed post-move position.
                        // Swallowing WM_MOUSEMOVE keeps the cursor frozen without SetCursorPos!
                        let mut cur = POINT::default();
                        let (base_x, base_y) = if unsafe { GetCursorPos(&mut cur) }.is_ok() {
                            (cur.x as f64, cur.y as f64)
                        } else {
                            (state.park.x, state.park.y)
                        };
                        let dx = pt.x - base_x;
                        let dy = pt.y - base_y;
                        if dx == 0.0 && dy == 0.0 {
                            return true;
                        }
                        CapturedEvent {
                            event: InputEvent::PointerDelta { dx, dy },
                            cursor: None,
                        }
                    }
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
        warn!("unmapped Windows key: vk=0x{:X} scan=0x{:X} ext={}", info.vkCode, info.scanCode, extended);
        return unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) };
    };

    let swallow = HOOK_STATE.with(|cell| {
        let borrow = cell.borrow();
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
