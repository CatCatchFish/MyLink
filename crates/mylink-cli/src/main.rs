//! MyLink CLI — Ultra-low-latency Windows (Controller) -> macOS (Receiver) software KVM.

#[cfg(target_os = "macos")]
use mylink_cli::motion;
use mylink_cli::{session, ClipboardSync, InputQueue};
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

        /// Normalized alignment shift of macOS along the shared edge (-0.85..=0.85).
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        edge_offset: f64,

        /// Group input and heartbeats into fewer writes on unreliable links (0 disables).
        #[arg(long, default_value_t=0, value_parser=clap::value_parser!(u64).range(0..=100))]
        batch_ms: u64,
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

        /// Local smoothing span in ms (default: auto, 0: off).
        #[arg(long, value_parser=clap::value_parser!(u64).range(0..=120))]
        smooth_ms: Option<u64>,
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
    // The command-line receiver has no AppKit main loop to display a panel.
    #[cfg(target_os = "macos")]
    mylink_input::locator::set_enabled(false);
    let cli = Cli::parse();
    let secret = match &cli.command {
        Command::Host { pin, .. } => Some(pin),
        Command::Receiver { pin, .. } => pin.as_ref(),
    };
    anyhow::ensure!(
        secret.is_none_or(|v| v.trim().len() >= 6),
        "PIN or shared secret must be at least 6 characters"
    );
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
            edge_offset,
            batch_ms,
        } => {
            #[cfg(windows)]
            {
                run_windows_host(
                    pin,
                    peer,
                    mylink_router::RouterConfig {
                        mac_edge: edge.into(),
                        keymap: keymap.into(),
                        mac_function_row: true,
                        pointer_speed: speed,
                        scroll_speed,
                        edge_resistance_px: edge_resistance,
                        edge_offset: edge_offset.clamp(-0.85, 0.85),
                    },
                    Duration::from_millis(batch_ms),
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
                    edge_offset,
                    batch_ms,
                );
                anyhow::bail!("`mylink host` is only supported on Windows in this MVP.");
            }
        }
        Command::Receiver {
            port,
            pin,
            natural_scroll,
            smooth_ms,
        } => {
            #[cfg(target_os = "macos")]
            {
                run_macos_receiver(port, pin, natural_scroll, smooth_ms).await
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (port, pin, natural_scroll, smooth_ms);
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
    config: mylink_router::RouterConfig,
    batch: Duration,
) -> Result<()> {
    use mylink_core::DesktopGeometry;
    use mylink_input::windows::{enumerate_displays, WinHostCapture};
    use mylink_input::HostCapture;
    use mylink_router::{HostRouter, RouterConfig, RouterOutput};
    use std::sync::{Arc, Mutex, OnceLock};
    use tokio::sync::Notify;
    let RouterConfig {
        mac_edge: edge,
        keymap,
        pointer_speed: speed,
        scroll_speed,
        edge_resistance_px: edge_resistance,
        edge_offset: _,
        mac_function_row: _,
    } = config;
    info!("Input batch interval: {} ms", batch.as_millis());
    anyhow::ensure!(
        speed.is_finite() && speed > 0. && scroll_speed.is_finite() && scroll_speed > 0.,
        "speed multipliers must be finite and positive"
    );
    anyhow::ensure!(
        edge_resistance.is_finite() && edge_resistance >= 0.,
        "edge resistance must be finite and non-negative"
    );
    let win_geom = enumerate_displays()?;
    info!("Windows displays detected ({}):", win_geom.displays.len());
    for d in &win_geom.displays {
        info!(
            "  - {} ({}x{} at {:.0},{:.0}, scale={:.2}, primary={})",
            d.name, d.bounds.w, d.bounds.h, d.bounds.x, d.bounds.y, d.scale_factor, d.is_primary
        );
    }

    let router = Arc::new(Mutex::new(HostRouter::new(config, win_geom)));

    let queue = Arc::new(if batch >= Duration::from_millis(32) {
        InputQueue::with_move_bucket(Duration::from_millis(16), 6)
    } else {
        InputQueue::default()
    });
    let producer = queue.clone();
    let capture_slot: Arc<OnceLock<std::sync::Weak<WinHostCapture>>> = Arc::new(OnceLock::new());

    let router_cb = router.clone();
    let capture_cb = capture_slot.clone();
    let overflow = Arc::new(Notify::new());
    let overflow_cb = overflow.clone();
    let capture = Arc::new(WinHostCapture::start(Arc::new(move |ev| {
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
                RouterOutput::FocusChanged { .. } => {}
            }
        }
        disp
    }))?);
    let _ = capture_slot.set(Arc::downgrade(&capture));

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

        queue.reset(false);
        router.lock().unwrap().on_peer_connected(mac_geom);
        let (clip_tx, clip_rx) = tokio::sync::mpsc::channel(8);
        let clip_sync = ClipboardSync::start(
            Arc::new(std::sync::atomic::AtomicBool::new(true)),
            clip_tx,
        );
        let result = tokio::select! {
            result = session::host(
                channel,
                &queue,
                batch,
                clip_rx,
                |geom| router.lock().unwrap().update_mac_geometry(geom),
                |msg| clip_sync.handle_remote(msg),
            ) => result,
            _ = overflow.notified() => Err(anyhow::anyhow!("input queue saturated or capture mode change failed")),
        };
        drop(clip_sync);
        // Connection lost: immediately reclaim local Windows control!
        let outputs = {
            let mut guard = router.lock().unwrap_or_else(|e| e.into_inner());
            guard.on_peer_disconnected();
            guard.drain_outputs()
        };
        for out in outputs {
            if let RouterOutput::SetCaptureMode { mode, warp_to } = out {
                capture.set_mode(mode, warp_to)?;
            }
        }

        if let Err(e) = result {
            warn!("Session ended: {e:#}");
        }
        warn!("Reclaimed local Windows focus. Retrying in 2s...");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(target_os = "macos")]
