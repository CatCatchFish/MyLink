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
    use mylink_protocol::WireMessage;
    use mylink_router::{HostRouter, RouterConfig, RouterOutput};
    use tokio::sync::mpsc;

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

    let (wire_tx, mut wire_rx) = mpsc::channel::<WireMessage>(2048);
    let capture_slot: Arc<OnceLock<Arc<WinHostCapture>>> = Arc::new(OnceLock::new());

    let router_cb = router.clone();
    let capture_cb = capture_slot.clone();
    let wire_tx_cb = wire_tx.clone();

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
                RouterOutput::Send(msg) => {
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
        {
            let mut guard = router.lock().unwrap_or_else(|e| e.into_inner());
            guard.on_peer_connected(mac_geom);
        }

        let mut ping_interval = tokio::time::interval(Duration::from_millis(500));
        let mut seq = 0u64;

        loop {
            tokio::select! {
                Some(msg) = wire_rx.recv() => {
                    if let Err(e) = channel.send_msg(&msg).await {
                        warn!("Send failed (disconnecting): {e:#}");
                        break;
                    }
                }
                _ = ping_interval.tick() => {
                    seq += 1;
                    if let Err(e) = channel.send_msg(&WireMessage::Ping { seq }).await {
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
    use mylink_input::macos::{MacInjector, enumerate_displays, is_accessibility_trusted};
    use mylink_protocol::WireMessage;
    use rand::Rng;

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
    let mut injector = MacInjector::new(natural_scroll)?;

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
        loop {
            match channel.recv_msg().await {
                Ok(WireMessage::FocusEnter { x, y, .. }) => {
                    injector.focus_enter(x, y);
                }
                Ok(WireMessage::FocusLeave { .. }) => {
                    injector.release_all();
                }
                Ok(WireMessage::PointerMove { x, y, dx, dy, .. }) => {
                    injector.move_pointer(x, y, dx, dy);
                }
                Ok(WireMessage::Button {
                    button, pressed, ..
                }) => {
                    injector.button(button, pressed);
                }
                Ok(WireMessage::Scroll { dx, dy, .. }) => {
                    injector.scroll(dx, dy);
                }
                Ok(WireMessage::Key { code, pressed, .. }) => {
                    injector.key(code, pressed);
                }
                Ok(WireMessage::Ping { seq }) => {
                    if let Err(e) = channel.send_msg(&WireMessage::Pong { seq }).await {
                        warn!("Pong send failed: {e:#}");
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    warn!("Host disconnected: {e:#}");
                    break;
                }
            }
        }
        injector.release_all();
        info!("Released all remote keys/buttons. Waiting for Windows host to reconnect...");
    }
}
