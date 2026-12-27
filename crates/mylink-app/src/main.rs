//! MyLink desktop app with Windows tray and macOS menu bar support.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
#[cfg(target_os = "macos")]
mod power;
mod config;
mod icon;
#[cfg(windows)]
mod layout_canvas;
#[cfg(any(windows, test))]
mod placement;
mod ui_mac;
mod wallpaper;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, CornerRadius, FontData, FontDefinitions, FontFamily, Layout, Pos2, RichText,
    Sense, Stroke, Vec2,
};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{
    MouseButton as TrayMouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

use crate::backend::ServiceController;
use crate::config::AppConfig;
use crate::ui_mac::{LinkMood, MacTheme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopPage {
    Home,
    Prefs,
}

#[derive(Debug, Clone, Copy)]
enum TrayAction {
    ShowWindow,
    #[cfg(windows)]
    ActivateHome,
    TogglePrimaryAction,
    Quit,
}

struct TrayState {
    tray: TrayIcon,
    last_connected: bool,
    primary_item: MenuItem,
    last_primary_label: String,
    last_tooltip: String,
}

impl TrayState {
    fn create(
        ctx: &egui::Context,
        #[cfg(windows)] win_hwnd: isize,
        controller: Arc<ServiceController>,
        quitting: Arc<AtomicBool>,
        tx: mpsc::Sender<TrayAction>,
    ) -> anyhow::Result<Self> {
        let menu = Menu::new();
        let show_item = MenuItem::new("打开主界面", true, None);
        #[cfg(windows)]
        let primary_label = "暂停穿屏";
        #[cfg(not(windows))]
        let primary_label = "停止接收";
        let primary_item = MenuItem::new(primary_label, true, None);

        #[cfg(windows)]
        let focus_item = MenuItem::new("切换屏幕 (Win ↔ Mac)", true, None);

        let quit_item = MenuItem::new("退出 MyLink", true, None);

        menu.append(&show_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&primary_item)?;
        #[cfg(windows)]
        menu.append(&focus_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&quit_item)?;

        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("MyLink 跨屏键鼠")
            .with_icon(icon::tray_icon(false)?);
        #[cfg(windows)]
        let builder = builder.with_menu_on_left_click(false);
        let tray = builder.build()?;

        #[cfg(windows)]
        let tray_hwnd = tray.window_handle() as isize;

        let show_id: MenuId = show_item.id().clone();
        let primary_id: MenuId = primary_item.id().clone();
        #[cfg(windows)]
        let focus_id: MenuId = focus_item.id().clone();
        let quit_id: MenuId = quit_item.id().clone();

        let ctx_menu = ctx.clone();
        let tx_menu = tx.clone();
        std::thread::Builder::new()
            .name("mylink-tray-menu".into())
            .spawn(move || {
                let menu_rx = MenuEvent::receiver();
                while let Ok(ev) = menu_rx.recv() {
                    if ev.id == show_id {
                        #[cfg(windows)]
                        win32_show_window(win_hwnd);
                        wake_window(&ctx_menu);
                        let _ = tx_menu.send(TrayAction::ShowWindow);
                        ctx_menu.request_repaint();
                    } else if ev.id == primary_id {
                        let snap = controller.snapshot();
                        #[cfg(windows)]
                        {
                            if snap.running {
                                controller.set_paused(!snap.paused);
                                ctx_menu.request_repaint();
                            } else {
                                let _ = tx_menu.send(TrayAction::TogglePrimaryAction);
                                win32_show_window(win_hwnd);
                                wake_window(&ctx_menu);
                                ctx_menu.request_repaint();
                            }
                        }
                        #[cfg(target_os = "macos")]
                        {
                            if snap.running {
                                controller.stop();
                            } else {
                                let _ = tx_menu.send(TrayAction::TogglePrimaryAction);
                                wake_window(&ctx_menu);
                            }
                            ctx_menu.request_repaint();
                        }
                    } else if ev.id == quit_id {
                        quitting.store(true, Ordering::Release);
                        controller.stop();
                        let _ = tx_menu.send(TrayAction::Quit);
                        #[cfg(windows)]
                        win32_trigger_quit(win_hwnd, tray_hwnd);
                        #[cfg(not(windows))]
                        wake_window(&ctx_menu);
                        ctx_menu.send_viewport_cmd(egui::ViewportCommand::Close);
                        ctx_menu.request_repaint();
                        // Safety fallback in case the OS suppresses redraw while hidden.
                        std::thread::spawn(|| {
                            std::thread::sleep(Duration::from_millis(450));
                            std::process::exit(0);
                        });
                    } else {
                        #[cfg(windows)]
                        if ev.id == focus_id {
                            controller.toggle_focus();
                            ctx_menu.request_repaint();
                        }
                    }
                }
            })?;

        let ctx_icon = ctx.clone();
        std::thread::Builder::new()
            .name("mylink-tray-icon".into())
            .spawn(move || {
                let icon_rx = TrayIconEvent::receiver();
                while let Ok(ev) = icon_rx.recv() {
                    let should_show = matches!(
                        ev,
                        TrayIconEvent::Click {
                            button: TrayMouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } | TrayIconEvent::DoubleClick {
                            button: TrayMouseButton::Left,
                            ..
                        }
                    );
                    if should_show {
                        #[cfg(windows)]
                        win32_show_window(win_hwnd);
                        wake_window(&ctx_icon);
                        let _ = tx.send(TrayAction::ShowWindow);
                        ctx_icon.request_repaint();
                    }
                }
            })?;

        Ok(Self {
            tray,
            last_connected: false,
            primary_item,
            last_primary_label: primary_label.to_string(),
            last_tooltip: String::new(),
        })
    }

    fn sync_status(&mut self, connected: bool, tooltip: &str, primary_label: &str) {
        if self.last_connected != connected {
            self.last_connected = connected;
            if let Ok(ic) = icon::tray_icon(connected) {
                let _ = self.tray.set_icon(Some(ic));
            }
        }
        if self.last_tooltip != tooltip && self.tray.set_tooltip(Some(tooltip)).is_ok() {
            tooltip.clone_into(&mut self.last_tooltip);
        }
        if self.last_primary_label != primary_label {
            self.primary_item.set_text(primary_label);
            self.last_primary_label = primary_label.to_string();
        }
    }

    fn destroy(self) {
        let _ = self.tray.set_visible(false);
        drop(self.tray);
    }
}

fn wake_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

#[cfg(windows)]
fn win32_show_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
        };
        let h = hwnd as HWND;
        ShowWindow(h, SW_SHOW);
        ShowWindow(h, SW_RESTORE);
        SetForegroundWindow(h);
    }
}

#[cfg(windows)]
fn win32_hide_tray_icon(tray_hwnd: isize) {
    if tray_hwnd == 0 {
        return;
    }
    const WM_USER_HIDE_TRAYICON: u32 = 6006;
    unsafe {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
        SendMessageW(tray_hwnd as HWND, WM_USER_HIDE_TRAYICON, 0, 0);
    }
}

