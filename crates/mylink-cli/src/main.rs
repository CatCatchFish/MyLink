//! MyLink CLI — Ultra-low-latency Windows (Controller) -> macOS (Receiver) software KVM.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use mylink_core::{EdgeSide, KeyMapPreset};
use tracing::{info, warn};

#[derive(Parser, Debug)]
#[command(
    name = "mylink",
    version,
    about = "MyLink: Ultra-low-latency Windows -> macOS keyboard & mouse sharing"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run on Windows (machine with physical keyboard & mouse) to control macOS.
    Host {
        /// 6-digit PIN / shared secret displayed by the macOS receiver.
        #[arg(long)]
        pin: String,

        /// Optional direct macOS address (e.g. 192.168.1.50:24800). Uses mDNS discovery if omitted.
        #[arg(long)]
        peer: Option<SocketAddr>,

        /// Which edge of the Windows screen leads to macOS.
        #[arg(long, value_enum, default_value_t = EdgeArg::Right)]
        edge: EdgeArg,

        /// Modifier key mapping preset for controlling macOS from a Windows keyboard.
        #[arg(long, value_enum, default_value_t = KeymapArg::CtrlAsCmd)]
        keymap: KeymapArg,

        /// Pointer speed multiplier on macOS (1.0 = auto-scaled by display height ratio).
        #[arg(long, default_value_t = 1.0)]
        speed: f64,

        /// Scroll speed multiplier on macOS.
        #[arg(long, default_value_t = 1.0)]
        scroll_speed: f64,

        /// Outward edge push pixels required before crossing (prevents accidental edge jumps).
        #[arg(long, default_value_t = 2.0)]
        edge_resistance: f64,
    },

    /// Run on macOS (controlled machine) to receive input from Windows.
    Receiver {
        /// TCP port to listen on for TLS 1.3 connections.
        #[arg(long, default_value_t = mylink_net::DEFAULT_PORT)]
        port: u16,

        /// Optional 6-digit PIN / shared secret. Randomly generated if omitted.
        #[arg(long)]
        pin: Option<String>,

        /// Invert scroll direction to match macOS natural scrolling if needed.
        #[arg(long, default_value_t = false)]
        natural_scroll: bool,
    },
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum EdgeArg {
    Left,
    Right,
    Top,
    Bottom,
}

