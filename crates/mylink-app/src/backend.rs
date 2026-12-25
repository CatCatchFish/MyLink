//! Background Tokio service controller for Windows Host and macOS Receiver.

use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mylink_core::DisplayInfo;

use crate::config::AppConfig;

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct StatusSnapshot {
    pub running: bool,
    pub connected: bool,
    pub paused: bool,
    pub remote_focus: bool,
    pub peer_name: String,
    pub peer_addr: String,
    pub status_text: String,
    pub last_error: Option<String>,
    pub win_displays: Vec<DisplayInfo>,
    pub mac_displays: Vec<DisplayInfo>,
    pub local_ips: Vec<String>,
    pub accessibility_trusted: bool,
}

/// Detects primary LAN IPv4 address without external dependencies.
pub fn detect_local_ipv4s() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                if !local.ip().is_loopback() {
                    ips.push(local.ip().to_string());
                }
            }
        }
    }
    if ips.is_empty() {
        ips.push("127.0.0.1".into());
    }
    ips
}

#[cfg(windows)]
pub struct ServiceController {
    runtime: tokio::runtime::Runtime,
    status: Arc<Mutex<StatusSnapshot>>,
    router: Arc<Mutex<Option<Arc<Mutex<mylink_router::HostRouter>>>>>,
    clipboard_enabled: Arc<AtomicBool>,
    stop_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[cfg(windows)]
impl ServiceController {
    pub fn new(clipboard_sync: bool) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let win_displays = mylink_input::windows::enumerate_displays()
            .map(|g| g.displays)
            .unwrap_or_default();
        let status = StatusSnapshot {
            status_text: "未启动".into(),
            win_displays,
            local_ips: detect_local_ipv4s(),
            accessibility_trusted: true,
            ..Default::default()
        };
        Ok(Self {
            runtime,
            status: Arc::new(Mutex::new(status)),
            router: Arc::new(Mutex::new(None)),
            clipboard_enabled: Arc::new(AtomicBool::new(clipboard_sync)),
            stop_tx: Mutex::new(None),
        })
    }

    pub fn snapshot(&self) -> StatusSnapshot {
        self.status.lock().unwrap().clone()
    }

    pub fn is_running(&self) -> bool {
        self.status.lock().unwrap().running
    }

    pub fn apply_live_config(&self, cfg: &AppConfig) {
        self.clipboard_enabled
            .store(cfg.clipboard_sync, Ordering::Release);
        if let Some(router) = self.router.lock().unwrap().as_ref() {
            router.lock().unwrap().update_config(cfg.to_router_config());
        }
    }

    pub fn toggle_focus(&self) {
        if let Some(router) = self.router.lock().unwrap().as_ref() {
            let mut g = router.lock().unwrap();
            g.toggle_focus();
        }
    }

    pub fn set_paused(&self, paused: bool) {
        if let Some(router) = self.router.lock().unwrap().as_ref() {
            router.lock().unwrap().set_paused(paused);
        }
        if let Ok(mut st) = self.status.lock() {
            st.paused = paused;
            if paused {
                st.remote_focus = false;
            }
        }
    }

    pub fn stop(&self) {
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        *self.router.lock().unwrap() = None;
        if let Ok(mut st) = self.status.lock() {
            st.running = false;
            st.connected = false;
            st.remote_focus = false;
            st.status_text = "已停止".into();
        }
    }

    pub fn start(&self, cfg: AppConfig) -> anyhow::Result<()> {
        self.stop();

        let pin = cfg.pin.trim().to_string();
        anyhow::ensure!(pin.len() >= 6, "配对 PIN 至少需要 6 位字符");
        let peer_override = if cfg.peer.trim().is_empty() {
            None
        } else {
            let addr: std::net::SocketAddr = cfg
                .peer
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("Mac 地址格式应为 IP:端口，例如 192.168.1.123:24800"))?;
            Some(addr)
        };

        let win_geom = mylink_input::windows::enumerate_displays()?;
        let router_cfg = cfg.to_router_config();
        let batch = std::time::Duration::from_millis(cfg.batch_ms);

