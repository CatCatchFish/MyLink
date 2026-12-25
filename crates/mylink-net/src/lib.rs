//! Encrypted QUIC transport and LAN mDNS discovery for MyLink.
//!
//! Security model:
//! - Every connection uses QUIC with TLS 1.3 encryption (self-signed Ed25519 certificate).
//! - Immediately after the QUIC bidirectional stream opens, Host and Receiver perform
//!   mutual HMAC-SHA256 authentication bound to the TLS server certificate SHA-256
//!   fingerprint and the user's shared PIN/secret.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use mylink_core::{DisplayInfo, PeerRole};
use mylink_protocol::{
    MAX_FRAME_LEN, PROTOCOL_VERSION, PointerDatagram, WireMessage, compute_auth_proof,
    decode_payload, encode_frame, verify_auth_proof,
};
pub use quinn::Connection as QuicConnection;
use quinn::congestion::{Controller, ControllerFactory};
use quinn::{
    ClientConfig, Connection, Endpoint, Incoming, RecvStream, SendStream, ServerConfig,
    TransportConfig,
};
use rustls::DigitallySignedStruct;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

pub const DEFAULT_PORT: u16 = 24800;
pub const MDNS_SERVICE_TYPE: &str = "_mylink._udp.local.";
const ALPN: &[u8] = b"mylink/1";

/// Discovered receiver on the local network.
#[derive(Clone, Debug)]
pub struct DiscoveredPeer {
    pub name: String,
    pub addr: SocketAddr,
}

/// Active authenticated bidirectional framing stream over QUIC.
pub struct WireChannel {
    /// Keeps the client UDP endpoint alive for the duration of the session.
    pub _endpoint: Option<Endpoint>,
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
    pub peer_name: String,
    pub peer_displays: Vec<DisplayInfo>,
}

impl WireChannel {
    pub async fn send_msg(&mut self, msg: &WireMessage) -> Result<()> {
        write_frame(&mut self.send, msg).await
    }

    pub async fn recv_msg(&mut self) -> Result<WireMessage> {
        read_frame(&mut self.recv).await
    }

    /// Sends a 32-byte unreliable QUIC datagram (zero Head-of-Line blocking for mouse moves).
    pub fn send_pointer_datagram(&self, dgram: &PointerDatagram) -> Result<()> {
        let raw = dgram.encode();
        self.conn
            .send_datagram(raw.to_vec().into())
            .context("QUIC send_datagram failed")?;
        Ok(())
    }

    /// Receives the next valid `PointerDatagram` from the QUIC connection.
    pub async fn recv_pointer_datagram(&self) -> Result<PointerDatagram> {
        loop {
            let bytes = self
                .conn
                .read_datagram()
                .await
                .context("QUIC read_datagram failed")?;
            if let Some(dgram) = PointerDatagram::decode(&bytes) {
                return Ok(dgram);
            }
        }
    }
}

/// Writes a length-prefixed `WireMessage` onto a QUIC `SendStream`.
pub async fn write_frame(send: &mut SendStream, msg: &WireMessage) -> Result<()> {
    let bytes = encode_frame(msg)?;
    send.write_all(&bytes).await.context("QUIC write failed")?;
    Ok(())
}

/// Reads a length-prefixed `WireMessage` from a QUIC `RecvStream`.
pub async fn read_frame(recv: &mut RecvStream) -> Result<WireMessage> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .context("QUIC read frame length failed")?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        bail!("incoming frame too large: {len} bytes");
    }
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload)
        .await
        .context("QUIC read frame payload failed")?;
    Ok(decode_payload(&payload)?)
}

#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Fixed congestion window for LAN interactive input so Wi-Fi packet loss or ECN
/// bursts never collapse the congestion window into multi-second stalls.
#[derive(Debug, Default)]
struct FixedWindowConfig;

impl ControllerFactory for FixedWindowConfig {
    fn build(
        self: Arc<Self>,
        _now: std::time::Instant,
        _current_mtu: u16,
    ) -> Box<dyn Controller> {
        Box::new(FixedWindow)
    }
}

#[derive(Clone)]
struct FixedWindow;