#[cfg(windows)]
fn win32_trigger_quit(hwnd: isize, tray_hwnd: isize) {
    win32_hide_tray_icon(tray_hwnd);
    if hwnd != 0 {
        unsafe {
            use windows_sys::Win32::Foundation::HWND;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                IsWindowVisible, PostMessageW, ShowWindow, SW_SHOWNOACTIVATE, WM_CLOSE,
            };
            let h = hwnd as HWND;
            if IsWindowVisible(h) == 0 {
                ShowWindow(h, SW_SHOWNOACTIVATE);
            }
            PostMessageW(h, WM_CLOSE, 0, 0);
        }
    }
}

#[cfg(windows)]
mod win_single_instance {
    use std::ptr::null;
    use std::sync::mpsc;

    use eframe::egui;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
        INFINITE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    use crate::{wake_window, win32_show_window, TrayAction};

    const MUTEX_NAME: &str = "Local\\MyLinkDesktopAppSingleInstance\0";
    const EVENT_NAME: &str = "Local\\MyLinkDesktopAppActivateEvent\0";

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    pub struct SingleInstanceGuard {
        mutex: HANDLE,
        event: HANDLE,
    }

    impl SingleInstanceGuard {
        /// Acquires the Windows single-instance mutex.
        /// If another instance is already running, signals it to show & focus its window
        /// and returns `None` so this duplicate process can exit immediately.
        pub fn acquire() -> Option<Self> {
            let mutex_w = to_wide(MUTEX_NAME);
            let event_w = to_wide(EVENT_NAME);
            unsafe {
                let mutex = CreateMutexW(null(), 0, mutex_w.as_ptr());
                if mutex.is_null() {
                    return None;
                }
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    AllowSetForegroundWindow(ASFW_ANY);
                    let ev = OpenEventW(EVENT_MODIFY_STATE, 0, event_w.as_ptr());
                    if !ev.is_null() {
                        SetEvent(ev);
                        CloseHandle(ev);
                    }
                    CloseHandle(mutex);
                    return None;
                }
                let event = CreateEventW(null(), 0, 0, event_w.as_ptr());
                Some(Self { mutex, event })
            }
        }

        pub fn event_raw(&self) -> isize {
            self.event as isize
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.event.is_null() {
                    CloseHandle(self.event);
                }
                if !self.mutex.is_null() {
                    CloseHandle(self.mutex);
                }
            }
        }
    }

    /// Spawns a zero-CPU background listener that restores & focuses this window whenever
    /// the user launches a second copy of `mylink-app.exe`.
    pub fn start_listener(
        event_raw: isize,
        win_hwnd: isize,
        ctx: egui::Context,
        tx: mpsc::Sender<TrayAction>,
    ) {
        if event_raw == 0 {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("mylink-single-instance".into())
            .spawn(move || {
                let event = event_raw as HANDLE;
                loop {
                    let wait = unsafe { WaitForSingleObject(event, INFINITE) };
                    if wait != 0 {
                        break;
                    }
                    win32_show_window(win_hwnd);
                    wake_window(&ctx);
                    let _ = tx.send(TrayAction::ActivateHome);
                    ctx.request_repaint();
                }
            });
    }
}

#[cfg(target_os = "macos")]
mod macos_dock {
    use std::ffi::{c_char, c_void};
    use std::ptr::null_mut;
    use std::sync::{mpsc, OnceLock};

    use eframe::egui;

    use crate::{wake_window, TrayAction};

    static REOPEN_HOOK: OnceLock<(egui::Context, mpsc::Sender<TrayAction>)> = OnceLock::new();

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn object_getClass(obj: *mut c_void) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn class_addMethod(
            cls: *mut c_void,
            name: *mut c_void,
            imp: *const c_void,
            types: *const c_char,
        ) -> bool;
        fn objc_msgSend();
    }

    // Objective-C delegate method:
    // - (BOOL)applicationShouldHandleReopen:(NSApplication *)sender hasVisibleWindows:(BOOL)flag
    extern "C" fn handle_reopen(
        _this: *mut c_void,
        _cmd: *mut c_void,
        sender: *mut c_void,
        _has_visible_windows: i8,
    ) -> i8 {
        unsafe {
            if !sender.is_null() {
                let activate_sel = sel_registerName(c"activateIgnoringOtherApps:".as_ptr());
                let send_bool: unsafe extern "C" fn(*mut c_void, *mut c_void, i8) =
                    std::mem::transmute(objc_msgSend as *const ());
                send_bool(sender, activate_sel, 1);
            }
        }
        if let Some((ctx, tx)) = REOPEN_HOOK.get() {
            wake_window(ctx);
            let _ = tx.send(TrayAction::ShowWindow);
            ctx.request_repaint();
        }
        1
    }

    /// Registers `applicationShouldHandleReopen:hasVisibleWindows:` on winit's
    /// `NSApplicationDelegate` so clicking the MyLink Dock icon restores the window
    /// even when it was hidden to the menu bar.
    pub fn install(ctx: egui::Context, tx: mpsc::Sender<TrayAction>) {
        if REOPEN_HOOK.set((ctx, tx)).is_err() {
            return;
        }
        unsafe {
            let ns_app_cls = objc_getClass(c"NSApplication".as_ptr());
            if ns_app_cls.is_null() {
                return;
            }
            let send_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let send_set: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());

            let shared_sel = sel_registerName(c"sharedApplication".as_ptr());
            let app = send_id(ns_app_cls, shared_sel);
            if app.is_null() {
                return;
            }
            let delegate_sel = sel_registerName(c"delegate".as_ptr());
            let delegate = send_id(app, delegate_sel);
            if delegate.is_null() {
                return;
            }
            let delegate_cls = object_getClass(delegate);
            if delegate_cls.is_null() {
                return;
            }

            let reopen_sel =
                sel_registerName(c"applicationShouldHandleReopen:hasVisibleWindows:".as_ptr());
            #[cfg(target_arch = "aarch64")]
            let types = c"B@:@B".as_ptr();
            #[cfg(not(target_arch = "aarch64"))]
            let types = c"c@:@c".as_ptr();

            let _ = class_addMethod(
                delegate_cls,
                reopen_sel,
                handle_reopen as *const () as *const c_void,
                types,
            );

            // Re-assign the delegate so AppKit refreshes its cached selector-response flags.
            let set_delegate_sel = sel_registerName(c"setDelegate:".as_ptr());
            send_set(app, set_delegate_sel, null_mut());
            send_set(app, set_delegate_sel, delegate);
        }
    }
}

struct MyLinkDesktopApp {
    #[cfg(target_os = "macos")]
    awaiting_permission: bool,
    #[cfg(target_os = "macos")]
    pin_edit: String,
    #[cfg(target_os = "macos")]
    port_edit: u16,
    cfg: AppConfig,
    controller: Arc<ServiceController>,
    tray: Option<TrayState>,
    action_rx: mpsc::Receiver<TrayAction>,
    brand_icon: egui::TextureHandle,
    #[cfg(target_os = "macos")]
    _power: power::Monitor,
    page: TopPage,
    show_advanced: bool,
    applied_dark_mode: bool,
    #[cfg(windows)]
    canvas: layout_canvas::LayoutCanvasState,
    ui_notice: Option<(String, Instant)>,
    ui_error: Option<String>,
    quitting: Arc<AtomicBool>,
    pending_hide_frames: u8,
    hidden_to_tray: bool,
    dirty_config: bool,
    last_save: Instant,
}

