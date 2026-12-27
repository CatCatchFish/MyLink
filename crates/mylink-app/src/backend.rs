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
    pub connected_since: Option<std::time::Instant>,
    pub disconnects: u32,
    pub listen_port: Option<u16>,
    #[cfg(windows)]
    pub mac_preview: Option<Arc<Vec<u8>>>,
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

impl StatusSnapshot {
    fn disconnected(&mut self, reason: &str) {
        if self.connected {
            self.disconnects += 1;
        }
        self.connected = false;
        self.connected_since = None;
        self.last_error = Some(reason.into());
        tracing::warn!("Session with {} ended: {reason}", self.peer_addr);
    }
}

// Cancellation is asynchronous. Do not bind a replacement listener or install
// a new hook until the previous task has dropped its socket and stopped writing status.
#[derive(Default)]
struct ServiceTask {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ServiceTask {
    fn shutdown(&mut self, runtime: &tokio::runtime::Runtime) -> anyhow::Result<()> {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.as_mut() {
            let result = runtime.block_on(async {
                tokio::time::timeout(std::time::Duration::from_millis(800), task).await
            });
            let result = result.map_err(|_| anyhow::anyhow!("服务正在停止，请稍后重试"))?;
            self.task = None;
            if let Err(e) = result {
                tracing::error!("Background service exited: {e}");
            }
        }
        Ok(())
    }
}

/// One cancellable sleep per failed attempt. A successful handshake clears
/// the previous outage so the next disconnect gets a quick first retry.
#[cfg(any(windows, test))]
#[derive(Default)]
struct RetryDelay(usize);

#[cfg(any(windows, test))]
impl RetryDelay {
    fn next(&mut self) -> std::time::Duration {
        const SECONDS: [u64; 5] = [1, 2, 4, 8, 12];
        let delay = SECONDS[self.0];
        self.0 = (self.0 + 1).min(SECONDS.len() - 1);
        std::time::Duration::from_secs(delay)
    }
    fn connected(&mut self) {
        self.0 = 0;
    }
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
    notify_tray: Arc<dyn Fn() + Send + Sync>,
    runtime: tokio::runtime::Runtime,
    status: Arc<Mutex<StatusSnapshot>>,
    router: Arc<Mutex<Option<Arc<Mutex<mylink_router::HostRouter>>>>>,
    clipboard_enabled: Arc<AtomicBool>,
    service: Mutex<ServiceTask>,
}

#[cfg(windows)]
impl ServiceController {
    pub fn new(
        clipboard_sync: bool,
        notify_tray: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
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
            notify_tray: Arc::new(notify_tray),
            runtime,
            status: Arc::new(Mutex::new(status)),
            router: Arc::new(Mutex::new(None)),
            clipboard_enabled: Arc::new(AtomicBool::new(clipboard_sync)),
            service: Mutex::default(),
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
        let mut service = self.service.lock().unwrap();
        if let Err(e) = service.shutdown(&self.runtime) {
            tracing::warn!("{e}");
            self.status.lock().unwrap().last_error = Some(e.to_string());
            return;
        }
        *self.router.lock().unwrap() = None;
        if let Ok(mut st) = self.status.lock() {
            st.running = false;
            st.connected = false;
            st.remote_focus = false;
            st.last_error = None;
            st.listen_port = None;
            st.status_text = "已停止".into();
        }
    }

    pub fn start(&self, cfg: AppConfig) -> anyhow::Result<()> {
        let pin = cfg.pin.trim().to_string();
        anyhow::ensure!(pin.len() >= 6, "配对 PIN 至少需要 6 位字符");
        let peer_override = if cfg.peer.trim().is_empty() {
            None
        } else {
            let normalized = cfg
                .peer
                .trim()
                .replace('：', ":")
                .replace('。', ".");
            let addr: std::net::SocketAddr = if let Ok(sa) = normalized.parse() {
                sa
            } else if let Ok(ip) = normalized.parse::<std::net::IpAddr>() {
                std::net::SocketAddr::new(ip, mylink_net::DEFAULT_PORT)
            } else {
                anyhow::bail!("Mac 地址格式应为 IP 或 IP:端口，例如 192.168.1.123:24800");
            };
            Some(addr)
        };

        let win_geom = mylink_input::windows::enumerate_displays()?;
        let mut service = self.service.lock().unwrap();
        service.shutdown(&self.runtime)?;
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
            st.connected_since = None;
            st.paused = false;
            st.remote_focus = false;
            st.last_error = None;
            st.win_displays = win_geom.displays;
            st.status_text = "正在启动主控服务...".into();
        }

        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        service.stop = Some(stop_tx);
        self.clipboard_enabled
            .store(cfg.clipboard_sync, Ordering::Release);