async fn run_macos_receiver(
    port: u16,
    pin: Option<String>,
    natural_scroll: bool,
    smooth_ms: Option<u64>,
) -> Result<()> {
    use mylink_input::macos::{enumerate_displays, is_accessibility_trusted, MacInjector};
    use mylink_protocol::WireMessage;
    use rand::Rng;
    use std::sync::Arc;
    let pin =
        pin.unwrap_or_else(|| format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32)));

    if !is_accessibility_trusted() {
        warn!("=====================================================================");
        warn!("macOS Accessibility permission is REQUIRED to control mouse/keyboard!");
        warn!("Open: System Settings -> Privacy & Security -> Accessibility");
        anyhow::bail!("Enable your terminal app (or the `mylink` binary), then restart.");
    }

    let displays = enumerate_displays()?;
    info!("macOS displays detected ({}):", displays.displays.len());
    for d in &displays.displays {
        info!(
            "  - {} ({}x{} at {:.0},{:.0}, scale={:.2}, primary={})",
            d.name, d.bounds.w, d.bounds.h, d.bounds.x, d.bounds.y, d.scale_factor, d.is_primary
        );
    }

    let listener = mylink_net::ReceiverListener::bind(port)?;
    let port = listener.local_addr()?.port();
    let _mdns = match mylink_net::MdnsAdvertiser::start(port) {
        Ok(m) => Some(m),
        Err(e) => {
            warn!("mDNS advertisement failed (you can still connect with --peer): {e:#}");
            None
        }
    };

    let acceptor = listener.acceptor();
    let cert_sha256 = listener.cert_sha256();

    let (ready, initialized) = tokio::sync::oneshot::channel();
    let inbox = Arc::new(InputQueue::with_move_bucket(Duration::ZERO, 12));
    let inbox_worker = inbox.clone();
    let runtime = tokio::runtime::Handle::current();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker = std::thread::Builder::new()
        .name("mylink-mac-inject".into())
        .spawn(move || {
            mylink_input::macos::elevate_thread_qos();
            let mut injector = match MacInjector::new(natural_scroll) {
                Ok(injector) => injector,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            let motion = motion::Motion::new(smooth_ms);
            runtime.block_on(motion.run(&inbox_worker, stopped, |msg| match msg {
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
            // Dropping the injector releases any remaining keys and buttons.
        })?;
    initialized.await??;
    info!(
        "Pointer smoothing: {}",
        smooth_ms.map_or_else(|| "auto".to_string(), |ms| format!("{ms} ms"))
    );
    info!("=========================================================");
    info!("MyLink macOS Receiver listening on TCP port {port} (TLS 1.3)");
    eprintln!("Pairing PIN: {pin}");
    info!("=========================================================");

    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    let mut sessions = tokio::task::JoinSet::new();
    let mut has_active = false;
    let mut handshakes = tokio::task::JoinSet::new();
    let mut arrival = 0u64;
    let mut newest = 0u64;

    loop {
        let replacement = tokio::select! {
            biased;
            _ = &mut shutdown => {
                sessions.shutdown().await;
                let _ = stop.send(());
                let _ = worker.join();
                return Ok(());
            }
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
            inbox.reset(true);
            info!("Session ended, queued release of all remote keys/buttons");
        }
        let Some(channel) = replacement else { continue };
        info!(
            "Session active with Windows host '{}' ({})",
            channel.peer_name, channel.remote_addr
        );

        let queue = inbox.clone();
        sessions.spawn(async move {
            let (clip_tx, clip_rx) = tokio::sync::mpsc::channel(8);
            let clip_sync = ClipboardSync::start(
                Arc::new(std::sync::atomic::AtomicBool::new(true)),
                clip_tx,
            );
            if let Err(e) = session::receiver(
                channel,
                &queue,
                session::LIVENESS,
                clip_rx,
                |msg| clip_sync.handle_remote(msg),
            )
            .await
            {
                warn!("Session ended: {e:#}");
            }
            drop(clip_sync);
        });
        has_active = true;
    }
}