impl MyLinkDesktopApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        #[cfg(windows)] activate_event: isize,
    ) -> anyhow::Result<Self> {
        install_cjk_fonts(&cc.egui_ctx);

        let cfg = AppConfig::load();
        mylink_input::locator::set_enabled(cfg.shake_to_find);
        // Keep the generated pairing code stable even if no preference is edited.
        #[cfg(target_os = "macos")]
        if !AppConfig::config_path().exists() {
            cfg.save();
        }
        let theme = MacTheme::for_mode(cfg.dark_mode);
        theme.apply_egui_visuals(&cc.egui_ctx);

        let controller = Arc::new(ServiceController::new(
            cfg.clipboard_sync,
            #[cfg(windows)]
            {
                let ctx = cc.egui_ctx.clone();
                move || ctx.request_repaint()
            },
        )?);
        let quitting = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        let win_hwnd: isize = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            cc.window_handle()
                .ok()
                .and_then(|h| match h.as_raw() {
                    RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                    _ => None,
                })
                .unwrap_or(0)
        };
        let (action_tx, action_rx) = mpsc::channel();
        let tray = TrayState::create(
            &cc.egui_ctx,
            #[cfg(windows)]
            win_hwnd,
            controller.clone(),
            quitting.clone(),
            action_tx.clone(),
        )
        .ok();

        #[cfg(windows)]
        win_single_instance::start_listener(
            activate_event,
            win_hwnd,
            cc.egui_ctx.clone(),
            action_tx,
        );

        #[cfg(target_os = "macos")]
        macos_dock::install(cc.egui_ctx.clone(), action_tx);

        let brand_icon = icon::load_brand_texture(&cc.egui_ctx);
        let applied_dark_mode = cfg.dark_mode;
        let mut app = Self {
            #[cfg(target_os = "macos")]
            _power: power::Monitor::install(),
            #[cfg(target_os = "macos")]
            awaiting_permission: cfg.receiver_auto_start
                && !mylink_input::macos::is_accessibility_trusted(),
            #[cfg(target_os = "macos")]
            pin_edit: cfg.receiver_pin.clone(),
            #[cfg(target_os = "macos")]
            port_edit: cfg.listen_port,
            cfg,
            controller,
            tray,
            action_rx,
            brand_icon,
            page: TopPage::Home,
            show_advanced: false,
            applied_dark_mode,
            #[cfg(windows)]
            canvas: Default::default(),
            ui_notice: None,
            ui_error: None,
            quitting,
            pending_hide_frames: 0,
            hidden_to_tray: false,
            dirty_config: false,
            last_save: Instant::now(),
        };

        #[cfg(windows)]
        {
            // Resume a running host after an update without changing its startup preference.
            let connect_once = std::env::args_os()
                .skip(1)
                .any(|arg| arg == "--connect-once");
            if (app.cfg.host_auto_start || connect_once) && app.cfg.pin.trim().len() >= 6 {
                if let Err(e) = app.controller.start(app.cfg.clone()) {
                    app.ui_error = Some(format!("{e:#}"));
                }
            }
            // An ordinary launch (including Explorer double-click) always shows Home.
            let background = std::env::args_os().skip(1).any(|a| a == "--background");
            if background && app.cfg.start_minimized && app.tray.is_some() && app.ui_error.is_none()
            {
                app.pending_hide_frames = 2;
            }
        }
        #[cfg(target_os = "macos")]
        {
            if app.cfg.receiver_auto_start && mylink_input::macos::is_accessibility_trusted() {
                if let Err(e) = app.controller.start(app.cfg.clone()) {
                    app.ui_error = Some(format!("{e:#}"));
                }
            }
        }

        Ok(app)
    }

    fn mark_dirty(&mut self) {
        self.cfg.sanitize();
        mylink_input::locator::set_enabled(self.cfg.shake_to_find);
        self.dirty_config = true;
        self.controller.apply_live_config(&self.cfg);
    }

    fn flush_save(&mut self, force: bool) {
        if self.dirty_config && (force || self.last_save.elapsed() >= Duration::from_millis(450)) {
            self.cfg.save();
            self.dirty_config = false;
            self.last_save = Instant::now();
        }
    }

    #[cfg(target_os = "macos")]
    fn set_notice(&mut self, msg: impl Into<String>) {
        self.ui_notice = Some((msg.into(), Instant::now()));
    }

    fn destroy_tray(&mut self) {
        if let Some(tray) = self.tray.take() {
            tray.destroy();
        }
    }

    fn begin_hide_to_tray(&mut self, ctx: &egui::Context) {
        self.flush_save(true);
        self.pending_hide_frames = 0;
        self.hidden_to_tray = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        self.flush_save(true);
        self.controller.stop();
        self.quitting.store(true, Ordering::Release);
        self.destroy_tray();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        let mut actions = Vec::new();
        while let Ok(act) = self.action_rx.try_recv() {
            actions.push(act);
        }
        for act in actions {
            match act {
                #[cfg(windows)]
                TrayAction::ActivateHome => {
                    self.page = TopPage::Home;
                    self.pending_hide_frames = 0;
                    self.hidden_to_tray = false;
                    wake_window(ctx);
                }
                TrayAction::ShowWindow => {
                    self.pending_hide_frames = 0;
                    self.hidden_to_tray = false;
                    wake_window(ctx);
                }
                TrayAction::TogglePrimaryAction => {
                    if !self.controller.is_running() {
                        self.ui_error = None;
                        if let Err(e) = self.controller.start(self.cfg.clone()) {
                            self.ui_error = Some(format!("{e:#}"));
                            self.pending_hide_frames = 0;
                            self.hidden_to_tray = false;
                            wake_window(ctx);
                        }
                    }
                }
                TrayAction::Quit => {
                    self.request_quit(ctx);
                }
            }
        }
    }
}

impl Drop for MyLinkDesktopApp {
    fn drop(&mut self) {
        self.destroy_tray();
    }
}