impl Controller for FixedWindow {
    fn on_congestion_event(
        &mut self,
        _now: std::time::Instant,
        _sent: std::time::Instant,
        _is_persistent_congestion: bool,
        _lost_bytes: u64,
    ) {
    }
    fn on_mtu_update(&mut self, _new_mtu: u16) {}
    fn window(&self) -> u64 {
        2 * 1024 * 1024
    }
    fn initial_window(&self) -> u64 {
        2 * 1024 * 1024
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

fn build_transport_config() -> Arc<TransportConfig> {
    let mut transport = TransportConfig::default();
    // Application heartbeats run every 2s. Use QUIC keepalive only as a fallback.
    transport.keep_alive_interval(Some(Duration::from_secs(4)));
    // The protocol uses exactly one bidirectional control stream.
    transport.max_concurrent_bidi_streams(1u32.into());
    transport.max_concurrent_uni_streams(0u32.into());
    transport
        .max_idle_timeout(Some(Duration::from_secs(10).try_into().unwrap()));
    // Disable PMTUD probes and UDP GSO segmentation to avoid Windows Wi-Fi / virtual TUN
    // driver stalls (e.g. WSAEHOSTUNREACH 10065 / blackhole MTU drops).
    transport.mtu_discovery_config(None);
    transport.enable_segmentation_offload(false);
    // Keep interactive window steady across transient Wi-Fi packet drops.
    transport.congestion_controller_factory(Arc::new(FixedWindowConfig));
    transport.send_window(2 * 1024 * 1024);
    transport.datagram_receive_buffer_size(Some(64 * 1024));
    transport.datagram_send_buffer_size(16 * 1024);
    Arc::new(transport)
}

/// Generates an ephemeral self-signed certificate and returns `(ServerConfig, cert_sha256)`.
pub fn make_server_config() -> Result<(ServerConfig, [u8; 32])> {
    let certified = rcgen::generate_simple_self_signed(vec!["mylink.local".to_string()])
        .context("failed to generate self-signed cert")?;
    let cert_der = CertificateDer::from(certified.cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.key_pair.serialize_der(),
    ));
    let cert_sha256: [u8; 32] = Sha256::digest(cert_der.as_ref()).into();

    let mut tls = rustls::ServerConfig::builder_with_provider(ring_provider())
        .with_safe_default_protocol_versions()
        .context("TLS protocol versions failed")?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .context("invalid TLS server cert")?;
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
        .context("failed to build QUIC server crypto")?;
    let mut server_config = ServerConfig::with_crypto(Arc::new(quic_crypto));
    server_config.transport_config(build_transport_config());
    Ok((server_config, cert_sha256))
}

/// Custom TLS verifier that records the peer's certificate SHA-256 fingerprint
/// while still enforcing TLS 1.3 handshake signature verification.
#[derive(Debug)]
struct CaptureCertVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    observed_sha256: Arc<Mutex<Option<[u8; 32]>>>,
}