        // The Windows tray has no refresh timer. Wake it only on status transitions.
        let notify_tray = self.notify_tray.clone();
        let status = self.status.clone();
        let router_slot = self.router.clone();
        let clipboard_enabled = self.clipboard_enabled.clone();

        service.task = Some(self.runtime.spawn(async move {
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
                    st.listen_port = None;
                    st.last_error = Some(format!("Windows 键鼠钩子启动失败: {e:#}"));
                    st.status_text = "启动失败".into();
                    drop(st);
                    *router_slot.lock().unwrap() = None;
                    notify_tray();
                    return;
                }
            };
            let _ = capture_slot.set(Arc::downgrade(&capture));
            let mut retry = RetryDelay::default();

            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }

                let addresses = match peer_override {
                    Some(addr) => vec![addr],
                    None => {
                        {
                            let mut st = status.lock().unwrap();
                            st.connected = false;
                            st.status_text = "正在通过 mDNS 发现局域网 Mac...".into();
                        }
                        notify_tray();
                        let found = tokio::select! {
                            _ = &mut stop_rx => break,
                            res = mylink_net::discover_receiver(Duration::from_secs(5)) => res,
                        };
                        match found {
                            Ok(peer) => peer.addresses,
                            Err(e) => {
                                let delay = retry.next();
                                {
                                    let mut st = status.lock().unwrap();
                                    st.status_text = format!("未发现 Mac，{} 秒后重试...", delay.as_secs());
                                    st.last_error = Some(format!("{e}"));
                                }
                                notify_tray();
                                tokio::select! {
                                    _ = &mut stop_rx => break,
                                    _ = tokio::time::sleep(delay) => continue,
                                }
                            }
                        }
                    }
                };

                let target_addr = addresses[0];
                {
                    let mut st = status.lock().unwrap();
                    st.peer_addr = target_addr.to_string();
                    st.status_text = format!("正在连接 {target_addr}...");
                }
                notify_tray();
                let ch_res = tokio::select! {
                    _ = &mut stop_rx => break,
                    res = mylink_net::connect_to_addresses(&addresses, &pin) => res,
                };
                let channel = match ch_res {
                    Ok(ch) => ch,
                    Err(e) => {
                        let delay = retry.next();
                        {
                            let mut st = status.lock().unwrap();
                            st.connected = false;
                            st.status_text = format!("连接失败，{} 秒后重试...", delay.as_secs());
                            let reason = format!("{e:#}");
                            if st.last_error.as_ref() != Some(&reason) {
                                tracing::warn!("Connection to {target_addr} failed: {reason}");
                            }
                            st.last_error = Some(reason);
                        }
                        notify_tray();
                        tokio::select! {
                            _ = &mut stop_rx => break,
                            _ = tokio::time::sleep(delay) => continue,
                        }
                    }
                };

                retry.connected();
                let mac_geom = mylink_core::DesktopGeometry::new(channel.peer_displays.clone());
                {
                    let mut st = status.lock().unwrap();
                    st.connected = true;
                    st.connected_since = Some(std::time::Instant::now());
                    st.peer_name = channel.peer_name.clone();
                    st.peer_addr = channel.remote_addr.to_string();
                    st.mac_preview = None;
                    st.mac_displays = mac_geom.displays.clone();
                    st.last_error = None;
                    st.status_text = format!("已连接 {}", channel.peer_name);
                }

                notify_tray();
                queue.reset(false);
                router.lock().unwrap().on_peer_connected(mac_geom);

                let (clip_tx, clip_rx) = tokio::sync::mpsc::channel(8);
                let clip_sync = ClipboardSync::start(clipboard_enabled.clone(), clip_tx);