impl eframe::App for MyLinkDesktopApp {
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        // Limit the initial glyph atlas width on GPUs advertising 16K textures.
        // The atlas grows vertically as needed, with no change to glyph resolution.
        if let Some(limit) = &mut input.max_texture_side {
            *limit = (*limit).min(2048);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_tray_events(ctx);

        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.quitting.load(Ordering::Acquire) && self.tray.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.begin_hide_to_tray(ctx);
                return;
            }
            self.flush_save(true);
            self.controller.stop();
            self.destroy_tray();
            return;
        }

        if self.quitting.load(Ordering::Acquire) {
            self.destroy_tray();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if self.pending_hide_frames > 0 {
            self.pending_hide_frames -= 1;
            if self.pending_hide_frames == 0 {
                self.begin_hide_to_tray(ctx);
            } else {
                // eframe shows the native window after the first frame.
                ctx.request_repaint();
            }
            return;
        }

        let theme = MacTheme::for_mode(self.cfg.dark_mode);
        if self.applied_dark_mode != self.cfg.dark_mode {
            theme.apply_egui_visuals(ctx);
            self.applied_dark_mode = self.cfg.dark_mode;
        }

        self.flush_save(false);
        let snap = self.controller.snapshot();
        #[cfg(target_os = "macos")]
        if self.awaiting_permission && snap.accessibility_trusted {
            self.awaiting_permission = false;
            if self.cfg.receiver_auto_start && !snap.running {
                self.ui_error = self
                    .controller
                    .start(self.cfg.clone())
                    .err()
                    .map(|e| format!("{e:#}"));
            }
        }

        if let Some(tray) = &mut self.tray {
            let tooltip = if snap.connected {
                format!("MyLink · 已连上 {}", snap.peer_name)
            } else if snap.running {
                format!("MyLink · {}", snap.status_text)
            } else {
                "MyLink · 未连接".into()
            };
            #[cfg(windows)]
            let primary_label = if !snap.running {
                "开始连接"
            } else if snap.paused {
                "恢复穿屏"
            } else {
                "暂停穿屏"
            };
            #[cfg(not(windows))]
            let primary_label = if snap.running {
                "停止接收"
            } else {
                "启动接收"
            };
            tray.sync_status(snap.connected, &tooltip, primary_label);
        }

        #[cfg(not(windows))]
        if self.hidden_to_tray {
            ctx.request_repaint_after(Duration::from_secs(2));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.hidden_to_tray
            || self.pending_hide_frames > 0
            || self.quitting.load(Ordering::Acquire)
        {
            return;
        }

        let ctx = &ui.ctx().clone();
        let theme = MacTheme::for_mode(self.cfg.dark_mode);
        let snap = self.controller.snapshot();
        ctx.request_repaint_after(Duration::from_millis(if snap.connected {
            500
        } else {
            800
        }));

        // Clean single-line top navigation bar
        egui::Panel::top("navigation")
            .frame(
                egui::Frame::NONE
                    .fill(theme.card_bg)
                    .inner_margin(egui::Margin::symmetric(22, 12)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                self.render_topbar(ui, ctx, &theme);
            });

        // Main content canvas
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(theme.canvas_bg)
                    .inner_margin(egui::Margin {
                        left: 20,
                        right: 20,
                        top: 16,
                        bottom: 18,
                    }),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(self.page as u8)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if let Some(err) = self.ui_error.as_deref().or(snap.last_error.as_deref()) {
                            egui::Frame::NONE
                                .fill(theme.red_soft)
                                .corner_radius(12)
                                .inner_margin(12)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    let message = friendly_error(err);
                                    ui.label(RichText::new(&message).size(13.0).color(theme.red));
                                    if message != err {
                                        ui.collapsing("技术详情", |ui| {
                                            ui.label(err);
                                        });
                                    }
                                });
                            ui.add_space(10.0);
                        }
                        #[cfg(windows)]
                        match self.page {
                            TopPage::Home => self.render_windows_home(ui, &theme, &snap),
                            TopPage::Prefs => self.render_windows_prefs(ui, &theme, &snap),
                        }

                        #[cfg(target_os = "macos")]
                        match self.page {
                            TopPage::Home => self.render_macos_home(ui, &theme, &snap),
                            TopPage::Prefs => self.render_macos_prefs(ui, &theme, &snap),
                        }

                        if let Some((msg, at)) = &self.ui_notice {
                            if at.elapsed() < Duration::from_secs(3) {
                                ui.add_space(10.0);
                                egui::Frame::NONE
                                    .fill(theme.green_soft)
                                    .stroke(Stroke::new(1.0_f32, theme.green_border))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(egui::Margin::symmetric(14, 9))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(RichText::new(msg).size(13.0).color(theme.green));
                                    });
                            }
                        }

                        ui.add_space(6.0);
                    });
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_save(true);
        self.controller.stop();
        self.destroy_tray();
    }
}