        let router = Arc::new(Mutex::new(mylink_router::HostRouter::new(
            router_cfg,
            win_geom.clone(),
        )));
        *self.router.lock().unwrap() = Some(router.clone());

        {
            let mut st = self.status.lock().unwrap();
            st.running = true;
            st.connected = false;
            st.paused = false;
            st.remote_focus = false;
            st.last_error = None;
            st.win_displays = win_geom.displays;
            st.status_text = "正在启动主控服务...".into();
        }

        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        *self.stop_tx.lock().unwrap() = Some(stop_tx);
        self.clipboard_enabled
            .store(cfg.clipboard_sync, Ordering::Release);

        let status = self.status.clone();
        let router_slot = self.router.clone();
        let clipboard_enabled = self.clipboard_enabled.clone();

        self.runtime.spawn(async move {
            use mylink_cli::{session, ClipboardSync, InputQueue};
            use mylink_input::windows::WinHostCapture;
            use mylink_input::HostCapture;
            use mylink_router::RouterOutput;
            use std::sync::OnceLock;
            use std::time::Duration;
            use tokio::sync::Notify;

            let queue = Arc::new(if batch >= Duration::from_millis(32) {
                InputQueue::with_move_bucket(Duration::from_millis(16), 6)
            } else {
                InputQueue::default()
            });
            let producer = queue.clone();
            let capture_slot: Arc<OnceLock<std::sync::Weak<WinHostCapture>>> =
                Arc::new(OnceLock::new());
            let overflow = Arc::new(Notify::new());

            let router_cb = router.clone();
            let capture_cb = capture_slot.clone();
            let overflow_cb = overflow.clone();
            let status_cb = status.clone();

            let capture = match WinHostCapture::start(Arc::new(move |ev| {
                let mut guard = router_cb.lock().unwrap_or_else(|e| e.into_inner());
                let disp = guard.on_local_event(ev);
                for out in guard.take_outputs() {
                    match out {
                        RouterOutput::SetCaptureMode { mode, warp_to } => {
                            if let Some(cap) = capture_cb.get().and_then(std::sync::Weak::upgrade) {
                                if cap.set_mode(mode, warp_to).is_err() {
                                    overflow_cb.notify_one();
                                }
                            }
                        }
                        RouterOutput::Send(msg) => {
                            if producer.push(msg).is_err() {
                                overflow_cb.notify_one();
                            }
                        }
                        RouterOutput::FocusChanged { remote, .. } => {
                            if let Ok(mut st) = status_cb.try_lock() {
                                st.remote_focus = remote;
                            }
                        }
                    }
                }
                disp
            })) {
                Ok(cap) => Arc::new(cap),
                Err(e) => {
                    tracing::error!("Windows host capture hook failed to start: {e:#}");
                    let mut st = status.lock().unwrap();
                    st.running = false;
                    st.last_error = Some(format!("Windows 键鼠钩子启动失败: {e:#}"));
                    st.status_text = "启动失败".into();
                    *router_slot.lock().unwrap() = None;
                    return;
                }
            };
            let _ = capture_slot.set(Arc::downgrade(&capture));

            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }

                let target_addr = match peer_override {
                    Some(addr) => addr,
                    None => {
                        {
                            let mut st = status.lock().unwrap();
                            st.connected = false;
                            st.status_text = "正在通过 mDNS 发现局域网 Mac...".into();
                        }
                        let found = tokio::select! {
                            _ = &mut stop_rx => break,
                            res = mylink_net::discover_receiver(Duration::from_secs(5)) => res,
                        };
                        match found {
                            Ok(peer) => peer.addr,
                            Err(e) => {
                                {
                                    let mut st = status.lock().unwrap();
                                    st.status_text = "未发现 Mac，2 秒后重试...".into();
                                    st.last_error = Some(format!("{e}"));
                                }
                                tokio::select! {
                                    _ = &mut stop_rx => break,
                                    _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                                }
                            }
                        }
                    }
                };

                {
                    let mut st = status.lock().unwrap();
                    st.status_text = format!("正在连接 {target_addr}...");
                }
                let ch_res = tokio::select! {
                    _ = &mut stop_rx => break,
                    res = mylink_net::connect_to_receiver(target_addr, &pin) => res,
                };
                let channel = match ch_res {
                    Ok(ch) => ch,
                    Err(e) => {
                        {
                            let mut st = status.lock().unwrap();
                            st.connected = false;
                            st.status_text = "连接失败，2 秒后重试...".into();
                            st.last_error = Some(format!("{e:#}"));
                        }
                        tokio::select! {
                            _ = &mut stop_rx => break,
                            _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                        }
                    }
                };

                let mac_geom = mylink_core::DesktopGeometry::new(channel.peer_displays.clone());
                {
                    let mut st = status.lock().unwrap();
                    st.connected = true;
                    st.peer_name = channel.peer_name.clone();
                    st.peer_addr = target_addr.to_string();
                    st.mac_displays = mac_geom.displays.clone();
                    st.last_error = None;
                    st.status_text = format!("已连接 {}", channel.peer_name);
                }

                queue.reset(false);
                router.lock().unwrap().on_peer_connected(mac_geom);

                let (clip_tx, clip_rx) = tokio::sync::mpsc::channel(4);
                let clip_sync = ClipboardSync::start(clipboard_enabled.clone(), clip_tx);

                let mut stopped = false;
                let result = tokio::select! {
                    _ = &mut stop_rx => {
                        stopped = true;
                        Ok(())
                    }
                    res = session::host(
                        channel,
                        &queue,
                        batch,
                        clip_rx,
                        |geom| {
                            if let Ok(mut st) = status.lock() {
                                st.mac_displays = geom.displays.clone();
                            }
                            router.lock().unwrap().update_mac_geometry(geom);
                        },
                        |text| clip_sync.apply_remote(text),
                    ) => res,
                    _ = overflow.notified() => Err(anyhow::anyhow!("输入队列饱和或捕获模式切换失败")),
                };
                drop(clip_sync);

                let outputs = {
                    let mut guard = router.lock().unwrap_or_else(|e| e.into_inner());
                    guard.on_peer_disconnected();
                    guard.drain_outputs()
                };
                for out in outputs {
                    if let RouterOutput::SetCaptureMode { mode, warp_to } = out {
                        let _ = capture.set_mode(mode, warp_to);
                    }
                }

                if stopped {
                    break;
                }

                {
                    let mut st = status.lock().unwrap();
                    st.connected = false;
                    st.remote_focus = false;
                    if let Err(e) = result {
                        st.last_error = Some(format!("{e:#}"));
                    }
                    st.status_text = "连接已断开，2 秒后自动重连...".into();
                }
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
            }

