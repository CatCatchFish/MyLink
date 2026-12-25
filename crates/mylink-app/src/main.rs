//! MyLink Desktop App — Native GUI + System Tray (Windows Host) & Menu Bar (macOS Receiver).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod config;
mod icon;
#[cfg(windows)]
mod layout_canvas;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, RichText};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton as TrayMouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::backend::ServiceController;
use crate::config::AppConfig;

#[derive(Debug, Clone, Copy)]
enum TrayAction {
    ShowWindow,
    TogglePrimaryAction,
    #[cfg(windows)]
    ToggleFocus,
    Quit,
}

struct TrayState {
    _tray: TrayIcon,
    rx: mpsc::Receiver<TrayAction>,
    last_connected: bool,
    primary_item: MenuItem,
    last_primary_label: String,
}

impl TrayState {
    fn create(
        ctx: &egui::Context,
        controller: Arc<ServiceController>,
        quitting: Arc<AtomicBool>,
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

        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("MyLink 跨屏键鼠")
            .with_icon(icon::tray_icon(false)?)
            .build()?;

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
                        wake_window(&ctx_menu);
                        let _ = tx_menu.send(TrayAction::ShowWindow);
                        ctx_menu.request_repaint();
                    } else if ev.id == primary_id {
                        // Execute pause/stop immediately so it works even while hidden in tray.
                        let snap = controller.snapshot();
                        #[cfg(windows)]
                        {
                            if snap.running {
                                controller.set_paused(!snap.paused);
                            } else {
                                let _ = tx_menu.send(TrayAction::TogglePrimaryAction);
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
                        wake_window(&ctx_menu);
                        ctx_menu.send_viewport_cmd(egui::ViewportCommand::Close);
                        ctx_menu.request_repaint();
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
                        wake_window(&ctx_icon);
                        let _ = tx.send(TrayAction::ShowWindow);
                        ctx_icon.request_repaint();
                    }
                }
            })?;

        Ok(Self {
            _tray: tray,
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
                let _ = self._tray.set_icon(Some(ic));
            }
        }
        let _ = self._tray.set_tooltip(Some(tooltip));
        if self.last_primary_label != primary_label {
            self.primary_item.set_text(primary_label);
            self.last_primary_label = primary_label.to_string();
        }
    }
}

fn wake_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

struct MyLinkDesktopApp {
    cfg: AppConfig,
    controller: Arc<ServiceController>,
    tray: Option<TrayState>,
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
        apply_visual_theme(&cc.egui_ctx);

        let cfg = AppConfig::load();
        let controller = Arc::new(ServiceController::new()?);
        let quitting = Arc::new(AtomicBool::new(false));
        let tray = TrayState::create(&cc.egui_ctx, controller.clone(), quitting.clone()).ok();

        let mut app = Self {
            cfg,
            controller,
            tray,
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
                    self.flush_save(true);
                    self.controller.stop();
                    self.quitting.store(true, Ordering::Release);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
}

impl eframe::App for MyLinkDesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_tray_events(ctx);

        // Close button hides to system tray / menu bar instead of exiting
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting.load(Ordering::Acquire)
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden_to_tray = true;
            self.flush_save(true);
            return;
        }

        self.flush_save(false);
        let snap = self.controller.snapshot();

        if let Some(tray) = &mut self.tray {
            let tooltip = if snap.connected {
                format!("MyLink - 已连接 {}", snap.peer_name)
            } else if snap.running {
                format!("MyLink - {}", snap.status_text)
            } else {
                "MyLink - 已停止".into()
            };
            #[cfg(windows)]
            let primary_label = if !snap.running {
                "启动主控"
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

        if self.hidden_to_tray {
            return;
        }

        // Refresh UI periodically while visible so live connection/focus badges stay current
        ctx.request_repaint_after(Duration::from_millis(350));

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(16.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.render_header(ui, &snap);
                    ui.add_space(10.0);

                    #[cfg(windows)]
                    self.render_windows_body(ui, &snap);

                    #[cfg(target_os = "macos")]
                    self.render_macos_body(ui, &snap);

                    if let Some((msg, at)) = &self.ui_notice {
                        if at.elapsed() < Duration::from_secs(3) {
                            ui.add_space(8.0);
                            ui.colored_label(Color32::from_rgb(72, 224, 152), msg);
                        }
                    }
                    if let Some(err) = self.ui_error.as_deref().or(snap.last_error.as_deref()) {
                        ui.add_space(8.0);
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(64, 28, 32))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(10.0)
                            .show(ui, |ui| {
                                ui.colored_label(
                                    Color32::from_rgb(255, 165, 165),
                                    format!("提示: {err}"),
                                );
                            });
                    }
                });
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_save(true);
        self.controller.stop();
    }
}