impl ServerCertVerifier for CaptureCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if let Ok(mut guard) = self.observed_sha256.lock() {
            *guard = Some(digest);
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Starts a QUIC listener for the macOS Receiver.
pub fn bind_receiver_endpoint(port: u16) -> Result<(Endpoint, [u8; 32])> {
    let (server_cfg, cert_sha256) = make_server_config()?;
    let bind_addr: SocketAddr = ([0, 0, 0, 0], port).into();
    let endpoint = Endpoint::server(server_cfg, bind_addr)
        .with_context(|| format!("failed to bind QUIC receiver on {bind_addr}"))?;
    Ok((endpoint, cert_sha256))
}

/// Authenticates a single accepted QUIC `Incoming` connection from a Windows Host.
pub async fn authenticate_incoming(
    incoming: Incoming,
    cert_sha256: &[u8; 32],
    secret: &str,
    local_displays: Vec<DisplayInfo>,
) -> Result<WireChannel> {
    let remote = incoming.remote_address();
    let conn = incoming
        .await
        .with_context(|| format!("QUIC handshake from {remote} failed"))?;
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .with_context(|| format!("accept_bi from {remote} failed"))?;

    let hello = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv))
        .await
        .with_context(|| format!("Hello timeout from {remote}"))??;

    match hello {
        WireMessage::Hello {
            version,
            device_name,
            role: PeerRole::Host,
            auth_proof,
        } => {
            if version != PROTOCOL_VERSION {
                let _ = write_frame(
                    &mut send,
                    &WireMessage::AuthReject {
                        reason: format!(
                            "protocol version mismatch: got {version}, expected {PROTOCOL_VERSION}"
                        ),
                    },
                )
                .await;
                bail!("protocol version mismatch from {remote}");
            }
            if !verify_auth_proof(secret, cert_sha256, PeerRole::Host, &auth_proof) {
                warn!("rejected host {device_name} ({remote}): invalid PIN/secret");
                let _ = write_frame(
                    &mut send,
                    &WireMessage::AuthReject {
                        reason: "invalid PIN / secret".into(),
                    },
                )
                .await;
                bail!("invalid PIN/secret from {remote}");
            }

            let local_name = gethostname::gethostname().to_string_lossy().into_owned();
            let resp_proof = compute_auth_proof(secret, cert_sha256, PeerRole::Receiver);
            write_frame(
                &mut send,
                &WireMessage::Welcome {
                    version: PROTOCOL_VERSION,
                    device_name: local_name,
                    displays: local_displays,
                    auth_proof: resp_proof,
                },
            )
            .await?;

            info!("authenticated host '{device_name}' from {remote}");
            Ok(WireChannel {
                _endpoint: None,
                conn,
                send,
                recv,
                peer_name: device_name,
                peer_displays: Vec::new(),
            })
        }
        other => bail!("unexpected first frame from {remote}: {other:?}"),
    }
}

/// Accepts and authenticates one Windows Host connection on the macOS Receiver.
pub async fn accept_host(
    endpoint: &Endpoint,
    cert_sha256: &[u8; 32],
    secret: &str,
    local_displays: Vec<DisplayInfo>,
) -> Result<WireChannel> {
    loop {
        let Some(incoming) = endpoint.accept().await else {
            bail!("QUIC receiver endpoint closed");
        };
        match authenticate_incoming(incoming, cert_sha256, secret, local_displays.clone()).await {
            Ok(ch) => return Ok(ch),
            Err(e) => warn!("rejected incoming host: {e:#}"),
        }
    }
}

/// Probes the OS routing table to find the exact local IP reaching `target`,
/// avoiding multi-homed / virtual TUN adapter source-IP confusion on Windows.
fn local_bind_addr_for(target: SocketAddr) -> SocketAddr {
    let probe_bind: SocketAddr = if target.is_ipv6() {
        ([0u16; 8], 0).into()
    } else {
        ([0, 0, 0, 0], 0).into()
    };
    if let Ok(sock) = std::net::UdpSocket::bind(probe_bind) {
        if sock.connect(target).is_ok() {
            if let Ok(local) = sock.local_addr() {
                return SocketAddr::new(local.ip(), 0);
            }
        }
    }
    probe_bind
}