impl MyLinkDesktopApp {
    fn render_topbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, theme: &MacTheme) {
        ui.horizontal(|ui| {
            // Left: unified MyLink squircle brand icon + wordmark
            ui.add(egui::Image::new(&self.brand_icon).fit_to_exact_size(Vec2::new(36.0, 36.0)));
            ui.add_space(2.0);
            ui.label(
                RichText::new("MyLink")
                    .size(21.0)
                    .strong()
                    .color(theme.text_primary),
            );

            ui.add_space(16.);
            for (page, label) in [(TopPage::Home, "设备连接"), (TopPage::Prefs, "偏好设置")]
            {
                let active = self.page == page;
                let (r, response) = ui.allocate_exact_size(Vec2::new(78., 36.), Sense::click());
                let ink = if active {
                    if theme.dark {
                        theme.green
                    } else {
                        theme.accent
                    }
                } else {
                    theme.text_secondary
                };
                if response.hovered() {
                    ui.painter().rect_filled(r, 9, theme.soft_bg);
                }
                ui.painter().text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::proportional(14.),
                    ink,
                );
                if active {
                    ui.painter().rect_filled(
                        egui::Rect::from_center_size(
                            r.center_bottom() + Vec2::new(0., 10.),
                            Vec2::new(52., 3.),
                        ),
                        2,
                        ink,
                    );
                }
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.page = page;
                }
            }

            // Right: quiet theme toggle, hide to tray, quit
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui_mac::oink_ghost_button(ui, "退出", theme.text_secondary).clicked() {
                    self.request_quit(ctx);
                }

                if self.tray.is_some() {
                    #[cfg(windows)]
                    let tip = "收起到右下角托盘继续运行";
                    #[cfg(not(windows))]
                    let tip = "收起到顶部菜单栏继续运行";
                    if ui_mac::oink_icon_button(ui, theme, tip, |p, r, col| {
                        let s = Stroke::new(1.6_f32, col);
                        p.line_segment(
                            [
                                Pos2::new(r.left() + 1.0, r.bottom() - 2.0),
                                Pos2::new(r.right() - 1.0, r.bottom() - 2.0),
                            ],
                            s,
                        );
                        p.line_segment(
                            [
                                Pos2::new(r.center().x, r.top() + 1.0),
                                Pos2::new(r.center().x, r.bottom() - 5.0),
                            ],
                            s,
                        );
                        p.line_segment(
                            [
                                Pos2::new(r.center().x - 3.5, r.bottom() - 8.5),
                                Pos2::new(r.center().x, r.bottom() - 5.0),
                            ],
                            s,
                        );
                        p.line_segment(
                            [
                                Pos2::new(r.center().x + 3.5, r.bottom() - 8.5),
                                Pos2::new(r.center().x, r.bottom() - 5.0),
                            ],
                            s,
                        );
                    })
                    .clicked()
                    {
                        self.begin_hide_to_tray(ctx);
                    }
                }

                let theme_tip = if self.cfg.dark_mode {
                    "切换到浅色外观"
                } else {
                    "切换到深色外观"
                };
                if ui_mac::oink_icon_button(ui, theme, theme_tip, |p, r, col| {
                    let c = r.center();
                    if self.cfg.dark_mode {
                        // Sun glyph
                        p.circle_stroke(c, 3.6, Stroke::new(1.5_f32, col));
                        for i in 0..8 {
                            let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                            let p0 = Pos2::new(c.x + a.cos() * 5.2, c.y + a.sin() * 5.2);
                            let p1 = Pos2::new(c.x + a.cos() * 7.0, c.y + a.sin() * 7.0);
                            p.line_segment([p0, p1], Stroke::new(1.4_f32, col));
                        }
                    } else {
                        // Crescent moon glyph
                        p.circle_filled(c, 6.3, col);
                        p.circle_filled(Pos2::new(c.x + 2.9, c.y - 2.5), 5.1, theme.card_bg);
                    }
                })
                .clicked()
                {
                    self.cfg.dark_mode = !self.cfg.dark_mode;
                    self.mark_dirty();
                }
            });
        });
    }

    fn render_connection(
        &mut self,
        ui: &mut egui::Ui,
        theme: &MacTheme,
        snap: &backend::StatusSnapshot,
    ) {
        let mood = if snap.connected && snap.paused {
            LinkMood::Paused
        } else if snap.connected {
            LinkMood::Connected
        } else if snap.running {
            LinkMood::Searching
        } else {
            LinkMood::Idle
        };
        let role = if cfg!(windows) {
            "Windows 主控端"
        } else {
            "Mac 接收端"
        };
        let title = match mood {
            LinkMood::Connected => format!("已连接  {}", snap.peer_name),
            LinkMood::Paused => "穿屏已暂停".into(),
            LinkMood::Searching if cfg!(windows) && snap.last_error.is_some() => {
                "正在重新连接".into()
            }
            LinkMood::Searching if cfg!(windows) => "正在连接 Mac".into(),
            LinkMood::Searching => "等待 Windows 连接".into(),
            LinkMood::Idle if cfg!(windows) => "连接到 Mac".into(),
            LinkMood::Idle => "接收端未启动".into(),
        };
        let detail = if snap.connected {
            let t = snap
                .connected_since
                .map(|s| s.elapsed().as_secs())
                .unwrap_or(0);
            format!(
                "{}   ·   {:02}:{:02}:{:02}",
                snap.peer_addr,
                t / 3600,
                t / 60 % 60,
                t % 60
            )
        } else if snap.running {
            if let Some(port) = snap.listen_port {
                format!("正在监听 TCP {port}   ·   TLS 1.3")
            } else {
                snap.status_text.clone()
            }
        } else if cfg!(windows) {
            "在下方输入 Mac 上显示的配对码".into()
        } else {
            "启动接收后，Windows 才能连接这台 Mac".into()
        };
        use egui::Color32;
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 116.), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 17, Color32::from_rgb(14, 43, 66));
        ui_mac::connection_art(&painter, rect, snap.connected && !snap.paused);
        let mint = Color32::from_rgb(114, 239, 213);
        let muted = Color32::from_rgb(187, 210, 229);
        let marker = if snap.connected && !snap.paused {
            mint
        } else {
            muted
        };
        let pos = rect.left_top() + Vec2::new(21., 23.);
        painter.circle_filled(pos + Vec2::new(4., 0.), 4., marker);
        painter.text(
            pos + Vec2::new(16., 0.),
            egui::Align2::LEFT_CENTER,
            role,
            egui::FontId::proportional(12.),
            marker,
        );
        let max_width = (rect.width() * 0.57 - 22.).max(160.);
        for (text, size, y, color) in [(title, 22., 32., Color32::WHITE), (detail, 13., 65., muted)]
        {
            let mut job = egui::text::LayoutJob::simple_singleline(
                text.clone(),
                egui::FontId::proportional(size),
                color,
            );
            job.wrap.max_width = max_width;
            job.wrap.max_rows = 1;
            let galley = painter.layout_job(job);
            let top = pos + Vec2::new(0., y - galley.size().y * 0.5);
            if galley.elided {
                ui.interact(
                    egui::Rect::from_min_size(top, galley.size()),
                    ui.scope_id().with(y as i32),
                    Sense::hover(),
                )
                .on_hover_text(text);
            }
            painter.galley(top, galley, color);
        }
        ui.add_space(8.);
        if snap.connected || snap.disconnects > 0 {
            ui.horizontal(|ui| {
                #[cfg(windows)]
                if snap.connected {
                    let focus = if snap.paused {
                        "已暂停"
                    } else if snap.remote_focus {
                        "正在控制 Mac"
                    } else {
                        "正在控制 Windows"
                    };
                    ui.label(RichText::new(focus).size(13.).color(theme.text_primary));
                }
                ui.label(
                    RichText::new(format!("断开 {} 次", snap.disconnects))
                        .size(12.)
                        .color(theme.text_secondary),
                );
                #[cfg(windows)]
                if snap.connected {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui_mac::oink_soft_button(ui, theme, "断开连接").clicked() {
                            self.controller.stop();
                            self.ui_error = None;
                        }
                        if ui_mac::oink_primary_button(
                            ui,
                            if snap.paused {
                                "恢复穿屏"
                            } else {
                                "暂停穿屏"
                            },
                            theme.accent,
                            92.,
                        )
                        .clicked()
                        {
                            self.controller.set_paused(!snap.paused);
                        }
                    });
                }
            });
            ui.add_space(9.);
        }
    }

    #[cfg(windows)]
    fn render_windows_home(
        &mut self,
        ui: &mut egui::Ui,
        theme: &MacTheme,
        snap: &backend::StatusSnapshot,
    ) {
        self.render_connection(ui, theme, snap);
        if !snap.connected {
            ui_mac::oink_card(ui, theme, None, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("配对码")
                            .size(13.5)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.add_space(4.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.cfg.pin)
                            .hint_text("输入 Mac 上的 6 位数字")
                            .font(egui::TextStyle::Monospace)
                            .desired_width(172.0)
                            .margin(Vec2::new(10.0, 7.0)),
                    );
                    if resp.changed() {
                        self.mark_dirty();
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if snap.running {
                            let stop_lbl = "取消连接";
                            if ui_mac::oink_primary_button(ui, stop_lbl, theme.red, 98.0).clicked()
                            {
                                self.controller.stop();
                                self.ui_error = None;
                            }
                        } else if ui_mac::oink_primary_button(ui, "开始连接", theme.accent, 98.0)
                            .clicked()
                        {
                            self.flush_save(true);
                            self.ui_error = None;
                            if let Err(e) = self.controller.start(self.cfg.clone()) {
                                self.ui_error = Some(format!("{e:#}"));
                            }
                        }
                    });
                });

                {
                    ui_mac::oink_divider(ui, theme);
                    ui.horizontal(|ui| {
                        ui.label("直连地址");
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut self.cfg.peer)
                                    .hint_text("留空自动发现，或填写 IP:端口")
                                    .desired_width((ui.available_width() - 110.0).max(136.0))
                                    .margin(Vec2::new(8.0, 6.0)),
                            )
                            .changed()
                        {
                            self.mark_dirty();
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if snap.running
                                && ui_mac::oink_soft_button(ui, theme, "立即重试").clicked()
                            {
                                self.flush_save(true);
                                self.ui_error = self
                                    .controller
                                    .start(self.cfg.clone())
                                    .err()
                                    .map(|e| format!("{e:#}"));
                            }
                        });
                    });
                }
            });
            ui.add_space(10.);
        }
        ui_mac::oink_card(ui, theme, Some("屏幕布局"), |ui| {
            let changed = layout_canvas::show_layout_canvas(
                ui,
                theme,
                &mut self.canvas,
                snap,
                &mut self.cfg.mac_edge,
                &mut self.cfg.edge_offset,
            );
            if changed {
                self.mark_dirty();
            }
        });

        ui.add_space(10.);
        ui_mac::oink_card(ui, theme, None, |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "共享剪贴板",
                Some("在 Windows 和 Mac 间同步文字与图片"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.clipboard_sync) {
                        self.mark_dirty();
                    }
                },
            );
        });
        ui.add_space(12.0);
    }

    fn render_locator(&mut self, ui: &mut egui::Ui, theme: &MacTheme) {
        ui_mac::oink_row(
            ui,
            theme,
            "摇动查找光标",
            Some("快速大幅摇动三个来回，显示光环和拖尾"),
            |ui| {
                if ui_mac::oink_switch(ui, theme, &mut self.cfg.shake_to_find) {
                    self.mark_dirty();
                }
            },
        );
    }

    #[cfg(windows)]
    fn render_windows_prefs(
        &mut self,
        ui: &mut egui::Ui,
        theme: &MacTheme,
        _snap: &backend::StatusSnapshot,
    ) {
        ui_mac::oink_card(ui, theme, Some("键盘与鼠标"), |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "Mac 功能键",
                Some("F1 / F2 调亮度，F7–F12 控制播放与音量"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.mac_function_row) {
                        self.mark_dirty();
                    }
                },
            );
            ui_mac::oink_divider(ui, theme);
            self.render_locator(ui, theme);
            ui_mac::oink_divider(ui, theme);
            ui_mac::oink_row(
                ui,
                theme,
                "Mac 快捷键习惯",
                Some("选择用哪个键代替 Command"),
                |ui| {
                    if ui_mac::oink_segmented(
                        ui,
                        theme,
                        &mut self.cfg.keymap,
                        &[
                            (mylink_core::KeyMapPreset::CtrlAsCmd, "Ctrl→Cmd"),
                            (mylink_core::KeyMapPreset::AltAsCmd, "Alt→Cmd"),
                            (mylink_core::KeyMapPreset::Physical, "原键位"),
                        ],
                    ) {
                        self.mark_dirty();
                    }
                },
            );

            ui_mac::oink_divider(ui, theme);

            ui_mac::oink_row(
                ui,
                theme,
                "鼠标移动速度",
                Some("1.00× 按两块屏幕的比例适配"),
                |ui| {
                    if ui_mac::oink_slider(
                        ui,
                        egui::Slider::new(&mut self.cfg.pointer_speed, 0.3..=2.5)
                            .suffix("×")
                            .fixed_decimals(2),
                    )
                    .changed()
                    {
                        self.mark_dirty();
                    }
                },
            );

            ui_mac::oink_divider(ui, theme);

            ui_mac::oink_row(ui, theme, "滚轮速度", None, |ui| {
                if ui_mac::oink_slider(
                    ui,
                    egui::Slider::new(&mut self.cfg.scroll_speed, 0.3..=2.5)
                        .suffix("×")
                        .fixed_decimals(2),
                )
                .changed()
                {
                    self.mark_dirty();
                }
            });
        });

        ui.add_space(12.0);

        ui_mac::oink_card(ui, theme, Some("启动与托盘"), |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "打开软件时自动连接",
                Some("使用上次的配对信息连接 Mac"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.host_auto_start) {
                        self.mark_dirty();
                    }
                },
            );

            ui_mac::oink_divider(ui, theme);

            ui_mac::oink_row(
                ui,
                theme,
                "后台启动时收进托盘",
                Some("双击始终打开主界面，仅后台启动时生效"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.start_minimized) {
                        self.mark_dirty();
                    }
                },
            );
        });

        ui.add_space(12.0);

        // Quiet collapsible Advanced section so technical controls stay tucked away
        ui_mac::oink_card(ui, theme, None, |ui| {
            let toggle_text = if self.show_advanced {
                "收起更多选项"
            } else {
                "高级设置   ·   穿屏阻力、发送间隔与快捷键"
            };
            ui.horizontal(|ui| {
                if ui_mac::oink_ghost_button(ui, toggle_text, theme.text_secondary).clicked() {
                    self.show_advanced = !self.show_advanced;
                }
            });

            if self.show_advanced {
                ui_mac::oink_divider(ui, theme);

                ui_mac::oink_row(
                    ui,
                    theme,
                    "边缘防误触阻力",
                    Some("鼠标轻碰边缘不容易误穿屏"),
                    |ui| {
                        if ui_mac::oink_slider(
                            ui,
                            egui::Slider::new(&mut self.cfg.edge_resistance_px, 0.0..=24.0)
                                .suffix(" px")
                                .fixed_decimals(1),
                        )
                        .changed()
                        {
                            self.mark_dirty();
                        }
                    },
                );

                ui_mac::oink_divider(ui, theme);

                ui_mac::oink_row(
                    ui,
                    theme,
                    "输入发送间隔",
                    Some("建议 16 ms，网络不稳可调至 80 ms"),
                    |ui| {
                        if ui_mac::oink_slider(
                            ui,
                            egui::Slider::new(&mut self.cfg.batch_ms, 0..=100).suffix(" ms"),
                        )
                        .changed()
                        {
                            self.mark_dirty();
                        }
                    },
                );

                ui_mac::oink_divider(ui, theme);

                ui_mac::oink_row(ui, theme, "快捷切换 / 紧急返回", None, |ui| {
                    ui.label(
                        RichText::new("Ctrl+Alt+Shift+Tab / Esc")
                            .size(12.0)
                            .monospace()
                            .color(theme.text_secondary),
                    );
                });
            }
        });
    }

    #[cfg(target_os = "macos")]
    fn render_macos_home(
        &mut self,
        ui: &mut egui::Ui,
        theme: &MacTheme,
        snap: &backend::StatusSnapshot,
    ) {
        self.render_connection(ui, theme, snap);
        if !snap.accessibility_trusted {
            egui::Frame::NONE
                .fill(theme.amber_soft)
                .corner_radius(12)
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("请在「辅助功能」中允许 MyLink 控制键鼠")
                                .color(theme.amber),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui_mac::oink_soft_button(ui, theme, "打开设置").clicked() {
                                backend::open_accessibility_settings();
                            }
                        });
                    });
                });
            ui.add_space(12.0);
        }
        ui_mac::oink_card(ui, theme, Some("连接到 Windows"), |ui| {
            egui::Frame::NONE
                .fill(theme.accent_soft)
                .corner_radius(12)
                .inner_margin(egui::Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width((ui.available_width() - 165.0).max(100.0));
                            ui.label(
                                RichText::new("配对码")
                                    .size(12.0)
                                    .color(theme.text_secondary),
                            );
                            let pin = &self.cfg.receiver_pin;
                            let display = if pin.len() == 6 && pin.is_ascii() {
                                format!("{} {}", &pin[..3], &pin[3..])
                            } else {
                                pin.clone()
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(display)
                                        .monospace()
                                        .size(26.0)
                                        .strong()
                                        .color(theme.text_primary),
                                )
                                .truncate(),
                            )
                            .on_hover_text(pin);
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui_mac::oink_soft_button(ui, theme, "复制配对码").clicked() {
                                ui.ctx().copy_text(self.cfg.receiver_pin.clone());
                                self.set_notice("配对码已复制");
                            }
                            if ui_mac::oink_ghost_button(ui, "更换", theme.text_secondary)
                                .on_hover_text("更换后需要重新配对")
                                .clicked()
                            {
                                let mut next = self.cfg.clone();
                                next.receiver_pin = config::generate_pin();
                                self.apply_receiver(next, snap.running);
                            }
                        });
                    });
                });
            ui_mac::oink_divider(ui, theme);
            let addr = format!(
                "{}:{}",
                snap.local_ips
                    .first()
                    .map(String::as_str)
                    .unwrap_or("127.0.0.1"),
                snap.listen_port.unwrap_or(self.cfg.listen_port)
            );
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 110.0).max(150.0);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.label(
                        RichText::new("本机局域网地址")
                            .size(12.0)
                            .color(theme.text_secondary),
                    );
                    ui.label(
                        RichText::new(&addr)
                            .monospace()
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui_mac::oink_soft_button(ui, theme, "复制地址").clicked() {
                        ui.ctx().copy_text(addr.clone());
                        self.set_notice("直连地址已复制");
                    }
                });
            });
        });
        ui.add_space(12.0);

        ui_mac::oink_card(ui, theme, None, |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "共享剪贴板",
                Some("在两台电脑间双向同步复制的文本与截图图片"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.clipboard_sync) {
                        self.mark_dirty();
                    }
                },
            );

            ui_mac::oink_divider(ui, theme);

            ui.horizontal(|ui| {
                let disp_count = snap.mac_displays.len();
                ui.label(
                    RichText::new(format!("已识别 {disp_count} 块显示器"))
                        .size(12.5)
                        .color(theme.text_secondary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if snap.running {
                        if ui_mac::oink_primary_button(ui, "停止接收", theme.red, 110.0).clicked()
                        {
                            self.controller.stop();
                            self.ui_error = None;
                        }
                    } else if ui_mac::oink_primary_button(ui, "启动接收", theme.accent, 118.0)
                        .clicked()
                    {
                        self.flush_save(true);
                        self.ui_error = None;
                        if let Err(e) = self.controller.start(self.cfg.clone()) {
                            self.ui_error = Some(format!("{e:#}"));
                        }
                    }
                });
            });
        });
    }

    #[cfg(target_os = "macos")]
    fn render_macos_prefs(
        &mut self,
        ui: &mut egui::Ui,
        theme: &MacTheme,
        snap: &backend::StatusSnapshot,
    ) {
        let mut restart_needed = false;
        let mut next = self.cfg.clone();

        ui_mac::oink_card(ui, theme, Some("键盘与鼠标"), |ui| {
            self.render_locator(ui, theme);
            next.shake_to_find = self.cfg.shake_to_find;
            ui_mac::oink_divider(ui, theme);
            ui_mac::oink_row(
                ui,
                theme,
                "自然滚动",
                Some("按 macOS 触控板习惯反转鼠标滚轮方向"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut next.natural_scroll) {
                        restart_needed = true;
                    }
                },
            );

            ui_mac::oink_divider(ui, theme);

            #[derive(Clone, Copy, PartialEq, Eq)]
            enum SmoothChoice {
                Auto,
                Off,
                Fixed,
            }
            let mut choice = match next.smooth_mode {
                config::SmoothMode::Auto => SmoothChoice::Auto,
                config::SmoothMode::Off => SmoothChoice::Off,
                config::SmoothMode::Fixed(_) => SmoothChoice::Fixed,
            };
            ui_mac::oink_row(
                ui,
                theme,
                "指针顺滑模式",
                Some("自动适应网络波动"),
                |ui| {
                    if ui_mac::oink_segmented(
                        ui,
                        theme,
                        &mut choice,
                        &[
                            (SmoothChoice::Auto, "自动"),
                            (SmoothChoice::Off, "直通"),
                            (SmoothChoice::Fixed, "自定义"),
                        ],
                    ) {
                        next.smooth_mode = match choice {
                            SmoothChoice::Auto => config::SmoothMode::Auto,
                            SmoothChoice::Off => config::SmoothMode::Off,
                            SmoothChoice::Fixed => config::SmoothMode::Fixed(80),
                        };
                        restart_needed = true;
                    }
                },
            );

            if let config::SmoothMode::Fixed(mut ms) = next.smooth_mode {
                let mut changed = false;
                ui_mac::oink_divider(ui, theme);
                ui_mac::oink_row(ui, theme, "平滑窗口", None, |ui| {
                    let response =
                        ui_mac::oink_slider(ui, egui::Slider::new(&mut ms, 16..=120).suffix(" ms"));
                    changed = response.changed() || response.drag_stopped();
                    restart_needed |=
                        response.drag_stopped() || (response.changed() && !response.dragged());
                });
                if changed {
                    next.smooth_mode = config::SmoothMode::Fixed(ms);
                    if !restart_needed {
                        self.cfg.smooth_mode = next.smooth_mode;
                        self.mark_dirty();
                    }
                }
            }
        });

        ui.add_space(12.0);

        ui_mac::oink_card(ui, theme, Some("屏幕预览"), |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "向已配对的 Windows 共享壁纸",
                Some("仅发送主屏壁纸缩略图。更改后需重新连接。"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut next.share_wallpaper) {
                        restart_needed = true;
                    }
                },
            );
        });
        ui.add_space(12.0);
        ui_mac::oink_card(ui, theme, Some("启动与菜单栏"), |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "打开软件时自动等待连接",
                Some("关闭窗口后自动收进顶部菜单栏，不打扰桌面"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.receiver_auto_start) {
                        self.mark_dirty();
                    }
                },
            );
        });

        ui.add_space(12.0);

        ui_mac::oink_card(ui, theme, None, |ui| {
            let toggle_text = if self.show_advanced {
                "收起更多选项"
            } else {
                "更多选项（自定义配对码、端口）"
            };
            if ui_mac::oink_ghost_button(ui, toggle_text, theme.text_secondary).clicked() {
                self.show_advanced = !self.show_advanced;
            }
            if self.show_advanced {
                ui_mac::oink_divider(ui, theme);
                ui_mac::oink_row(ui, theme, "自定义配对码", None, |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.pin_edit).desired_width(150.0));
                });
                ui_mac::oink_divider(ui, theme);
                ui_mac::oink_row(ui, theme, "监听端口", None, |ui| {
                    ui.add(egui::DragValue::new(&mut self.port_edit).range(1024..=65535));
                });
                ui_mac::oink_divider(ui, theme);
                ui.horizontal(|ui| {
                    ui.label(if snap.running {
                        "应用更改将断开当前连接"
                    } else {
                        "用于下次启动"
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let changed = self.pin_edit != self.cfg.receiver_pin
                            || self.port_edit != self.cfg.listen_port;
                        ui.add_enabled_ui(changed, |ui| {
                            if ui_mac::oink_primary_button(ui, "应用更改", theme.accent, 92.0)
                                .clicked()
                            {
                                let mut next = self.cfg.clone();
                                next.receiver_pin = self.pin_edit.trim().to_string();
                                next.listen_port = self.port_edit;
                                self.apply_receiver(next, snap.running);
                            }
                        });
                    });
                });
            }
        });
        if restart_needed {
            self.apply_receiver(next, snap.running);
        }
    }

    #[cfg(target_os = "macos")]
    fn apply_receiver(&mut self, next: AppConfig, running: bool) {
        self.ui_notice = None;
        if next.receiver_pin != self.cfg.receiver_pin && next.receiver_pin.chars().count() < 6 {
            self.ui_error = Some("配对码至少需要 6 个字符".into());
            return;
        }
        if running {
            if let Err(err) = self.controller.start(next.clone()) {
                self.ui_error = Some(format!("{err:#}"));
                return;
            }
        }
        self.ui_error = None;
        if next.receiver_pin != self.cfg.receiver_pin || next.listen_port != self.cfg.listen_port {
            self.pin_edit = next.receiver_pin.clone();
            self.port_edit = next.listen_port;
        }
        self.cfg = next;
        self.mark_dirty();
        self.flush_save(true);
        self.set_notice("设置已保存");
    }
}