impl MyLinkDesktopApp {
    fn render_header(&mut self, ui: &mut egui::Ui, snap: &backend::StatusSnapshot) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                #[cfg(windows)]
                let title = "MyLink · Windows 主控端";
                #[cfg(target_os = "macos")]
                let title = "MyLink · macOS 接收端";
                #[cfg(not(any(windows, target_os = "macos")))]
                let title = "MyLink";

                ui.label(RichText::new(title).size(19.0).strong().color(Color32::WHITE));
                ui.horizontal(|ui| {
                    let (dot_color, badge) = if snap.connected && !snap.paused {
                        (Color32::from_rgb(56, 224, 152), snap.status_text.as_str())
                    } else if snap.paused {
                        (Color32::from_rgb(245, 185, 72), "已暂停穿屏（连接保持）")
                    } else if snap.running {
                        (Color32::from_rgb(96, 165, 250), snap.status_text.as_str())
                    } else {
                        (Color32::from_rgb(130, 140, 158), "未启动")
                    };
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 4.5, dot_color);
                    ui.label(RichText::new(badge).size(12.5).color(Color32::from_rgb(198, 208, 224)));

                    #[cfg(windows)]
                    if snap.connected {
                        let focus_txt = if snap.remote_focus {
                            "当前控制: macOS"
                        } else {
                            "当前控制: Windows"
                        };
                        ui.separator();
                        ui.label(
                            RichText::new(focus_txt)
                                .size(12.0)
                                .color(Color32::from_rgb(142, 220, 195)),
                        );
                    }
                });
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                #[cfg(windows)]
                let hide_label = "隐藏到托盘";
                #[cfg(not(windows))]
                let hide_label = "隐藏到菜单栏";
                if self.tray.is_some()
                    && ui
                        .button(hide_label)
                        .on_hover_text("后台保持运行，点击图标可随时恢复窗口")
                        .clicked()
                {
                    self.hidden_to_tray = true;
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }

                #[cfg(windows)]
                let start_label = "启动连接";
                #[cfg(not(windows))]
                let start_label = "启动监听";

                if snap.running {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("停止").color(Color32::WHITE))
                                .fill(Color32::from_rgb(175, 58, 64)),
                        )
                        .clicked()
                    {
                        self.controller.stop();
                        self.ui_error = None;
                    }
                } else if ui
                    .add(
                        egui::Button::new(RichText::new(start_label).color(Color32::WHITE))
                            .fill(Color32::from_rgb(32, 138, 96)),
                    )
                    .clicked()
                {
                    self.flush_save(true);
                    self.ui_error = None;
                    if let Err(e) = self.controller.start(self.cfg.clone()) {
                        self.ui_error = Some(format!("{e:#}"));
                    }
                }

                #[cfg(windows)]
                if snap.running {
                    let pause_lbl = if snap.paused { "恢复穿屏" } else { "暂停穿屏" };
                    if ui.button(pause_lbl).clicked() {
                        self.controller.set_paused(!snap.paused);
                    }
                }
            });
        });
    }

    #[cfg(windows)]
    fn render_windows_body(&mut self, ui: &mut egui::Ui, snap: &backend::StatusSnapshot) {
        // Card 1: Interactive Display Arrangement
        section_card(ui, "屏幕位置排列（支持拖拽调整）", |ui| {
            let changed = layout_canvas::show_layout_canvas(
                ui,
                &mut self.canvas,
                snap,
                &mut self.cfg.mac_edge,
                &mut self.cfg.edge_offset,
            );
            if changed {
                self.mark_dirty();
            }
        });

        ui.add_space(10.0);

        // Card 2: Connection Configuration
        section_card(ui, "连接配置", |ui| {
            egui::Grid::new("win_conn_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Mac 配对 PIN:");
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.cfg.pin)
                                .hint_text("输入 Mac 端显示的 6 位 PIN")
                                .desired_width(170.0),
                        );
                        if resp.changed() {
                            self.mark_dirty();
                        }
                        if snap.running && ui.button("应用并重连").clicked() {
                            self.flush_save(true);
                            self.ui_error = None;
                            if let Err(e) = self.controller.start(self.cfg.clone()) {
                                self.ui_error = Some(format!("{e:#}"));
                            } else {
                                self.set_notice("已使用新配置重连");
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("Mac 地址 (可选):");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.cfg.peer)
                            .hint_text("留空自动 mDNS 发现，或填 192.168.1.123:24800")
                            .desired_width(300.0),
                    );
                    if resp.changed() {
                        self.mark_dirty();
                    }
                    ui.end_row();

                    ui.label("发包批处理 (ms):");
                    ui.horizontal(|ui| {
                        if ui
                            .add(egui::Slider::new(&mut self.cfg.batch_ms, 0..=100).suffix(" ms"))
                            .changed()
                        {
                            self.mark_dirty();
                        }
                        ui.label(
                            RichText::new("Wi-Fi 不稳推荐 80ms，内含 16ms 曲线采样")
                                .size(11.0)
                                .color(Color32::from_rgb(142, 152, 170)),
                        );
                    });
                    ui.end_row();
                });
        });

        ui.add_space(10.0);

        // Card 3: Feel & Keymap Tuning (live-applied!)
        section_card(ui, "手感与键位（拖动即刻生效）", |ui| {
            egui::Grid::new("win_feel_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("键位映射:");
                    ui.horizontal(|ui| {
                        for (preset, name) in [
                            (mylink_core::KeyMapPreset::CtrlAsCmd, "Ctrl → Cmd (推荐)"),
                            (mylink_core::KeyMapPreset::AltAsCmd, "Alt → Cmd"),
                            (mylink_core::KeyMapPreset::Physical, "保持原物理键"),
                        ] {
                            if ui
                                .selectable_label(self.cfg.keymap == preset, name)
                                .clicked()
                                && self.cfg.keymap != preset
                            {
                                self.cfg.keymap = preset;
                                self.mark_dirty();
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("穿屏边缘阻力:");
                    if ui
                        .add(
                            egui::Slider::new(&mut self.cfg.edge_resistance_px, 0.0..=24.0)
                                .suffix(" px")
                                .fixed_decimals(1),
                        )
                        .changed()
                    {
                        self.mark_dirty();
                    }
                    ui.end_row();

                    ui.label("Mac 指针速度:");
                    if ui
                        .add(
                            egui::Slider::new(&mut self.cfg.pointer_speed, 0.3..=2.5)
                                .suffix("×")
                                .fixed_decimals(2),
                        )
                        .changed()
                    {
                        self.mark_dirty();
                    }
                    ui.end_row();

                    ui.label("Mac 滚轮速度:");
                    if ui
                        .add(
                            egui::Slider::new(&mut self.cfg.scroll_speed, 0.3..=2.5)
                                .suffix("×")
                                .fixed_decimals(2),
                        )
                        .changed()
                    {
                        self.mark_dirty();
                    }
                    ui.end_row();
                });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut self.cfg.host_auto_start, "打开软件时自动连接")
                    .changed()
                {
                    self.mark_dirty();
                }
                if ui
                    .checkbox(&mut self.cfg.start_minimized, "启动时最小化到系统托盘")
                    .changed()
                {
                    self.mark_dirty();
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new("快捷键：Ctrl+Alt+Shift+Tab 切换屏幕 · Ctrl+Alt+Shift+Esc 紧急返回 Windows")
                    .size(11.5)
                    .color(Color32::from_rgb(142, 152, 170)),
            );
        });
    }

    #[cfg(target_os = "macos")]
    fn render_macos_body(&mut self, ui: &mut egui::Ui, snap: &backend::StatusSnapshot) {
        // Accessibility permission card if not yet granted
        if !snap.accessibility_trusted {
            egui::Frame::NONE
                .fill(Color32::from_rgb(76, 52, 20))
                .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(230, 165, 55)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(12.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("需要授予 macOS「辅助功能」权限")
                                    .strong()
                                    .color(Color32::from_rgb(255, 224, 150)),
                            );
                            ui.label(
                                RichText::new("请在 系统设置 → 隐私与安全性 → 辅助功能 中勾选 MyLink，然后点击启动。")
                                    .size(12.0)
                                    .color(Color32::from_rgb(235, 215, 175)),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("打开系统设置").clicked() {
                                backend::open_accessibility_settings();
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }

        // Card 1: Pairing PIN & LAN info
        section_card(ui, "配对码与网络信息", |ui| {
            ui.horizontal(|ui| {
                ui.label("固定配对 PIN:");
                ui.label(
                    RichText::new(&self.cfg.receiver_pin)
                        .size(24.0)
                        .strong()
                        .monospace()
                        .color(Color32::from_rgb(72, 224, 152)),
                );
                if ui.button("复制").clicked() {
                    ui.ctx().copy_text(self.cfg.receiver_pin.clone());
                    self.set_notice("已复制配对 PIN");
                }
                if ui.button("重新生成").clicked() {
                    self.cfg.receiver_pin = config::generate_pin();
                    self.mark_dirty();
                    if snap.running {
                        self.flush_save(true);
                        let _ = self.controller.start(self.cfg.clone());
                    }
                    self.set_notice("已生成新 PIN 并重启监听");
                }
            });
            ui.add_space(6.0);
            egui::Grid::new("mac_net_grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("自定义 PIN:");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.cfg.receiver_pin)
                                .desired_width(140.0),
                        )
                        .changed()
                    {
                        self.mark_dirty();
                    }
                    ui.end_row();

                    ui.label("监听端口:");
                    let mut port_val = self.cfg.listen_port as u32;
                    if ui
                        .add(egui::DragValue::new(&mut port_val).range(1024..=65535))
                        .changed()
                    {
                        self.cfg.listen_port = port_val as u16;
                        self.mark_dirty();
                    }
                    ui.end_row();

                    ui.label("本机局域网地址:");
                    let addrs = snap
                        .local_ips
                        .iter()
                        .map(|ip| format!("{ip}:{}", self.cfg.listen_port))
                        .collect::<Vec<_>>()
                        .join("  /  ");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&addrs).monospace());
                        if ui.button("复制地址").clicked() {
                            if let Some(ip) = snap.local_ips.first() {
                                ui.ctx()
                                    .copy_text(format!("{ip}:{}", self.cfg.listen_port));
                                self.set_notice("已复制本机地址");
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("已检测显示器:");
                    let disp_txt = snap
                        .mac_displays
                        .iter()
                        .map(|d| format!("{} ({:.0}×{:.0})", d.name, d.bounds.w, d.bounds.h))
                        .collect::<Vec<_>>()
                        .join("，");
                    ui.label(if disp_txt.is_empty() {
                        "未检测到".into()
                    } else {
                        disp_txt
                    });
                    ui.end_row();
                });
        });

        ui.add_space(10.0);

        // Card 2: Receiver Input Preferences
        section_card(ui, "接收端输入与平滑设置", |ui| {
            let mut restart_needed = false;
            if ui
                .checkbox(&mut self.cfg.natural_scroll, "启用自然滚动 (Natural Scroll)")
                .changed()
            {
                self.mark_dirty();
                restart_needed = true;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("指针平滑模式:");
                if ui
                    .selectable_label(
                        matches!(self.cfg.smooth_mode, config::SmoothMode::Auto),
                        "自动 120Hz (推荐)",
                    )
                    .clicked()
                {
                    self.cfg.smooth_mode = config::SmoothMode::Auto;
                    self.mark_dirty();
                    restart_needed = true;
                }
                if ui
                    .selectable_label(
                        matches!(self.cfg.smooth_mode, config::SmoothMode::Off),
                        "关闭 (直通)",
                    )
                    .clicked()
                {
                    self.cfg.smooth_mode = config::SmoothMode::Off;
                    self.mark_dirty();
                    restart_needed = true;
                }
                let is_fixed = matches!(self.cfg.smooth_mode, config::SmoothMode::Fixed(_));
                if ui.selectable_label(is_fixed, "自定义").clicked() && !is_fixed {
                    self.cfg.smooth_mode = config::SmoothMode::Fixed(80);
                    self.mark_dirty();
                    restart_needed = true;
                }
            });
            if let config::SmoothMode::Fixed(ref mut ms) = self.cfg.smooth_mode {
                ui.add_space(4.0);
                if ui
                    .add(egui::Slider::new(ms, 16..=120).suffix(" ms"))
                    .changed()
                {
                    self.mark_dirty();
                    restart_needed = true;
                }
            }
            ui.add_space(6.0);
            if ui
                .checkbox(&mut self.cfg.receiver_auto_start, "打开软件时自动开始监听")
                .changed()
            {
                self.mark_dirty();
            }
            if restart_needed && snap.running {
                self.flush_save(true);
                let _ = self.controller.start(self.cfg.clone());
                self.set_notice("已应用新设置并保持监听");
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("说明：离开 Mac 屏幕时自动隐藏光标；Windows 按 Caps Lock 自动触发 macOS 原生 Control+Space 输入法切换。")
                    .size(11.5)
                    .color(Color32::from_rgb(142, 152, 170)),
            );
        });
    }
}

fn section_card(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(Color32::from_rgb(26, 31, 41))
        .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 68)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(title)
                    .size(13.5)
                    .strong()
                    .color(Color32::from_rgb(218, 226, 240)),
            );
            ui.add_space(6.0);
            content(ui);
        });
}

fn apply_visual_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::from_rgb(17, 20, 27);
    visuals.window_fill = Color32::from_rgb(24, 28, 38);
    visuals.selection.bg_fill = Color32::from_rgb(36, 120, 210);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(35, 42, 56);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(46, 56, 74);
    ctx.set_visuals(visuals);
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
    let size = [640.0, 650.0];
    #[cfg(not(windows))]
    let size = [540.0, 480.0];

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MyLink 跨屏键鼠")
            .with_inner_size(size)
            .with_min_inner_size([460.0, 420.0])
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