            capture.stop();
            *router_slot.lock().unwrap() = None;
            if let Ok(mut st) = status.lock() {
                st.running = false;
                st.connected = false;
                st.remote_focus = false;
                st.status_text = "已停止".into();
            }
        });

        Ok(())
    }
}

#[cfg(windows)]
impl Drop for ServiceController {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "macos")]
pub struct ServiceController {
    runtime: tokio::runtime::Runtime,
    status: Arc<Mutex<StatusSnapshot>>,
    clipboard_enabled: Arc<AtomicBool>,
    stop_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[cfg(target_os = "macos")]
impl ServiceController {
    pub fn new(clipboard_sync: bool) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let mac_displays = mylink_input::macos::enumerate_displays()
            .map(|g| g.displays)
            .unwrap_or_default();
        let trusted = mylink_input::macos::is_accessibility_trusted();
        let status = StatusSnapshot {
            status_text: "未启动".into(),
            mac_displays,
            local_ips: detect_local_ipv4s(),
            accessibility_trusted: trusted,
            ..Default::default()
        };
        Ok(Self {
            runtime,
            status: Arc::new(Mutex::new(status)),
            clipboard_enabled: Arc::new(AtomicBool::new(clipboard_sync)),
            stop_tx: Mutex::new(None),
        })
    }

