//! MyLink Desktop App — Soft, flat, approachable Oink-inspired UI
//! with Windows System Tray & macOS Menu Bar support.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod config;
mod icon;
#[cfg(windows)]
mod layout_canvas;
mod ui_mac;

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
    TogglePrimaryAction,
    #[cfg(windows)]
    ToggleFocus,
    Quit,
}

struct TrayState {
    tray: TrayIcon,
    rx: mpsc::Receiver<TrayAction>,
    last_connected: bool,
    primary_item: MenuItem,
    last_primary_label: String,
}

impl TrayState {
    fn create(
        ctx: &egui::Context,
        #[cfg(windows)] win_hwnd: isize,
        controller: Arc<ServiceController>,
        quitting: Arc<AtomicBool>,
    ) -> anyhow::Result<Self> {
        let menu = Menu::new();
        let show_item = MenuItem::new("打开主界面", true, None);
        #[cfg(windows)]
        let primary_label = "暂停穿屏";
        #[cfg(not(windows))]
        let primary_label = "停止等待";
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

        let (tx, rx) = mpsc::channel();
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
                            } else {
                                let _ = tx_menu.send(TrayAction::TogglePrimaryAction);
                                win32_show_window(win_hwnd);
                                wake_window(&ctx_menu);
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
                        }
                        ctx_menu.request_repaint();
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
                            let _ = tx_menu.send(TrayAction::ToggleFocus);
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
            rx,
            last_connected: false,
            primary_item,
            last_primary_label: primary_label.to_string(),
        })
    }

    fn sync_status(&mut self, connected: bool, tooltip: &str, primary_label: &str) {
        if self.last_connected != connected {
            self.last_connected = connected;
            if let Ok(ic) = icon::tray_icon(connected) {
                let _ = self.tray.set_icon(Some(ic));
            }
        }
        let _ = self.tray.set_tooltip(Some(tooltip));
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

struct MyLinkDesktopApp {
    cfg: AppConfig,
    controller: Arc<ServiceController>,
    tray: Option<TrayState>,
    brand_icon: egui::TextureHandle,
    page: TopPage,
    show_advanced: bool,
    applied_dark_mode: bool,
    #[cfg(windows)]
    canvas: layout_canvas::LayoutCanvasState,
    ui_notice: Option<(String, Instant)>,
    ui_error: Option<String>,
    quitting: Arc<AtomicBool>,
    hidden_to_tray: bool,
    dirty_config: bool,
    last_save: Instant,
}

impl MyLinkDesktopApp {
    fn new(cc: &eframe::CreationContext<'_>) -> anyhow::Result<Self> {
        install_cjk_fonts(&cc.egui_ctx);

        let cfg = AppConfig::load();
        let theme = MacTheme::for_mode(cfg.dark_mode);
        theme.apply_egui_visuals(&cc.egui_ctx);

        let controller = Arc::new(ServiceController::new(cfg.clipboard_sync)?);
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
        let tray = TrayState::create(
            &cc.egui_ctx,
            #[cfg(windows)]
            win_hwnd,
            controller.clone(),
            quitting.clone(),
        )
        .ok();

        let brand_icon = icon::load_brand_texture(&cc.egui_ctx);
        let applied_dark_mode = cfg.dark_mode;
        let mut app = Self {
            cfg,
            controller,
            tray,
            brand_icon,
            page: TopPage::Home,
            show_advanced: false,
            applied_dark_mode,
            #[cfg(windows)]
            canvas: Default::default(),
            ui_notice: None,
            ui_error: None,
            quitting,
            hidden_to_tray: false,
            dirty_config: false,
            last_save: Instant::now(),
        };

        #[cfg(windows)]
        {
            if app.cfg.host_auto_start && app.cfg.pin.trim().len() >= 6 {
                if let Err(e) = app.controller.start(app.cfg.clone()) {
                    app.ui_error = Some(format!("{e:#}"));
                }
            }
            if app.cfg.start_minimized && app.tray.is_some() {
                app.hidden_to_tray = true;
                cc.egui_ctx
                    .send_viewport_cmd(egui::ViewportCommand::Visible(false));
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

    fn set_notice(&mut self, msg: impl Into<String>) {
        self.ui_notice = Some((msg.into(), Instant::now()));
    }

    fn destroy_tray(&mut self) {
        if let Some(tray) = self.tray.take() {
            tray.destroy();
        }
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
        if let Some(tray) = &self.tray {
            while let Ok(act) = tray.rx.try_recv() {
                actions.push(act);
            }
        }
        for act in actions {
            match act {
                TrayAction::ShowWindow => {
                    self.hidden_to_tray = false;
                    wake_window(ctx);
                }
                TrayAction::TogglePrimaryAction => {
                    if !self.controller.is_running() {
                        if let Err(e) = self.controller.start(self.cfg.clone()) {
                            self.ui_error = Some(format!("{e:#}"));
                            self.hidden_to_tray = false;
                            wake_window(ctx);
                        }
                    }
                }
                #[cfg(windows)]
                TrayAction::ToggleFocus => {}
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
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_tray_events(ctx);

        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.quitting.load(Ordering::Acquire) && self.tray.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.hidden_to_tray = true;
                self.flush_save(true);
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

        let theme = MacTheme::for_mode(self.cfg.dark_mode);
        if self.applied_dark_mode != self.cfg.dark_mode {
            theme.apply_egui_visuals(ctx);
            self.applied_dark_mode = self.cfg.dark_mode;
        }

        self.flush_save(false);
        let snap = self.controller.snapshot();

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
                "停止等待"
            } else {
                "开始等待连接"
            };
            tray.sync_status(snap.connected, &tooltip, primary_label);
        }

        if self.hidden_to_tray {
            return;
        }

        // Smooth animation refresh while searching; gentle heartbeat refresh otherwise
        let refresh = if snap.running && !snap.connected {
            Duration::from_millis(60)
        } else {
            Duration::from_millis(350)
        };
        ctx.request_repaint_after(refresh);

        // Clean single-line top navigation bar
        egui::TopBottomPanel::top("oink_topbar")
            .frame(
                egui::Frame::NONE
                    .fill(theme.canvas_bg)
                    .inner_margin(egui::Margin::symmetric(20, 14)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                self.render_topbar(ui, ctx, &theme);
            });

        // Main calm content canvas
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(theme.canvas_bg)
                    .inner_margin(egui::Margin {
                        left: 20,
                        right: 20,
                        top: 2,
                        bottom: 18,
                    }),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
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
                                        ui.label(
                                            RichText::new(msg).size(13.0).color(theme.green),
                                        );
                                    });
                            }
                        }

                        if let Some(err) = self.ui_error.as_deref().or(snap.last_error.as_deref()) {
                            ui.add_space(10.0);
                            egui::Frame::NONE
                                .fill(theme.red_soft)
                                .stroke(Stroke::new(1.0_f32, theme.red_border))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(egui::Margin::symmetric(14, 9))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(friendly_error(err))
                                            .size(12.5)
                                            .color(theme.red),
                                    );
                                });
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
            ui.add(
                egui::Image::new(&self.brand_icon)
                    .fit_to_exact_size(Vec2::new(32.0, 32.0)),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new("MyLink")
                    .size(18.0)
                    .strong()
                    .color(theme.text_primary),
            );

            ui.add_space(12.0);
            ui_mac::oink_segmented(
                ui,
                theme,
                &mut self.page,
                &[(TopPage::Home, "连接"), (TopPage::Prefs, "偏好")],
            );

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
                        self.hidden_to_tray = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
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
                        p.circle_stroke(c, 5.5, Stroke::new(1.6_f32, col));
                        p.circle_filled(Pos2::new(c.x + 2.8, c.y - 2.0), 4.0, theme.canvas_bg);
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

    #[cfg(windows)]
    fn render_windows_home(
        &mut self,
        ui: &mut egui::Ui,
        theme: &MacTheme,
        snap: &backend::StatusSnapshot,
    ) {
        let time_sec = ui.input(|i| i.time);
        let mood = if snap.connected && snap.paused {
            LinkMood::Paused
        } else if snap.connected {
            LinkMood::Connected
        } else if snap.running {
            LinkMood::Searching
        } else {
            LinkMood::Idle
        };

        let edge_cn = match self.cfg.mac_edge {
            mylink_core::EdgeSide::Left => "左侧",
            mylink_core::EdgeSide::Right => "右侧",
            mylink_core::EdgeSide::Top => "顶部",
            mylink_core::EdgeSide::Bottom => "底部",
        };

        // 1. Friendly status & guidance banner (always helpful when disconnected!)
        let (headline, subline) = match mood {
            LinkMood::Connected => {
                let who = if snap.remote_focus {
                    "当前正在操作 Mac"
                } else {
                    "当前正在操作 Windows"
                };
                (
                    format!("已连上 {}", snap.peer_name),
                    format!("鼠标滑过屏幕{edge_cn}边缘就能切过去 · {who}"),
                )
            }
            LinkMood::Paused => (
                format!("已暂停穿屏（仍与 {} 保持连接）", snap.peer_name),
                "点右侧「继续」就能马上恢复跨屏使用".to_string(),
            ),
            LinkMood::Searching => (
                "正在寻找你的 Mac...".to_string(),
                "请确认两台电脑在同一个 Wi-Fi，且 Mac 端已打开 MyLink".to_string(),
            ),
            LinkMood::Idle => {
                if self.cfg.pin.trim().len() < 6 {
                    (
                        "还没连上 Mac".to_string(),
                        "先在 Mac 上打开 MyLink，把 6 位配对码填到下面就能用啦".to_string(),
                    )
                } else {
                    (
                        "准备好了，还没开始连接".to_string(),
                        format!("点下方「开始连接」，之后滑过屏幕{edge_cn}即可控制 Mac"),
                    )
                }
            }
        };

        ui_mac::oink_card(ui, theme, None, |ui| {
            ui.horizontal(|ui| {
                let (ill_rect, _) = ui.allocate_exact_size(Vec2::new(60.0, 44.0), Sense::hover());
                ui_mac::draw_link_companion(ui.painter(), ill_rect, theme, mood, time_sec);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(&headline)
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(&subline)
                            .size(12.5)
                            .color(theme.text_secondary),
                    );
                });

                if snap.running {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if snap.connected {
                            let pause_lbl = if snap.paused { "继续" } else { "暂停" };
                            if ui_mac::oink_soft_button(ui, theme, pause_lbl).clicked() {
                                self.controller.set_paused(!snap.paused);
                            }
                        }
                    });
                }
            });
        });

        ui.add_space(12.0);

        // 2. Cozy drag-and-drop screen arrangement stage
        ui_mac::oink_card(ui, theme, Some("桌面摆放"), |ui| {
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

        ui.add_space(12.0);

        // 3. One-row pairing bar + clipboard toggle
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
                        let stop_lbl = if snap.connected { "断开连接" } else { "取消连接" };
                        if ui_mac::oink_primary_button(ui, stop_lbl, theme.red, 98.0).clicked() {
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

            ui_mac::oink_divider(ui, theme);

            ui_mac::oink_row(
                ui,
                theme,
                "双向剪切板互通",
                Some("一边复制文字，另一台电脑直接就能粘贴"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.clipboard_sync) {
                        self.mark_dirty();
                    }
                },
            );
        });
    }

    #[cfg(windows)]
    fn render_windows_prefs(
        &mut self,
        ui: &mut egui::Ui,
        theme: &MacTheme,
        snap: &backend::StatusSnapshot,
    ) {
        ui_mac::oink_card(ui, theme, Some("日常手感"), |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "Mac 快捷键习惯",
                Some("推荐把 Ctrl 映射为 Mac 的 Command"),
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
                Some("拖动即刻生效，1.00× 为自动按屏幕比例适配"),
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
                Some("省去每次手动点开始的麻烦"),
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
                "启动时静默收进系统托盘",
                Some("关掉主窗口时也会在右下角托盘继续工作"),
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
                "更多选项（手动填 IP、穿屏阻力、快捷键）"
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
                    "手动指定 Mac 地址",
                    Some("自动找不到 Mac 时再填，如 192.168.1.50:24800"),
                    |ui| {
                        if snap.running
                            && ui_mac::oink_soft_button(ui, theme, "重连").clicked()
                        {
                            self.flush_save(true);
                            self.ui_error = None;
                            if let Err(e) = self.controller.start(self.cfg.clone()) {
                                self.ui_error = Some(format!("{e:#}"));
                            } else {
                                self.set_notice("已按新地址重新连接");
                            }
                        }
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.cfg.peer)
                                .hint_text("留空自动发现")
                                .desired_width(168.0),
                        );
                        if resp.changed() {
                            self.mark_dirty();
                        }
                    },
                );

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
                    "Wi-Fi 流畅批处理",
                    Some("网络不稳时建议保持 80 ms"),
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
        let time_sec = ui.input(|i| i.time);
        let mood = if snap.connected {
            LinkMood::Connected
        } else if snap.running {
            LinkMood::Searching
        } else {
            LinkMood::Idle
        };

        // Accessibility gentle helper card if not yet granted
        if !snap.accessibility_trusted {
            egui::Frame::NONE
                .fill(theme.amber_soft)
                .stroke(Stroke::new(1.0_f32, theme.amber_border))
                .corner_radius(CornerRadius::same(16))
                .inner_margin(egui::Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("差一步就能用啦 · 需要开启「辅助功能」")
                                    .size(13.5)
                                    .strong()
                                    .color(theme.amber),
                            );
                            ui.label(
                                RichText::new("在 系统设置 → 隐私与安全性 → 辅助功能 勾选 MyLink 即可")
                                    .size(12.0)
                                    .color(theme.text_secondary),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui_mac::oink_soft_button(ui, theme, "去开启").clicked() {
                                backend::open_accessibility_settings();
                            }
                        });
                    });
                });
            ui.add_space(12.0);
        }

        // 1. Friendly status & guidance card
        let (headline, subline) = match mood {
            LinkMood::Connected => (
                format!("已连上 {}", snap.peer_name),
                "Windows 键鼠和双向剪切板都已经就绪啦".to_string(),
            ),
            LinkMood::Searching => (
                "正在等 Windows 来连接...".to_string(),
                "把下面的 6 位配对码填到 Windows 上，两台电脑连同一 Wi-Fi 即可".to_string(),
            ),
            _ => (
                "还没开始等待连接".to_string(),
                "点下方「开始等待连接」，再在 Windows 上输入配对码就能连上".to_string(),
            ),
        };

        ui_mac::oink_card(ui, theme, None, |ui| {
            ui.horizontal(|ui| {
                let (ill_rect, _) = ui.allocate_exact_size(Vec2::new(60.0, 44.0), Sense::hover());
                ui_mac::draw_link_companion(ui.painter(), ill_rect, theme, mood, time_sec);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(&headline)
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(&subline)
                            .size(12.5)
                            .color(theme.text_secondary),
                    );
                });
            });
        });

        ui.add_space(12.0);

        // 2. Warm centered Pairing PIN showcase card
        ui_mac::oink_card(ui, theme, Some("给 Windows 的配对码"), |ui| {
            let spaced_pin = self
                .cfg
                .receiver_pin
                .chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            egui::Frame::NONE
                .fill(theme.soft_bg)
                .stroke(Stroke::new(1.0_f32, theme.soft_border))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(egui::Margin::symmetric(16, 16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(&spaced_pin)
                                .size(26.0)
                                .strong()
                                .monospace()
                                .color(theme.accent),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let avail = ui.available_width();
                            ui.add_space(((avail - 168.0) * 0.5).max(0.0));
                            if ui_mac::oink_soft_button(ui, theme, "复制配对码").clicked() {
                                ui.ctx().copy_text(self.cfg.receiver_pin.clone());
                                self.set_notice("配对码已复制");
                            }
                            if ui_mac::oink_soft_button(ui, theme, "换一个").clicked() {
                                self.cfg.receiver_pin = config::generate_pin();
                                self.mark_dirty();
                                if snap.running {
                                    self.flush_save(true);
                                    let _ = self.controller.start(self.cfg.clone());
                                }
                                self.set_notice("已换好新的配对码");
                            }
                        });
                    });
                });

            ui.add_space(10.0);

            let addr_text = snap
                .local_ips
                .first()
                .map(|ip| format!("{ip}:{}", self.cfg.listen_port))
                .unwrap_or_else(|| format!("端口 {}", self.cfg.listen_port));
            ui_mac::oink_row(
                ui,
                theme,
                "本机局域网地址",
                Some("正常会自动发现，连不上时可复制填到 Windows"),
                |ui| {
                    if ui_mac::oink_soft_button(ui, theme, "复制").clicked() {
                        ui.ctx().copy_text(addr_text.clone());
                        self.set_notice("本机地址已复制");
                    }
                    ui.label(
                        RichText::new(&addr_text)
                            .size(12.5)
                            .monospace()
                            .color(theme.text_secondary),
                    );
                },
            );
        });

        ui.add_space(12.0);

        // 3. Action bar + Clipboard sync switch
        ui_mac::oink_card(ui, theme, None, |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "双向剪切板互通",
                Some("一边复制文字，另一台电脑直接就能粘贴"),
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
                        if ui_mac::oink_primary_button(ui, "停止等待", theme.red, 110.0).clicked()
                        {
                            self.controller.stop();
                            self.ui_error = None;
                        }
                    } else if ui_mac::oink_primary_button(ui, "开始等待连接", theme.accent, 118.0)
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

        ui_mac::oink_card(ui, theme, Some("日常手感"), |ui| {
            ui_mac::oink_row(
                ui,
                theme,
                "自然滚动",
                Some("按 macOS 触控板习惯反转鼠标滚轮方向"),
                |ui| {
                    if ui_mac::oink_switch(ui, theme, &mut self.cfg.natural_scroll) {
                        self.mark_dirty();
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
            let mut choice = match self.cfg.smooth_mode {
                config::SmoothMode::Auto => SmoothChoice::Auto,
                config::SmoothMode::Off => SmoothChoice::Off,
                config::SmoothMode::Fixed(_) => SmoothChoice::Fixed,
            };
            ui_mac::oink_row(
                ui,
                theme,
                "指针顺滑模式",
                Some("推荐自动 120Hz，无线网络下移动更丝滑"),
                |ui| {
                    if ui_mac::oink_segmented(
                        ui,
                        theme,
                        &mut choice,
                        &[
                            (SmoothChoice::Auto, "自动丝滑"),
                            (SmoothChoice::Off, "直通"),
                            (SmoothChoice::Fixed, "自定义"),
                        ],
                    ) {
                        self.cfg.smooth_mode = match choice {
                            SmoothChoice::Auto => config::SmoothMode::Auto,
                            SmoothChoice::Off => config::SmoothMode::Off,
                            SmoothChoice::Fixed => config::SmoothMode::Fixed(80),
                        };
                        self.mark_dirty();
                        restart_needed = true;
                    }
                },
            );

            if let config::SmoothMode::Fixed(ref mut ms) = self.cfg.smooth_mode {
                ui_mac::oink_divider(ui, theme);
                ui_mac::oink_row(ui, theme, "平滑窗口", None, |ui| {
                    if ui_mac::oink_slider(ui, egui::Slider::new(ms, 16..=120).suffix(" ms"))
                        .changed()
                    {
                        self.mark_dirty();
                        restart_needed = true;
                    }
                });
            }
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
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.cfg.receiver_pin)
                                .desired_width(140.0),
                        )
                        .changed()
                    {
                        self.mark_dirty();
                        restart_needed = true;
                    }
                });
                ui_mac::oink_divider(ui, theme);
                ui_mac::oink_row(ui, theme, "监听端口", None, |ui| {
                    let mut port_val = self.cfg.listen_port as u32;
                    if ui
                        .add(egui::DragValue::new(&mut port_val).range(1024..=65535))
                        .changed()
                    {
                        self.cfg.listen_port = port_val as u16;
                        self.mark_dirty();
                        restart_needed = true;
                    }
                });
            }
        });

        if restart_needed && snap.running {
            self.flush_save(true);
            let _ = self.controller.start(self.cfg.clone());
            self.set_notice("新设置已经生效");
        }
    }
}