/// Connects from the Windows Host to a macOS Receiver and performs mutual authentication.
pub async fn connect_to_receiver(addr: SocketAddr, secret: &str) -> Result<WireChannel> {
    let provider = ring_provider();
    let observed_sha256 = Arc::new(Mutex::new(None));
    let verifier = Arc::new(CaptureCertVerifier {
        provider: provider.clone(),
        observed_sha256: observed_sha256.clone(),
    });

    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("TLS protocol versions failed")?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .context("failed to build QUIC client crypto")?;
    let mut client_cfg = ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(build_transport_config());

    let bind_addr = local_bind_addr_for(addr);
    let mut endpoint = Endpoint::client(bind_addr)
        .with_context(|| format!("failed to create QUIC client endpoint on {bind_addr}"))?;
    endpoint.set_default_client_config(client_cfg);

    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect(addr, "mylink.local")?,
    )
    .await
    .with_context(|| format!("timed out connecting to {addr}"))??;

    let cert_sha256 = observed_sha256
        .lock()
        .ok()
        .and_then(|g| *g)
        .context("missing peer TLS certificate fingerprint")?;

    let (mut send, mut recv) = conn.open_bi().await?;
    let local_name = gethostname::gethostname().to_string_lossy().into_owned();
    let proof = compute_auth_proof(secret, &cert_sha256, PeerRole::Host);
    write_frame(
        &mut send,
        &WireMessage::Hello {
            version: PROTOCOL_VERSION,
            device_name: local_name,
            role: PeerRole::Host,
            auth_proof: proof,
        },
    )
    .await?;

    let reply = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv))
        .await
        .context("timed out waiting for Welcome")??;

    match reply {
        WireMessage::Welcome {
            version,
            device_name,
            displays,
            auth_proof,
        } => {
            if version != PROTOCOL_VERSION {
                bail!("protocol version mismatch: receiver={version}, local={PROTOCOL_VERSION}");
            }
            if !verify_auth_proof(secret, &cert_sha256, PeerRole::Receiver, &auth_proof) {
                bail!("receiver mutual authentication failed (possible MITM or wrong PIN)");
            }
            info!(
                "connected & authenticated to receiver '{device_name}' ({addr}), {} display(s)",
                displays.len()
            );
            Ok(WireChannel {
                _endpoint: Some(endpoint),
                conn,
                send,
                recv,
                peer_name: device_name,
                peer_displays: displays,
            })
        }
        WireMessage::AuthReject { reason } => bail!("receiver rejected connection: {reason}"),
        other => bail!("unexpected response from receiver: {other:?}"),
    }
}

/// Advertises the macOS Receiver via mDNS (`_mylink._udp.local.`).
pub struct MdnsAdvertiser {
    _daemon: ServiceDaemon,
}

impl MdnsAdvertiser {
    pub fn start(port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new().context("failed to start mDNS daemon")?;
        let host = gethostname::gethostname().to_string_lossy().into_owned();
        let clean_host: String = host
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let instance = if clean_host.is_empty() {
            "MyLink-Mac".to_string()
        } else {
            format!("MyLink-{clean_host}")
        };
        let host_fqdn = format!("{instance}.local.");
        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance,
            &host_fqdn,
            "",
            port,
            &[("role", "receiver"), ("v", "1")][..],
        )?
        .enable_addr_auto();
        daemon.register(info)?;
        info!("mDNS advertising {instance} on UDP port {port}");
        Ok(Self { _daemon: daemon })
    }
}