    pub fn snapshot(&self) -> StatusSnapshot {
        let mut snap = self.status.lock().unwrap().clone();
        snap.accessibility_trusted = mylink_input::macos::is_accessibility_trusted();
        snap
    }

    pub fn is_running(&self) -> bool {
        self.status.lock().unwrap().running
    }

    pub fn apply_live_config(&self, cfg: &AppConfig) {
        self.clipboard_enabled
            .store(cfg.clipboard_sync, Ordering::Release);
    }

    pub fn stop(&self) {
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Ok(mut st) = self.status.lock() {
            st.running = false;
            st.connected = false;
            st.status_text = "已停止".into();
        }
    }

    pub fn start(&self, cfg: AppConfig) -> anyhow::Result<()> {
        self.stop();

        let pin = cfg.receiver_pin.trim().to_string();
        anyhow::ensure!(pin.len() >= 6, "配对 PIN 至少需要 6 位字符");
        if !mylink_input::macos::is_accessibility_trusted() {
            anyhow::bail!("尚未授予 macOS 辅助功能权限，请先在系统设置中勾选 MyLink 后再启动");
        }

        let displays = mylink_input::macos::enumerate_displays()?;
        let listener = mylink_net::ReceiverListener::bind(cfg.listen_port)?;
        let port = listener.local_addr()?.port();

        {
            let mut st = self.status.lock().unwrap();
            st.running = true;
            st.connected = false;
            st.last_error = None;
            st.mac_displays = displays.displays.clone();
            st.local_ips = detect_local_ipv4s();
            st.status_text = format!("监听中 (端口 {port})，等待 Windows 连接...");
        }

        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        *self.stop_tx.lock().unwrap() = Some(stop_tx);
        self.clipboard_enabled
            .store(cfg.clipboard_sync, Ordering::Release);

        let status = self.status.clone();
        let clipboard_enabled = self.clipboard_enabled.clone();
        let natural_scroll = cfg.natural_scroll;
        let smooth_ms = cfg.smooth_mode.to_option();

        self.runtime.spawn(async move {
            use mylink_cli::{motion, session, ClipboardSync, InputQueue};
            use mylink_input::macos::{enumerate_displays, MacInjector};
            use mylink_protocol::WireMessage;
            use std::time::Duration;

            let _mdns = mylink_net::MdnsAdvertiser::start(port).ok();
            let acceptor = listener.acceptor();
            let cert_sha256 = listener.cert_sha256();

            let (ready, initialized) = tokio::sync::oneshot::channel();
            let inbox = Arc::new(InputQueue::with_move_bucket(Duration::ZERO, 12));
            let inbox_worker = inbox.clone();
            let runtime = tokio::runtime::Handle::current();
            let (worker_stop, worker_stopped) = tokio::sync::oneshot::channel::<()>();

            let worker = match std::thread::Builder::new()
                .name("mylink-mac-inject".into())
                .spawn(move || {
                    mylink_input::macos::elevate_thread_qos();
                    let mut injector = match MacInjector::new(natural_scroll) {
                        Ok(inj) => inj,
                        Err(e) => {
                            let _ = ready.send(Err(e));
                            return;
                        }
                    };
                    let _ = ready.send(Ok(()));
                    let m = motion::Motion::new(smooth_ms);
                    runtime.block_on(m.run(&inbox_worker, worker_stopped, |msg| match msg {
                        WireMessage::FocusEnter { x, y, .. } => injector.focus_enter(x, y),
                        WireMessage::FocusLeave { epoch } => injector.focus_leave(epoch != 0),
                        WireMessage::PointerMove { x, y, dx, dy, .. } => {
                            injector.move_pointer(x, y, dx, dy);
                        }
                        WireMessage::Button {
                            button, pressed, ..
                        } => injector.button(button, pressed),
                        WireMessage::Scroll { dx, dy, .. } => injector.scroll(dx, dy),
                        WireMessage::Key { code, pressed, .. } => injector.key(code, pressed),
                        _ => {}
                    }));
                }) {
                Ok(w) => w,
                Err(e) => {
                    tracing::error!("macOS injection worker thread failed to spawn: {e:#}");
                    let mut st = status.lock().unwrap();
                    st.running = false;
                    st.last_error = Some(format!("注入线程启动失败: {e:#}"));
                    st.status_text = "启动失败".into();
                    return;
                }
            };

            if let Err(e) = initialized
                .await
                .map_err(|_| anyhow::anyhow!("注入线程提前退出"))
                .and_then(|r| r)
            {
                tracing::error!("macOS injector initialization failed: {e:#}");
                let mut st = status.lock().unwrap();
                st.running = false;
                st.last_error = Some(format!("{e:#}"));
                st.status_text = "启动失败".into();
                let _ = worker.join();
                return;
            }

            let mut sessions = tokio::task::JoinSet::new();
            let mut has_active = false;
            let mut handshakes = tokio::task::JoinSet::new();
            let mut arrival = 0u64;
            let mut newest = 0u64;

            loop {
                let replacement = tokio::select! {
                    biased;
                    _ = &mut stop_rx => {
                        sessions.shutdown().await;
                        let _ = worker_stop.send(());
                        let _ = worker.join();
                        break;
                    }
                    _ = sessions.join_next(), if !sessions.is_empty() => {
                        None
                    }
                    result = handshakes.join_next(), if !handshakes.is_empty() => {
                        match result {
                            Some(Ok((id, Ok(Ok(ch))))) if id > newest => {
                                newest = id;
                                Some(ch)
                            }
                            _ => continue,
                        }
                    }
                    accepted = listener.accept_raw() => {
                        let (stream, remote) = match accepted {
                            Ok(pair) => pair,
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                continue;
                            }
                        };
                        if handshakes.len() >= 4 {
                            drop(stream);
                            continue;
                        }
                        arrival += 1;
                        let pin = pin.clone();
                        let acceptor = acceptor.clone();
                        let current = enumerate_displays()
                            .map(|g| g.displays)
                            .unwrap_or_else(|_| displays.displays.clone());
                        handshakes.spawn(async move {
                            let auth = mylink_net::authenticate_incoming(
                                stream,
                                remote,
                                acceptor,
                                cert_sha256,
                                &pin,
                                current,
                            );
                            (arrival, tokio::time::timeout(Duration::from_secs(5), auth).await)
                        });
                        continue;
                    }
                };

                if has_active {
                    sessions.shutdown().await;
                    has_active = false;
                    inbox.reset(true);
                    if let Ok(mut st) = status.lock() {
                        st.connected = false;
                        st.status_text = format!("监听中 (端口 {port})，等待 Windows 重连...");
                    }
                }
                let Some(channel) = replacement else {
                    continue;
                };
                if let Ok(mut st) = status.lock() {
                    st.connected = true;
                    st.peer_name = channel.peer_name.clone();
                    st.peer_addr = channel.remote_addr.to_string();
                    st.last_error = None;
                    st.status_text = format!("已连接 Windows: {}", channel.peer_name);
                }

                let queue = inbox.clone();
                let st_err = status.clone();
                let clip_flag = clipboard_enabled.clone();
                sessions.spawn(async move {
                    let (clip_tx, clip_rx) = tokio::sync::mpsc::channel(4);
                    let clip_sync = ClipboardSync::start(clip_flag, clip_tx);
                    if let Err(e) = session::receiver(
                        channel,
                        &queue,
                        session::LIVENESS,
                        clip_rx,
                        |text| clip_sync.apply_remote(text),
                    )
                    .await
                    {
                        if let Ok(mut st) = st_err.lock() {
                            st.last_error = Some(format!("{e:#}"));
                        }
                    }
                    drop(clip_sync);
                });
                has_active = true;
            }

            if let Ok(mut st) = status.lock() {
                st.running = false;
                st.connected = false;
                st.status_text = "已停止".into();
            }
        });

        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl Drop for ServiceController {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "macos")]
pub fn open_accessibility_settings() {
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn();
}