/// Turns raw network errors into warm, plain-language tips for everyday users.
fn friendly_error(raw: &str) -> String {
    if raw.contains("no MyLink receiver discovered") || raw.contains("mDNS") {
        "暂时没在局域网里找到 Mac：请确认 Mac 端已经点「开始等待连接」，或者在「偏好 → 更多选项」里手动填一下 Mac 的 IP 地址。".into()
    } else if raw.contains("invalid PIN") || raw.contains("mutual authentication") {
        "配对码不太对哦，请核对一下 Mac 上显示的 6 位数字。".into()
    } else if raw.contains("timed out") || raw.contains("refused") {
        "暂时连不上 Mac：请确认两台电脑在同一个 Wi-Fi，且 Mac 端正在运行 MyLink。".into()
    } else {
        format!("小提示：{raw}")
    }
}

/// Loads system CJK font so Chinese UI labels render crisply on Windows and macOS.
fn install_cjk_fonts(ctx: &egui::Context) {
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

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = FontDefinitions::default();
            fonts
                .font_data
                .insert("cjk".to_owned(), FontData::from_owned(bytes).into());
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
            break;
        }
    }
}

/// Lazily writes only serious (`ERROR`) log entries to `mylink-error.log` inside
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
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("error")),
        )
        .with_writer(move || LazyErrorFileWriter {
            path: log_path.clone(),
        })
        .try_init();
}

fn main() -> eframe::Result<()> {
    init_error_logging();

    #[cfg(windows)]
    let size = [548.0, 588.0];
    #[cfg(not(windows))]
    let size = [496.0, 520.0];

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MyLink")
            .with_inner_size(size)
            .with_min_inner_size([460.0, 480.0])
            .with_icon(icon::egui_icon(true)),
        ..Default::default()
    };

    eframe::run_native(
        "MyLink",
        options,
        Box::new(|cc| match MyLinkDesktopApp::new(cc) {
            Ok(app) => Ok(Box::new(app)),
            Err(e) => Err(e.into()),
        }),
    )
}