fn friendly_error(raw: &str) -> String {
    let text = raw.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|key| text.contains(key));
    if has(&["invalid pin", "wrong pin", "mutual authentication"]) {
        "配对验证失败，请核对两端的配对码。".into()
    } else if has(&["already in use", "os error 48)", "os error 10048"]) {
        "端口已被占用。请关闭其他 MyLink 实例，或在偏好中更换端口。".into()
    } else if has(&["refused", "os error 10061", "os error 61)", "拒绝连接"]) {
        "Mac 拒绝了连接。请确认接收端显示“等待 Windows 连接”，并核对直连地址和端口。".into()
    } else if has(&["heartbeat expired", "no pong"]) {
        "心跳超时，连接已断开。请检查两台设备是否休眠或切换了网络。".into()
    } else if has(&[
        "reset by peer",
        "early eof",
        "close_notify",
        "broken pipe",
        "os error 10054",
    ]) {
        "连接已中断。请确认对端仍在运行，并检查网络。".into()
    } else if has(&["mdns", "no mylink receiver"]) {
        "未发现 Mac。请在下方填入 Mac 上的直连地址，再重新连接。".into()
    } else if has(&["version mismatch", "incompatible protocol"]) {
        "两端协议版本不同，请更新至同一版本。".into()
    } else if has(&["timeout", "timed out", "deadline has elapsed"]) {
        "连接超时，请检查局域网、目标地址和防火墙设置。".into()
    } else {
        raw.to_owned()
    }
}