impl From<EdgeArg> for EdgeSide {
    fn from(v: EdgeArg) -> Self {
        match v {
            EdgeArg::Left => EdgeSide::Left,
            EdgeArg::Right => EdgeSide::Right,
            EdgeArg::Top => EdgeSide::Top,
            EdgeArg::Bottom => EdgeSide::Bottom,
        }
    }
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum KeymapArg {
    CtrlAsCmd,
    AltAsCmd,
    Physical,
}

impl From<KeymapArg> for KeyMapPreset {
    fn from(v: KeymapArg) -> Self {
        match v {
            KeymapArg::CtrlAsCmd => KeyMapPreset::CtrlAsCmd,
            KeymapArg::AltAsCmd => KeyMapPreset::AltAsCmd,
            KeymapArg::Physical => KeyMapPreset::Physical,
        }
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let log_name = match &cli.command {
        Command::Host { .. } => "mylink-host.log",
        Command::Receiver { .. } => "mylink-receiver.log",
    };
    init_logging(log_name);

    match cli.command {
        Command::Host {
            pin,
            peer,
            edge,
            keymap,
            speed,
            scroll_speed,
            edge_resistance,
        } => {
            #[cfg(windows)]
            {
                run_windows_host(
                    pin,
                    peer,
                    edge.into(),
                    keymap.into(),
                    speed,
                    scroll_speed,
                    edge_resistance,
                )
                .await
            }
            #[cfg(not(windows))]
            {
                let _ = (
                    pin,
                    peer,
                    edge,
                    keymap,
                    speed,
                    scroll_speed,
                    edge_resistance,
                );
                anyhow::bail!("`mylink host` is only supported on Windows in this MVP.");
            }
        }
        Command::Receiver {
            port,
            pin,
            natural_scroll,
        } => {
            #[cfg(target_os = "macos")]
            {
                run_macos_receiver(port, pin, natural_scroll).await
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (port, pin, natural_scroll);
                anyhow::bail!("`mylink receiver` is only supported on macOS in this MVP.");
            }
        }
    }
}

/// Logs simultaneously to stderr and a local log file (`mylink-host.log` / `mylink-receiver.log`)
/// so real-world connection issues can always be diagnosed post-mortem.
fn init_logging(file_name: &str) {
    use std::fs::OpenOptions;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    struct TeeWriter {
        file: Option<Arc<Mutex<std::fs::File>>>,
    }
    impl Write for TeeWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = io::stderr().write_all(buf);
            if let Some(ref f) = self.file {
                if let Ok(mut guard) = f.lock() {
                    let _ = guard.write_all(buf);
                }
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            let _ = io::stderr().flush();
            if let Some(ref f) = self.file {
                if let Ok(mut guard) = f.lock() {
                    let _ = guard.flush();
                }
            }
            Ok(())
        }
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_name)
        .ok()
        .map(|f| Arc::new(Mutex::new(f)));

    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(move || TeeWriter { file: file.clone() })
        .init();
}

#[cfg(windows)]
async fn run_windows_host(
    pin: String,
    peer_override: Option<SocketAddr>,
    edge: EdgeSide,
    keymap: KeyMapPreset,
    speed: f64,
    scroll_speed: f64,
    edge_resistance: f64,
) -> Result<()> {
    use mylink_core::DesktopGeometry;
    use mylink_input::HostCapture;
    use mylink_input::windows::{WinHostCapture, enumerate_displays};
    use mylink_protocol::WireMessage;
    use mylink_router::{HostRouter, RouterConfig, RouterOutput};
    use std::sync::{Arc, Mutex, OnceLock};
    use tokio::sync::{Notify, mpsc};

    #[derive(Clone, Copy, Debug)]
    struct PendingPointer {
        epoch: u64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    }

    let win_geom = enumerate_displays()?;
    info!("Windows displays detected ({}):", win_geom.displays.len());
    for d in &win_geom.displays {
        info!(
            "  - {} ({}x{} at {:.0},{:.0}, scale={:.2}, primary={})",
            d.name, d.bounds.w, d.bounds.h, d.bounds.x, d.bounds.y, d.scale_factor, d.is_primary
        );
    }

    let router = Arc::new(Mutex::new(HostRouter::new(
        RouterConfig {
            mac_edge: edge,
            keymap,
            pointer_speed: speed,
            scroll_speed,
            edge_resistance_px: edge_resistance,
        },
        win_geom,
    )));

    // Discrete ordered events (FocusEnter/Leave, Button, Scroll, Key).
    let (wire_tx, mut wire_rx) = mpsc::channel::<WireMessage>(1024);
    // Coalescing latest-only pointer mailbox (~125 Hz burst cap, 0 ms idle latency).
    let pointer_box: Arc<Mutex<Option<PendingPointer>>> = Arc::new(Mutex::new(None));
    let pointer_notify = Arc::new(Notify::new());
    let capture_slot: Arc<OnceLock<Arc<WinHostCapture>>> = Arc::new(OnceLock::new());

    let router_cb = router.clone();
    let capture_cb = capture_slot.clone();
    let overflow = Arc::new(Notify::new());
    let overflow_cb = overflow.clone();
    let queue_input = move |msg| {
        if wire_tx.try_send(msg).is_err() {
            overflow_cb.notify_one();
        }
    };
    let pointer_box_cb = pointer_box.clone();
    let pointer_notify_cb = pointer_notify.clone();

    let capture = Arc::new(WinHostCapture::start(Arc::new(move |ev| {
        let mut guard = router_cb.lock().unwrap_or_else(|e| e.into_inner());
        let disp = guard.on_local_event(ev);
        let outputs = guard.drain_outputs();
        drop(guard);

        for out in outputs {
            match out {
                RouterOutput::SetCaptureMode { mode, warp_to } => {
                    if let Some(cap) = capture_cb.get() {
                        let _ = cap.set_mode(mode, warp_to);
                    }
                }
                RouterOutput::Send(WireMessage::PointerMove {
                    epoch,
                    x,
                    y,
                    dx,
                    dy,
                }) => {
                    if let Ok(mut slot) = pointer_box_cb.lock() {
                        match slot.as_mut() {
                            Some(p) if p.epoch == epoch => {
                                p.x = x;
                                p.y = y;
                                p.dx += dx;
                                p.dy += dy;
                            }
                            _ => {
                                *slot = Some(PendingPointer {
                                    epoch,
                                    x,
                                    y,
                                    dx,
                                    dy,
                                });
                                pointer_notify_cb.notify_one();
                            }
                        }
                    }
                }
                RouterOutput::Send(msg) => {
                    // Flush latest coalesced pointer position right before clicks/scrolls
                    // so every click lands on the exact target pixel.
                    if matches!(msg, WireMessage::Button { .. } | WireMessage::Scroll { .. }) {
                        if let Ok(mut slot) = pointer_box_cb.lock() {
                            if let Some(p) = slot.take() {
                                queue_input(WireMessage::PointerMove {
                                    epoch: p.epoch,
                                    x: p.x,
                                    y: p.y,
                                    dx: p.dx,
                                    dy: p.dy,
                                });
                            }
                        }
                    }
                    // Clear any stale pointer move on FocusLeave.
                    if matches!(msg, WireMessage::FocusLeave { .. }) {
                        if let Ok(mut slot) = pointer_box_cb.lock() {
                            *slot = None;
                        }
                    }
                    queue_input(msg);
                }
                RouterOutput::FocusChanged { remote, epoch } => {
                    if remote {
                        info!("Focus -> macOS (epoch={epoch})");
                    } else {
                        info!("Focus -> Windows (epoch={epoch})");
                    }
                }
            }
        }
        disp
    }))?);
    let _ = capture_slot.set(capture.clone());

    info!("=========================================================");
    info!("MyLink Windows Host running! (Transport: TCP + TLS 1.3)");
    info!("  Mac edge        : {:?}", edge);
    info!("  Keymap preset   : {:?}", keymap);
    info!("  Edge resistance : {:.1} px", edge_resistance);
    info!("  Emergency exit  : Ctrl + Alt + Shift + Esc");
    info!("  Quick toggle    : Ctrl + Alt + Shift + Tab");
    info!("=========================================================");

    // Handle Ctrl+C cleanly so Windows hooks & cursor cover always release.
    let cap_ctrlc = capture.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("Shutting down Windows Host...");
            cap_ctrlc.stop();
            std::process::exit(0);
        }
    });

    // Cap coalesced pointer frames at ~125 Hz (8 ms) during continuous motion;
    // first move after idle fires immediately with 0 ms delay.
    const MIN_POINTER_INTERVAL: Duration = Duration::from_millis(8);

    loop {
        let target_addr = match peer_override {
            Some(addr) => addr,
            None => {
                info!("Searching for macOS receiver via mDNS...");
                match mylink_net::discover_receiver(Duration::from_secs(5)).await {
                    Ok(peer) => {
                        info!("Discovered '{}' at {}", peer.name, peer.addr);
                        peer.addr
                    }
                    Err(e) => {
                        warn!("{e}");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                }
            }
        };

        info!("Connecting to macOS receiver at {target_addr}...");
        let channel = match mylink_net::connect_to_receiver(target_addr, &pin).await {
            Ok(ch) => ch,
            Err(e) => {
                warn!("Connection failed: {e:#}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        let mac_geom = DesktopGeometry::new(channel.peer_displays.clone());
        info!(
            "Connected to macOS '{}' ({} display(s)) — move cursor past {:?} edge!",
            channel.peer_name,
            mac_geom.displays.len(),
            edge
        );
        for d in &mac_geom.displays {
            info!(
                "  - Mac {} ({}x{} at {:.0},{:.0}, scale={:.2})",
                d.name, d.bounds.w, d.bounds.h, d.bounds.x, d.bounds.y, d.scale_factor
            );
        }

        // Drain stale queued messages from any previous session.
        while wire_rx.try_recv().is_ok() {}
        if let Ok(mut slot) = pointer_box.lock() {
            *slot = None;
        }
        {
            let mut guard = router.lock().unwrap_or_else(|e| e.into_inner());
            guard.on_peer_connected(mac_geom);
        }

        let (mut reader, mut writer) = channel.split();
        let (disc_tx, mut disc_rx) = mpsc::channel::<String>(4);
        let (ping_tx, mut ping_rx) = mpsc::channel::<WireMessage>(16);
        let session_start = std::time::Instant::now();
        let last_pong_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));

        // Task 1: Dedicated TLS stream reader (never cancelled mid-frame).
        let recv_router = router.clone();
        let recv_pong = last_pong_ms.clone();
        let recv_disc = disc_tx.clone();
        let recv_task = tokio::spawn(async move {
            loop {
                match reader.recv_msg().await {
                    Ok(WireMessage::Pong { .. }) => {
                        let ms = session_start.elapsed().as_millis() as u64;
                        recv_pong.store(ms, std::sync::atomic::Ordering::Release);
                    }
                    Ok(WireMessage::DisplayUpdate { displays }) => {
                        let mut guard = recv_router.lock().unwrap_or_else(|e| e.into_inner());
                        guard.update_mac_geometry(DesktopGeometry::new(displays));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = recv_disc.try_send(format!("Receiver stream read failed: {e:#}"));
                        break;
                    }
                }
            }
        });

        // Task 2: Heartbeat supervisor (2s ping, 12s timeout watchdog).
        let hb_pong = last_pong_ms.clone();
        let hb_disc = disc_tx.clone();
        let hb_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut ping_seq = 0u64;
            loop {
                interval.tick().await;
                let now_ms = session_start.elapsed().as_millis() as u64;
                let last_ms = hb_pong.load(std::sync::atomic::Ordering::Acquire);
                let gap = now_ms.saturating_sub(last_ms);
                if now_ms > 6_000 && gap > 6_000 {
                    warn!("Slow Pong ({gap} ms) over TCP+TLS");
                }
                if now_ms > 12_000 && gap > 12_000 {
                    let _ = hb_disc.try_send(format!("Heartbeat timeout: no Pong for {gap} ms"));
                    break;
                }
                ping_seq += 1;
                let _ = ping_tx.try_send(WireMessage::Ping { seq: ping_seq });
            }
        });

        // Main session loop: Dedicated TLS stream writer with 125 Hz pointer coalescing.
        let mut last_pointer_sent = tokio::time::Instant::now() - MIN_POINTER_INTERVAL;
        let pacing_sleep = tokio::time::sleep(Duration::from_secs(86400));
        tokio::pin!(pacing_sleep);
        let mut pacing_armed = false;

        let disconnect_reason: String = loop {
            let next_msg = tokio::select! {
                biased;
                Some(reason) = disc_rx.recv() => break reason,
                _ = overflow.notified() => break "Input queue saturated".into(),
                Some(ping) = ping_rx.recv() => ping,
                Some(msg) = wire_rx.recv() => msg,
                _ = pointer_notify.notified(), if !pacing_armed => {
                    let now = tokio::time::Instant::now();
                    let elapsed = now.saturating_duration_since(last_pointer_sent);
                    if elapsed >= MIN_POINTER_INTERVAL {
                        match pointer_box.lock().ok().and_then(|mut g| g.take()) {
                            Some(p) => {
                                last_pointer_sent = now;
                                WireMessage::PointerMove {
                                    epoch: p.epoch,
                                    x: p.x,
                                    y: p.y,
                                    dx: p.dx,
                                    dy: p.dy,
                                }
                            }
                            None => continue,
                        }
                    } else {
                        pacing_sleep.as_mut().reset(last_pointer_sent + MIN_POINTER_INTERVAL);
                        pacing_armed = true;
                        continue;
                    }
                }
                _ = &mut pacing_sleep, if pacing_armed => {
                    pacing_armed = false;
                    match pointer_box.lock().ok().and_then(|mut g| g.take()) {
                        Some(p) => {
                            last_pointer_sent = tokio::time::Instant::now();
                            WireMessage::PointerMove {
                                epoch: p.epoch,
                                x: p.x,
                                y: p.y,
                                dx: p.dx,
                                dy: p.dy,
                            }
                        }
                        None => continue,
                    }
                }
            };

            // Only tear-down signals can interrupt an in-progress write.
            tokio::select! {
                Some(reason) = disc_rx.recv() => break reason,
                _ = overflow.notified() => break "Input queue saturated".into(),
                result = writer.send_msg(&next_msg) => {
                    if let Err(e) = result {
                        break format!("TLS stream write failed: {e:#}");
                    }
                }
            }
        };

        warn!("Session ended: {disconnect_reason}");
        recv_task.abort();
        hb_task.abort();
        writer.shutdown().await;

        // Connection lost: immediately reclaim local Windows control!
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
        warn!("Reclaimed local Windows focus. Retrying in 2s...");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(target_os = "macos")]