/// Discovers the first MyLink Receiver on the local network via mDNS.
pub async fn discover_receiver(timeout: Duration) -> Result<DiscoveredPeer> {
    tokio::task::spawn_blocking(move || {
        let daemon = ServiceDaemon::new().context("failed to start mDNS browser")?;
        let rx = daemon.browse(MDNS_SERVICE_TYPE)?;
        let deadline = std::time::Instant::now() + timeout;

        while std::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(rem.min(Duration::from_millis(250))) {
                Ok(ServiceEvent::ServiceResolved(info)) => {
                    let ipv4 = info
                        .get_addresses()
                        .iter()
                        .find(|ip| matches!(ip, IpAddr::V4(v4) if !v4.is_loopback()))
                        .copied();
                    if let Some(ip) = ipv4 {
                        let addr = SocketAddr::new(ip, info.get_port());
                        let name = info.get_fullname().to_string();
                        debug!("mDNS resolved receiver {name} at {addr}");
                        let _ = daemon.shutdown();
                        return Ok(DiscoveredPeer { name, addr });
                    }
                }
                Ok(_) => {}
                Err(flume_err) => {
                    if flume_err.to_string().contains("disconnected") {
                        break;
                    }
                }
            }
        }
        let _ = daemon.shutdown();
        bail!("no MyLink receiver discovered via mDNS within {timeout:?}; pass --peer <MAC_IP:PORT>")
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use mylink_core::{KeyCode, Rect};

    #[tokio::test]
    async fn quic_mutual_auth_and_input_roundtrip() {
        let (endpoint, cert_sha256) = bind_receiver_endpoint(0).unwrap();
        let addr: SocketAddr = ([127, 0, 0, 1], endpoint.local_addr().unwrap().port()).into();
        let displays = vec![DisplayInfo {
            id: "mac-main".into(),
            name: "MacBook Pro".into(),
            bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
            scale_factor: 2.0,
            is_primary: true,
        }];

        let server = tokio::spawn({
            let endpoint = endpoint.clone();
            let displays = displays.clone();
            async move {
                let mut ch = accept_host(&endpoint, &cert_sha256, "482910", displays)
                    .await
                    .unwrap();
                let m1 = ch.recv_msg().await.unwrap();
                let m2 = ch.recv_msg().await.unwrap();
                let d1 = ch.recv_pointer_datagram().await.unwrap();
                (m1, m2, d1)
            }
        });

        // Wrong PIN must be rejected.
        let bad = connect_to_receiver(addr, "000000").await;
        assert!(bad.is_err(), "wrong PIN should be rejected");

        // Correct PIN authenticates and receives macOS display list.
        let mut client = connect_to_receiver(addr, "482910").await.unwrap();
        assert_eq!(client.peer_displays, displays);

        let enter = WireMessage::FocusEnter {
            epoch: 1,
            x: 10.0,
            y: 491.0,
        };
        let key = WireMessage::Key {
            epoch: 1,
            code: KeyCode::LEFT_GUI,
            pressed: true,
        };
        let dgram = PointerDatagram {
            epoch: 1,
            seq: 42,
            x: 256.5,
            y: 300.25,
            dx: 3.5,
            dy: -1.5,
        };
        client.send_msg(&enter).await.unwrap();
        client.send_msg(&key).await.unwrap();
        client.send_pointer_datagram(&dgram).unwrap();

        let (r1, r2, rd1) = server.await.unwrap();
        assert_eq!(r1, enter);
        assert_eq!(r2, key);
        assert_eq!(rd1, dgram);
    }

    #[tokio::test]
    async fn concurrent_datagrams_and_reliable_frames_never_corrupt_stream() {
        let (endpoint, cert_sha256) = bind_receiver_endpoint(0).unwrap();
        let addr: SocketAddr = ([127, 0, 0, 1], endpoint.local_addr().unwrap().port()).into();

        let server = tokio::spawn({
            let endpoint = endpoint.clone();
            async move {
                let mut ch = accept_host(&endpoint, &cert_sha256, "999888", vec![])
                    .await
                    .unwrap();
                let conn_dg = ch.conn.clone();
                let dg_task = tokio::spawn(async move {
                    let mut count = 0usize;
                    while let Ok(b) = conn_dg.read_datagram().await {
                        if PointerDatagram::decode(&b).is_some() {
                            count += 1;
                        }
                    }
                    count
                });

                let mut reliable_count = 0usize;
                for expected in 1..=200u64 {
                    let msg = read_frame(&mut ch.recv).await.unwrap();
                    match msg {
                        WireMessage::Ping { seq } => {
                            assert_eq!(seq, expected);
                            write_frame(&mut ch.send, &WireMessage::Pong { seq })
                                .await
                                .unwrap();
                            reliable_count += 1;
                        }
                        other => panic!("unexpected msg: {other:?}"),
                    }
                }
                dg_task.abort();
                reliable_count
            }
        });

        let client = connect_to_receiver(addr, "999888").await.unwrap();
        let conn_dg = client.conn.clone();
        let dg_sender = tokio::spawn(async move {
            for seq in 1..=500u64 {
                let dg = PointerDatagram {
                    epoch: 1,
                    seq,
                    x: seq as f32,
                    y: seq as f32,
                    dx: 1.0,
                    dy: 1.0,
                };
                let _ = conn_dg.send_datagram(dg.encode().to_vec().into());
                if seq % 20 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        });

        let mut recv = client.recv;
        let mut send = client.send;
        let reader = tokio::spawn(async move {
            for expected in 1..=200u64 {
                let msg = read_frame(&mut recv).await.unwrap();
                assert_eq!(msg, WireMessage::Pong { seq: expected });
            }
        });
        for seq in 1..=200u64 {
            write_frame(&mut send, &WireMessage::Ping { seq })
                .await
                .unwrap();
        }
        dg_sender.await.unwrap();
        reader.await.unwrap();
        assert_eq!(server.await.unwrap(), 200);
    }
}