// egui borrows static font bytes, but clones an owned Vec for each font
// implementation. Keep one read-only mapping for all DPI and theme changes.
fn system_cjk_font() -> Option<&'static [u8]> {
    static FONT: std::sync::OnceLock<Option<memmap2::Mmap>> = std::sync::OnceLock::new();
    FONT.get_or_init(map_system_font).as_deref()
}

fn map_system_font() -> Option<memmap2::Mmap> {
    #[cfg(windows)]
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    #[cfg(target_os = "macos")]
    let candidates = [
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/Supplemental/Songti.ttc",
    ];
    #[cfg(not(any(windows, target_os = "macos")))]
    let candidates: [&str; 0] = [];

    candidates.into_iter().find_map(|path| {
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ | FILE_SHARE_DELETE. Deny in-place writes.
            options.share_mode(1 | 4);
        }
        let file = options.open(path).ok()?;
        // SAFETY: only fixed, OS-managed fonts. macOS uses the sealed system
        // volume and Windows disallows writes while a read-only view is mapped.
        unsafe { memmap2::Mmap::map(&file) }.ok()
    })
}

fn install_cjk_fonts(ctx: &egui::Context) {
    let Some(bytes) = system_cjk_font() else {
        return;
    };
    let mut fonts = FontDefinitions::default();
    fonts
        .font_data
        .insert("cjk".to_owned(), FontData::from_static(bytes).into());
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "cjk".to_owned());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .push("cjk".to_owned());
    ctx.set_fonts(fonts);
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn system_font_is_shared_across_ui_scales() {
    // Windows installations without a Chinese language pack use egui defaults.
    #[cfg(windows)]
    if system_cjk_font().is_none() {
        return;
    }
    let bytes = system_cjk_font().expect("system CJK font");
    assert!(std::ptr::eq(bytes, system_cjk_font().unwrap()));
    let ctx = egui::Context::default();
    install_cjk_fonts(&ctx);
    for scale in [1.0, 2.0, 1.5] {
        ctx.set_pixels_per_point(scale);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                let id = egui::FontId::proportional(15.);
                assert!("连接偏好".chars().all(|ch| fonts.has_glyph(&id, ch)));
            });
        });
        out.textures_delta.clear();
    }
}

