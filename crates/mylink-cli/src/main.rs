//! MyLink CLI — Minimal-loop Windows (Controller) -> macOS (Receiver) software KVM.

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
        #[arg(long, default_value_t = 6.0)]
        edge_resistance: f64,
    },

    /// Run on macOS (controlled machine) to receive input from Windows.
    Receiver {
        /// UDP port to listen on for QUIC connections.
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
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
                let _ = (pin, peer, edge, keymap, speed, scroll_speed, edge_resistance);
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
    use std::sync::{Arc, Mutex, OnceLock};
    use mylink_core::DesktopGeometry;
    use mylink_input::HostCapture;
    use mylink_input::windows::{WinHostCapture, enumerate_displays};
    use mylink_protocol::{PointerDatagram, WireMessage};
    use mylink_router::{HostRouter, RouterConfig, RouterOutput};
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

    // Discrete reliable events (FocusEnter/Leave, Button, Scroll, Key).
    let (wire_tx, mut wire_rx) = mpsc::channel::<WireMessage>(1024);
    // Coalescing latest-only pointer mailbox (sent over unreliable QUIC datagrams).
    let pointer_box: Arc<Mutex<Option<PendingPointer>>> = Arc::new(Mutex::new(None));
    let pointer_notify = Arc::new(Notify::new());
    let capture_slot: Arc<OnceLock<Arc<WinHostCapture>>> = Arc::new(OnceLock::new());

    let router_cb = router.clone();
    let capture_cb = capture_slot.clone();
    let wire_tx_cb = wire_tx.clone();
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
                            }
                        }
                    }
                    pointer_notify_cb.notify_one();
                }
                RouterOutput::Send(msg) => {
                    // Before any button/scroll/leave event, snapshot any coalesced pointer
                    // position into the reliable stream so clicks land on the exact pixel.
                    if matches!(
                        msg,
                        WireMessage::Button { .. } | WireMessage::Scroll { .. }
                    ) {
                        if let Ok(mut slot) = pointer_box_cb.lock() {
                            if let Some(p) = slot.take() {
                                let _ = wire_tx_cb.try_send(WireMessage::PointerMove {
                                    epoch: p.epoch,
                                    x: p.x,
                                    y: p.y,
                                    dx: p.dx,
                                    dy: p.dy,
                                });
                            }
                        }
                    }
                    let _ = wire_tx_cb.try_send(msg);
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
    info!("MyLink Windows Host running!");
    info!("  Mac edge        : {:?}", edge);
    info!("  Keymap preset   : {:?}", keymap);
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

    // Cap pointer datagram rate at ~250 Hz (4 ms) during continuous bursts so 1000Hz+ mice
    // never flood Wi-Fi or macOS WindowServer, while idle moves fire with 0 ms delay.
    const MIN_POINTER_INTERVAL: Duration = Duration::from_millis(4);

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
        let mut channel = match mylink_net::connect_to_receiver(target_addr, &pin).await {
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

        let mut ping_interval = tokio::time::interval(Duration::from_millis(500));
        let mut ping_seq = 0u64;
        let mut pointer_seq = 0u64;
        let mut last_pointer_sent = tokio::time::Instant::now() - MIN_POINTER_INTERVAL;
        let pacing_sleep = tokio::time::sleep(Duration::from_secs(86400));
        tokio::pin!(pacing_sleep);
        let mut pacing_armed = false;

        loop {
            tokio::select! {
                biased;
                Some(msg) = wire_rx.recv() => {
                    if let Err(e) = channel.send_msg(&msg).await {
                        warn!("Send failed (disconnecting): {e:#}");
                        break;
                    }
                }
                _ = pointer_notify.notified(), if !pacing_armed => {
                    let now = tokio::time::Instant::now();
                    let elapsed = now.saturating_duration_since(last_pointer_sent);
                    if elapsed >= MIN_POINTER_INTERVAL {
                        if let Some(p) = pointer_box.lock().ok().and_then(|mut g| g.take()) {
                            pointer_seq += 1;
                            let dgram = PointerDatagram {
                                epoch: p.epoch,
                                seq: pointer_seq,
                                x: p.x as f32,
                                y: p.y as f32,
                                dx: p.dx as f32,
                                dy: p.dy as f32,
                            };
                            if let Err(e) = channel.send_pointer_datagram(&dgram) {
                                warn!("Pointer datagram send failed: {e:#}");
                                break;
                            }
                            last_pointer_sent = now;
                        }
                    } else {
                        pacing_sleep.as_mut().reset(last_pointer_sent + MIN_POINTER_INTERVAL);
                        pacing_armed = true;
                    }
                }
                _ = &mut pacing_sleep, if pacing_armed => {
                    pacing_armed = false;
                    if let Some(p) = pointer_box.lock().ok().and_then(|mut g| g.take()) {
                        pointer_seq += 1;
                        let dgram = PointerDatagram {
                            epoch: p.epoch,
                            seq: pointer_seq,
                            x: p.x as f32,
                            y: p.y as f32,
                            dx: p.dx as f32,
                            dy: p.dy as f32,
                        };
                        if let Err(e) = channel.send_pointer_datagram(&dgram) {
                            warn!("Pointer datagram send failed: {e:#}");
                            break;
                        }
                        last_pointer_sent = tokio::time::Instant::now();
                    }
                }
                _ = ping_interval.tick() => {
                    ping_seq += 1;
                    if let Err(e) = channel.send_msg(&WireMessage::Ping { seq: ping_seq }).await {
                        warn!("Heartbeat send failed: {e:#}");
                        break;
                    }
                }
                res = channel.recv_msg() => {
                    match res {
                        Ok(WireMessage::Pong { .. }) => {}
                        Ok(WireMessage::DisplayUpdate { displays }) => {
                            let mut guard = router.lock().unwrap_or_else(|e| e.into_inner());
                            guard.update_mac_geometry(DesktopGeometry::new(displays));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            warn!("Receiver connection lost: {e:#}");
                            break;
                        }
                    }
                }
            }
        }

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
    use std::collections::VecDeque;
    use std::sync::{Arc, Condvar, Mutex};
    use mylink_input::macos::{MacInjector, enumerate_displays, is_accessibility_trusted};
    use mylink_protocol::WireMessage;
    use rand::Rng;

    #[derive(Default)]
    struct InjectorInbox {
        discrete: VecDeque<WireMessage>,
        /// Latest coalesced pointer position (x, y) + accumulated (dx, dy).
        pending_move: Option<(f64, f64, f64, f64)>,
        release_all: bool,
        shutdown: bool,
    }

    let pin = pin.unwrap_or_else(|| format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32)));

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

    let (endpoint, cert_sha256) = mylink_net::bind_receiver_endpoint(port)?;

    // Dedicated OS injection thread decoupled from QUIC network I/O.
    // Coalesces any backlogged PointerMove datagrams so WindowServer never falls behind!
    let mut injector = MacInjector::new(natural_scroll)?;
    let inbox = Arc::new((Mutex::new(InjectorInbox::default()), Condvar::new()));
    let inbox_worker = inbox.clone();
    std::thread::Builder::new()
        .name("mylink-mac-inject".into())
        .spawn(move || {
            let (lock, cvar) = &*inbox_worker;
            loop {
                let (discrete_batch, pending_move, do_release, shutdown) = {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.discrete.is_empty()
                        && guard.pending_move.is_none()
                        && !guard.release_all
                        && !guard.shutdown
                    {
                        guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    let discrete_batch: Vec<WireMessage> = guard.discrete.drain(..).collect();
                    let pending_move = guard.pending_move.take();
                    let do_release = std::mem::take(&mut guard.release_all);
                    let shutdown = guard.shutdown;
                    (discrete_batch, pending_move, do_release, shutdown)
                };

                for msg in discrete_batch {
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
                if do_release {
                    injector.release_all();
                }
                if shutdown {
                    break;
                }
            }
        })?;

    info!("=========================================================");
    info!("MyLink macOS Receiver listening on UDP port {port}");
    info!("  Pairing PIN : {pin}");
    info!("  On Windows, run:");
    info!("    mylink.exe host --pin {pin}");
    info!("=========================================================");

    loop {
        let current_displays = enumerate_displays()
            .map(|g| g.displays)
            .unwrap_or_else(|_| displays.displays.clone());

        let mut channel = match mylink_net::accept_host(
            &endpoint,
            &cert_sha256,
            &pin,
            current_displays,
        )
        .await
        {
            Ok(ch) => ch,
            Err(e) => {
                warn!("Accept failed: {e:#}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };

        info!("Session active with Windows host '{}'", channel.peer_name);
        let mut min_epoch = 1u64;
        let mut last_dgram_seq = 0u64;
        let conn_dgram = channel.conn.clone();

        loop {
            tokio::select! {
                dgram_res = conn_dgram.read_datagram() => {
                    match dgram_res {
                        Ok(bytes) => {
                            if let Some(dg) = mylink_protocol::PointerDatagram::decode(&bytes) {
                                if dg.epoch >= min_epoch && dg.seq > last_dgram_seq {
                                    last_dgram_seq = dg.seq;
                                    let (lock, cvar) = &*inbox;
                                    if let Ok(mut g) = lock.lock() {
                                        match g.pending_move.as_mut() {
                                            Some(m) => {
                                                m.0 = dg.x as f64;
                                                m.1 = dg.y as f64;
                                                m.2 += dg.dx as f64;
                                                m.3 += dg.dy as f64;
                                            }
                                            None => {
                                                g.pending_move = Some((
                                                    dg.x as f64,
                                                    dg.y as f64,
                                                    dg.dx as f64,
                                                    dg.dy as f64,
                                                ));
                                            }
                                        }
                                        cvar.notify_one();
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            warn!("Datagram channel closed: {e:#}");
                            break;
                        }
                    }
                }
                msg_res = channel.recv_msg() => {
                    match msg_res {
                        Ok(WireMessage::Ping { seq }) => {
                            if let Err(e) = channel.send_msg(&WireMessage::Pong { seq }).await {
                                warn!("Pong send failed: {e:#}");
                                break;
                            }
                        }
                        Ok(msg) => {
                            match &msg {
                                WireMessage::FocusEnter { epoch, .. } => {
                                    min_epoch = *epoch;
                                    last_dgram_seq = 0;
                                }
                                WireMessage::FocusLeave { epoch } => {
                                    // Reject any late in-flight UDP datagrams from the previous focus epoch.
                                    min_epoch = epoch.saturating_add(1);
                                }
                                _ => {}
                            }
                            let (lock, cvar) = &*inbox;
                            if let Ok(mut g) = lock.lock() {
                                // Clear any stale coalesced move when a FocusLeave arrives.
                                if matches!(msg, WireMessage::FocusLeave { .. }) {
                                    g.pending_move = None;
                                }
                                g.discrete.push_back(msg);
                                cvar.notify_one();
                            }
                        }
                        Err(e) => {
                            warn!("Host disconnected: {e:#}");
                            break;
                        }
                    }
                }
            }
        }

        let (lock, cvar) = &*inbox;
        if let Ok(mut g) = lock.lock() {
            g.pending_move = None;
            g.discrete.clear();
            g.release_all = true;
            cvar.notify_one();
        }
        info!("Released all remote keys/buttons. Waiting for Windows host to reconnect...");
    }
}