async fn run_macos_receiver(port: u16, pin: Option<String>, natural_scroll: bool) -> Result<()> {
    use mylink_input::macos::{MacInjector, enumerate_displays, is_accessibility_trusted};
    use mylink_protocol::WireMessage;
    use rand::Rng;
    use std::collections::VecDeque;
    use std::sync::{Arc, Condvar, Mutex};

    #[derive(Default)]
    struct InjectorInbox {
        discrete: VecDeque<WireMessage>,
        /// Latest coalesced pointer position (x, y) + accumulated (dx, dy).
        pending_move: Option<(f64, f64, f64, f64)>,
        release_all: bool,
    }

    let pin =
        pin.unwrap_or_else(|| format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32)));

    if !is_accessibility_trusted() {
        warn!("=====================================================================");
        warn!("macOS Accessibility permission is REQUIRED to control mouse/keyboard!");
        warn!("Open: System Settings -> Privacy & Security -> Accessibility");
        warn!("Enable your terminal app (or the `mylink` binary), then restart.");
        warn!("=====================================================================");
    }

    let displays = enumerate_displays()?;
    info!("macOS displays detected ({}):", displays.displays.len());
    for d in &displays.displays {
        info!(
            "  - {} ({}x{} at {:.0},{:.0}, scale={:.2}, primary={})",
            d.name, d.bounds.w, d.bounds.h, d.bounds.x, d.bounds.y, d.scale_factor, d.is_primary
        );
    }

    let _mdns = match mylink_net::MdnsAdvertiser::start(port) {
        Ok(m) => Some(m),
        Err(e) => {
            warn!("mDNS advertisement failed (you can still connect with --peer): {e:#}");
            None
        }
    };

    let listener = mylink_net::ReceiverListener::bind(port)?;
    let acceptor = listener.acceptor();
    let cert_sha256 = listener.cert_sha256();

    // Dedicated OS injection thread decoupled from network I/O.
    // Coalesces any backlogged PointerMove frames so WindowServer never falls behind!
    let mut injector = MacInjector::new(natural_scroll)?;
    let inbox = Arc::new((Mutex::new(InjectorInbox::default()), Condvar::new()));
    let inbox_worker = inbox.clone();
    std::thread::Builder::new()
        .name("mylink-mac-inject".into())
        .spawn(move || {
            let (lock, cvar) = &*inbox_worker;
            let mut discrete_batch = VecDeque::new();
            loop {
                let (pending_move, do_release) = {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.discrete.is_empty()
                        && guard.pending_move.is_none()
                        && !guard.release_all
                    {
                        guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    std::mem::swap(&mut discrete_batch, &mut guard.discrete);
                    let pending_move = guard.pending_move.take();
                    let do_release = std::mem::take(&mut guard.release_all);
                    (pending_move, do_release)
                };

                // Release the previous session before injecting any new presses.
                if do_release {
                    injector.release_all();
                }
                for msg in discrete_batch.drain(..) {
                    match msg {
                        WireMessage::FocusEnter { x, y, .. } => injector.focus_enter(x, y),
                        WireMessage::FocusLeave { .. } => injector.release_all(),
                        WireMessage::PointerMove { x, y, dx, dy, .. } => {
                            injector.move_pointer(x, y, dx, dy);
                        }
                        WireMessage::Button {
                            button, pressed, ..
                        } => injector.button(button, pressed),
                        WireMessage::Scroll { dx, dy, .. } => injector.scroll(dx, dy),
                        WireMessage::Key { code, pressed, .. } => injector.key(code, pressed),
                        _ => {}
                    }
                }
                if let Some((x, y, dx, dy)) = pending_move {
                    injector.move_pointer(x, y, dx, dy);
                }
            }
        })?;

    info!("=========================================================");
    info!("MyLink macOS Receiver listening on TCP port {port} (TLS 1.3)");
    info!("  Pairing PIN : {pin}");
    info!("  On Windows, run:");
    info!("    mylink.exe host --pin {pin}");
    info!("=========================================================");

    let mut sessions = tokio::task::JoinSet::new();
    let mut has_active = false;
    let mut handshakes = tokio::task::JoinSet::new();
    let mut arrival = 0u64;
    let mut newest = 0u64;

    loop {
        let replacement = tokio::select! {
            biased;
            done = sessions.join_next(), if !sessions.is_empty() => {
                if let Some(Err(e)) = done {
                    warn!("Session task failed: {e}");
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
                    Some(Ok((_, Ok(Err(e))))) => {
                        warn!("Rejected incoming connection: {e:#}");
                        continue;
                    }
                    _ => {
                        warn!("Handshake timed out or stopped");
                        continue;
                    }
                }
            }
            accepted = listener.accept_raw() => {
                let (stream, remote) = match accepted {
                    Ok(pair) => pair,
                    Err(e) => {
                        warn!("TCP accept error: {e:#}");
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
            // Abort & drop old TLS reader/writer tasks to close the old TCP socket cleanly.
            sessions.shutdown().await;
            has_active = false;
            let (lock, cvar) = &*inbox;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.pending_move = None;
            g.discrete.clear();
            g.release_all = true;
            cvar.notify_one();
            info!("Session ended, queued release of all remote keys/buttons");
        }
        let Some(channel) = replacement else { continue };
        info!(
            "Session active with Windows host '{}' ({})",
            channel.peer_name, channel.remote_addr
        );
        let (mut reader, mut writer) = channel.split();

        // Task 1: Dedicated TLS stream writer (for Pong / DisplayUpdate).
        let (reply_tx, mut reply_rx) = tokio::sync::mpsc::channel::<WireMessage>(32);
        sessions.spawn(async move {
            while let Some(msg) = reply_rx.recv().await {
                if let Err(e) = writer.send_msg(&msg).await {
                    warn!("Receiver reply write failed: {e:#}");
                    break;
                }
            }
        });

        // Task 2: Dedicated TLS stream reader (NEVER cancelled mid-frame!).
        let reader_inbox = inbox.clone();
        sessions.spawn(async move {
            loop {
                match reader.recv_msg().await {
                    Ok(WireMessage::Ping { seq }) => {
                        if reply_tx.try_send(WireMessage::Pong { seq }).is_err() {
                            warn!("Reply queue full while sending Pong");
                            break;
                        }
                    }
                    Ok(WireMessage::PointerMove { x, y, dx, dy, .. }) => {
                        let (lock, cvar) = &*reader_inbox;
                        if let Ok(mut g) = lock.lock() {
                            match g.pending_move.as_mut() {
                                Some(m) => {
                                    m.0 = x;
                                    m.1 = y;
                                    m.2 += dx;
                                    m.3 += dy;
                                }
                                None => {
                                    g.pending_move = Some((x, y, dx, dy));
                                }
                            }
                            cvar.notify_one();
                        }
                    }
                    Ok(msg) => {
                        let (lock, cvar) = &*reader_inbox;
                        if let Ok(mut g) = lock.lock() {
                            if matches!(msg, WireMessage::FocusLeave { .. }) {
                                g.pending_move = None;
                            } else if let Some((x, y, dx, dy)) = g.pending_move.take() {
                                // Flush coalesced pointer move BEFORE discrete clicks/scrolls
                                // so every click lands at the exact cursor coordinate!
                                g.discrete.push_back(WireMessage::PointerMove {
                                    epoch: 0,
                                    x,
                                    y,
                                    dx,
                                    dy,
                                });
                            }
                            g.discrete.push_back(msg);
                            cvar.notify_one();
                        }
                    }
                    Err(e) => {
                        warn!("Host TCP+TLS stream disconnected: {e:#}");
                        break;
                    }
                }
            }
        });
        has_active = true;
    }
}