                let mut stopped = false;
                let result = tokio::select! {
                    _ = &mut stop_rx => {
                        stopped = true;
                        Ok(())
                    }
                    res = session::host_with_preview(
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
                        |msg| clip_sync.handle_remote(msg),
                        |jpeg| status.lock().unwrap().mac_preview = Some(Arc::new(jpeg)),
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

                let delay = retry.next();
                {
                    let mut st = status.lock().unwrap();
                    st.remote_focus = false;
                    if let Err(e) = result {
                        st.disconnected(&format!("{e:#}"));
                    } else {
                        st.connected = false;
                    }
                    st.status_text = format!("连接已断开，{} 秒后重试...", delay.as_secs());
                }
                notify_tray();
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = tokio::time::sleep(delay) => {}
                }
            }

            capture.stop();
            *router_slot.lock().unwrap() = None;
            if let Ok(mut st) = status.lock() {
                st.running = false;
                st.connected = false;
                st.remote_focus = false;
                st.last_error = None;
                st.listen_port = None;
                st.status_text = "已停止".into();
            }
        }));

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
    service: Mutex<ServiceTask>,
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
            service: Mutex::default(),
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
        let mut service = self.service.lock().unwrap();
        if let Err(e) = service.shutdown(&self.runtime) {
            tracing::warn!("{e}");
            self.status.lock().unwrap().last_error = Some(e.to_string());
            return;
        }
        if let Ok(mut st) = self.status.lock() {
            st.running = false;
            st.connected = false;
            st.last_error = None;
            st.listen_port = None;
            st.status_text = "已停止".into();
        }
    }

    pub fn start(&self, cfg: AppConfig) -> anyhow::Result<()> {
        let pin = cfg.receiver_pin.trim().to_string();
        anyhow::ensure!(pin.len() >= 6, "配对 PIN 至少需要 6 位字符");
        if !mylink_input::macos::is_accessibility_trusted() {
            anyhow::bail!("尚未授予 macOS 辅助功能权限，请先在系统设置中勾选 MyLink 后再启动");
        }

        let displays = mylink_input::macos::enumerate_displays()?;
        let mut service = self.service.lock().unwrap();
        let bind = || {
            let _guard = self.runtime.enter();
            mylink_net::ReceiverListener::bind(cfg.listen_port).inspect_err(|e| {
                tracing::warn!("Receiver bind failed: {e:#}");
            })
        };
        // If switching ports, reserve the new one before retiring a healthy listener.
        let same_port = self.status.lock().unwrap().listen_port == Some(cfg.listen_port);
        let reserved = if same_port { None } else { Some(bind()?) };
        service.shutdown(&self.runtime)?;
        let listener = match reserved {
            Some(socket) => socket,
            None => bind()?,
        };
        let port = listener.local_addr()?.port();

        {
            let mut st = self.status.lock().unwrap();
            st.running = true;
            st.connected = false;
            st.connected_since = None;
            st.last_error = None;
            st.listen_port = Some(port);
            st.mac_displays = displays.displays.clone();
            st.local_ips = detect_local_ipv4s();
            st.status_text = format!("监听中 (端口 {port})，等待 Windows 连接...");
        }

        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        service.stop = Some(stop_tx);
        self.clipboard_enabled
            .store(cfg.clipboard_sync, Ordering::Release);

        let status = self.status.clone();
        let clipboard_enabled = self.clipboard_enabled.clone();
        let natural_scroll = cfg.natural_scroll;
        let smooth_ms = cfg.smooth_mode.to_option();
        let wallpaper = cfg
            .share_wallpaper
            .then(crate::wallpaper::primary_path)
            .flatten();
        let cached = Arc::new(tokio::sync::OnceCell::new());

        service.task = Some(self.runtime.spawn(async move {
            use mylink_cli::{motion, session, ClipboardSync, InputQueue};
            use mylink_input::macos::{enumerate_displays, MacInjector};
            use mylink_protocol::WireMessage;
            use std::time::Duration;

            let advertise = || mylink_net::MdnsAdvertiser::start(port)
                .inspect_err(|e| tracing::warn!("mDNS advertisement failed: {e:#}")).ok();
            let mut mdns = advertise();
            let mut idle = crate::power::IdleGuard::default();
            let mut refresh_at = None;
            let mut refresh_delay = 2;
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
                    st.listen_port = None;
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
                st.listen_port = None;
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
                    _ = crate::power::WAKE.notified() => {
                        // The wildcard listener survives sleep. Discard old TLS state
                        // and accept immediately even if Wi-Fi is still associating.
                        handshakes.shutdown().await;
                        sessions.shutdown().await;
                        idle.update(false);
                        has_active = false;
                        inbox.reset(true);
                        drop(mdns.take());
                        refresh_delay = 2;
                        refresh_at = Some(tokio::time::Instant::now() + Duration::from_secs(refresh_delay));
                        let mut st = status.lock().unwrap();
                        st.connected = false;
                        st.connected_since = None;
                        st.last_error = None;
                        st.status_text = format!("已唤醒，等待 Windows 连接 (端口 {port})");
                        continue;
                    }
                    _ = crate::power::POWER_CHANGED.notified() => {
                        idle.update(has_active);
                        continue;
                    }
                    _ = async {
                        if let Some(at) = refresh_at {
                            tokio::time::sleep_until(at).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        let ips = detect_local_ipv4s();
                        if mdns.is_none() {
                            mdns = advertise();
                        }
                        // Some networks finish DHCP well after the wake event.
                        // Retry at 6 and 14 seconds only if still offline.
                        refresh_at = if refresh_delay < 8 && (ips[0] == "127.0.0.1" || mdns.is_none()) {
                            refresh_delay *= 2;
                            Some(tokio::time::Instant::now() + Duration::from_secs(refresh_delay))
                        } else {
                            None
                        };
                        let geometry = enumerate_displays();
                        let mut st = status.lock().unwrap();
                        st.local_ips = ips;
                        if let Ok(geom) = geometry {
                            st.mac_displays = geom.displays;
                        }
                        continue;
                    }
                    done = sessions.join_next(), if !sessions.is_empty() => {
                        if let Some(Err(err)) = done {
                            status.lock().unwrap().disconnected(&format!("Session worker failed: {err}"));
                        }
                        None
                    }
                    result = handshakes.join_next(), if !handshakes.is_empty() => {
                        match result {
                            Some(Ok((id, Ok(Ok(ch))))) if id > newest => {
                                newest = id;
                                Some(ch)
                            }
                            Some(Ok((_, Ok(Ok(_))))) => continue,
                            failed => {
                                let reason = match failed {
                                    Some(Ok((_, Ok(Err(e))))) => format!("{e:#}"),
                                    _ => "TLS handshake timeout".into(),
                                };
                                tracing::warn!("Incoming connection rejected: {reason}");
                                let mut st = status.lock().unwrap();
                                if !st.connected {
                                    st.last_error = Some(reason);
                                }
                                continue;
                            }
                        }
                    }
                    accepted = listener.accept_raw() => {
                        let (stream, remote) = match accepted {
                            Ok(pair) => pair,
                            Err(e) => {
                                tracing::warn!("TCP accept failed: {e}");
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
                    idle.update(false);
                    sessions.shutdown().await;
                    has_active = false;
                    inbox.reset(true);
                    if let Ok(mut st) = status.lock() {
                        if st.connected {
                            st.disconnected(if replacement.is_some() { "New connection replaced the previous session" } else { "Session closed" });
                        }
                        st.status_text = format!("监听中 (端口 {port})，等待 Windows 重连...");
                    }
                }
                let Some(channel) = replacement else {
                    continue;
                };
                if let Ok(mut st) = status.lock() {
                    st.connected = true;
                    st.connected_since = Some(std::time::Instant::now());
                    st.peer_name = channel.peer_name.clone();
                    st.peer_addr = channel.remote_addr.to_string();
                    st.last_error = None;
                    st.status_text = format!("已连接 Windows: {}", channel.peer_name);
                }

                let queue = inbox.clone();
                let st_err = status.clone();
                let clip_flag = clipboard_enabled.clone();
                let path = wallpaper.clone().filter(|_| channel.supports_preview);
                let cache = cached.clone();
                sessions.spawn(async move {
                    let (clip_tx, clip_rx) = tokio::sync::mpsc::channel(8);
                    // Use the existing low-priority outbound queue; never block heartbeats
                    // on image decoding. The sender belongs only to this TLS session.
                    if let Some(path) = path {
                        let tx = clip_tx.clone();
                        tokio::spawn(async move {
                            let preview = cache.get_or_init(|| async move {
                                tokio::task::spawn_blocking(move || crate::wallpaper::thumbnail(&path)).await.ok().flatten()
                            }).await;
                            if let Some(jpeg) = preview {
                                let _ = tx.send(WireMessage::WallpaperPreview { jpeg: jpeg.clone() }).await;
                            }
                        });
                    }
                    let clip_sync = ClipboardSync::start(clip_flag, clip_tx);
                    if let Err(e) = session::receiver(
                        channel,
                        &queue,
                        session::LIVENESS,
                        clip_rx,
                        |msg| clip_sync.handle_remote(msg),
                    )
                    .await
                    {
                        if let Ok(mut st) = st_err.lock() {
                            st.disconnected(&format!("{e:#}"));
                        }
                    }
                    drop(clip_sync);
                });
                has_active = true;
                idle.update(true);
            }

            if let Ok(mut st) = status.lock() {
                st.running = false;
                st.connected = false;
                st.last_error = None;
                st.listen_port = None;
                st.status_text = "已停止".into();
            }
        }));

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_and_reset_after_pairing() {
        let mut retry = RetryDelay::default();
        for secs in [1, 2, 4, 8, 12, 12, 12] {
            assert_eq!(retry.next().as_secs(), secs);
        }
        retry.connected();
        assert_eq!(retry.next().as_secs(), 1);
    }

    #[test]
    fn shutdown_releases_the_listener_before_rebind() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let mut service = ServiceTask::default();
        let mut port = 0;
        for _ in 0..12 {
            let socket = {
                let _guard = rt.enter();
                mylink_net::ReceiverListener::bind(port).unwrap()
            };
            port = socket.local_addr().unwrap().port();
            let (tx, rx) = tokio::sync::oneshot::channel();
            service.stop = Some(tx);
            service.task = Some(rt.spawn(async move {
                let _ = rx.await;
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                drop(socket);
            }));
            service.shutdown(&rt).unwrap();
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Mac desktop and Accessibility permission"]
    fn desktop_restart_and_busy_port_keep_receiver_reachable() {
        use mylink_protocol::WireMessage::{Ping, Pong};
        use std::net::TcpListener;
        let ctl = ServiceController::new(false).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut cfg = AppConfig {
            listen_port: port,
            clipboard_sync: false,
            ..Default::default()
        };
        let addr = ([127, 0, 0, 1], port).into();
        for _ in 0..8 {
            ctl.start(cfg.clone()).unwrap();
        }
        let mut host = ctl
            .runtime
            .block_on(mylink_net::connect_to_receiver(addr, &cfg.receiver_pin))
            .unwrap();
        let busy = TcpListener::bind("0.0.0.0:0").unwrap();
        let pin = cfg.receiver_pin.clone();
        cfg.listen_port = busy.local_addr().unwrap().port();
        assert!(ctl.start(cfg).is_err());
        assert_eq!(ctl.snapshot().listen_port, Some(port));
        ctl.runtime.block_on(async {
            host.send_msg(&Ping { seq: 1 }).await.unwrap();
            let msg = tokio::time::timeout(std::time::Duration::from_secs(2), host.recv_msg())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(msg, Pong { seq: 1 });
            // Simulate the main-loop notification without actually sleeping the Mac.
            crate::power::WAKE.notify_one();
            let closed = tokio::time::timeout(std::time::Duration::from_secs(3), host.recv_msg())
                .await
                .expect("wake must retire the pre-sleep session");
            assert!(closed.is_err());
            let mut fresh = mylink_net::connect_to_receiver(addr, &pin).await.unwrap();
            fresh.send_msg(&Ping { seq: 2 }).await.unwrap();
            let msg = tokio::time::timeout(std::time::Duration::from_secs(2), fresh.recv_msg())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(msg, Pong { seq: 2 });
        });
        ctl.stop();
        assert!(!ctl.is_running());
        TcpListener::bind(("0.0.0.0", port)).unwrap();
    }
}