/// Lazily writes network warnings and application errors to `mylink-error.log` inside
/// the app config directory, capping file size at 256 KiB. Zero disk writes occur
/// during normal operation.
fn init_error_logging() {
    use std::fs::OpenOptions;
    use std::io::{self, Write};
    use std::path::PathBuf;

    const MAX_LOG_BYTES: u64 = 256 * 1024;

    struct LazyErrorFileWriter {
        path: PathBuf,
    }

    impl Write for LazyErrorFileWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let truncate = std::fs::metadata(&self.path)
                .map(|m| m.len() >= MAX_LOG_BYTES)
                .unwrap_or(false);
            let mut opts = OpenOptions::new();
            opts.create(true).write(true);
            if truncate {
                opts.truncate(true);
            } else {
                opts.append(true);
            }
            if let Ok(mut f) = opts.open(&self.path) {
                let _ = f.write_all(buf);
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let log_path = config::AppConfig::config_path()
        .parent()
        .map(|p| p.join("mylink-error.log"))
        .unwrap_or_else(|| PathBuf::from("mylink-error.log"));

    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("error,mylink_app=warn,mylink_net=warn,mylink_cli::session=warn")
            }),
        )
        .with_writer(move || LazyErrorFileWriter {
            path: log_path.clone(),
        })
        .try_init();
}

fn main() -> eframe::Result<()> {
    #[cfg(windows)]
    let _single_instance = match win_single_instance::SingleInstanceGuard::acquire() {
        Some(guard) => guard,
        None => return Ok(()),
    };
    #[cfg(windows)]
    let activate_event = _single_instance.event_raw();

    init_error_logging();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(location) = info.location() {
            tracing::error!("Unhandled panic at {location}");
        }
        previous(info);
    }));

    #[cfg(windows)]
    let size = [724.0, 772.0];
    #[cfg(not(windows))]
    let size = [584.0, 670.0];

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MyLink")
            .with_inner_size(size)
            .with_min_inner_size([520.0, 480.0])
            .with_icon(icon::egui_icon(true)),
        ..Default::default()
    };

    eframe::run_native(
        "MyLink",
        options,
        Box::new(move |cc| {
            match MyLinkDesktopApp::new(
                cc,
                #[cfg(windows)]
                activate_event,
            ) {
                Ok(app) => Ok(Box::new(app)),
                Err(e) => Err(e.into()),
            }
        }),
    )
}

#[test]
fn distinguish_localized_refusals_from_pairing_and_timeouts() {
    assert!(friendly_error("目标计算机积极拒绝 (os error 10061)").contains("拒绝"));
    assert!(friendly_error("Connection refused (os error 61)").contains("拒绝"));
    assert!(friendly_error("Address already in use (os error 48)").contains("占用"));
    assert!(friendly_error("receiver rejected connection: invalid PIN / secret").contains("配对"));
    assert!(friendly_error("host heartbeat expired").contains("心跳"));
}
