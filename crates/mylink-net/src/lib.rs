//! Encrypted TLS 1.3 over TCP (`TCP_NODELAY` + OS keepalive) transport and LAN mDNS discovery.
//!
//! Security model:
//! - Every connection uses TLS 1.3 encryption (self-signed certificate).
//! - Immediately after the TLS handshake, Host and Receiver perform mutual HMAC-SHA256
//!   authentication bound to the server's TLS certificate SHA-256 fingerprint and shared PIN.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use mylink_core::{DisplayInfo, PeerRole};
use mylink_protocol::{
    compute_auth_proof, decode_payload, encode_frame, verify_auth_proof, WireMessage,
    MAX_FRAME_LEN, PROTOCOL_VERSION,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::DigitallySignedStruct;
use sha2::{Digest, Sha256};
use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use tracing::{debug, info, warn};

pub const DEFAULT_PORT: u16 = 24800;
const PREVIEW_ALPN: &[u8] = b"mylink-wallpaper/1";
pub const MDNS_SERVICE_TYPE: &str = "_mylink._tcp.local.";

/// Discovered receiver on the local network.
#[derive(Clone, Debug)]
pub struct DiscoveredPeer {
    pub name: String,
    pub addr: SocketAddr,
    pub addresses: Vec<SocketAddr>,
}

/// Owned read half of an authenticated TLS 1.3 connection.
pub struct WireReader {
    inner: ReadHalf<TlsStream<TcpStream>>,
}

impl WireReader {
    pub async fn recv_msg(&mut self) -> Result<WireMessage> {
        read_frame(&mut self.inner).await
    }
}

/// Owned write half of an authenticated TLS 1.3 connection.
pub struct WireWriter {
    #[cfg(windows)]
    socket: std::os::windows::io::RawSocket,
    inner: WriteHalf<TlsStream<TcpStream>>,
}

impl WireWriter {
    /// Payload-free transport counters for a stalled connection.
    #[cfg(windows)]
    pub fn tcp_stats(&self) -> String {
        use windows_sys::Win32::Networking::WinSock::{TCP_INFO_v0, WSAIoctl, SIO_TCP_INFO};
        let version = 0u32;
        let mut info = TCP_INFO_v0::default();
        let mut size = 0;
        // SAFETY: the write half keeps this socket alive. Synchronous ioctl,
        // with stack buffers matching the version and sizes supplied.
        let rc = unsafe {
            WSAIoctl(
                self.socket as usize,
                SIO_TCP_INFO,
                (&raw const version).cast(),
                std::mem::size_of_val(&version) as u32,
                (&raw mut info).cast(),
                std::mem::size_of_val(&info) as u32,
                &mut size,
                std::ptr::null_mut(),
                None,
            )
        };
        if rc != 0 {
            return "tcp_stats=unavailable".into();
        }
        format!(
            "rtt_us={} inflight={} retrans_bytes={} send_window={} out={} in={}",
            info.RttUs,
            info.BytesInFlight,
            info.BytesRetrans,
            info.SndWnd,
            info.BytesOut,
            info.BytesIn
        )
    }

    pub async fn send_msg(&mut self, msg: &WireMessage) -> Result<()> {
        write_frame(&mut self.inner, msg).await
    }

    /// One TLS write, preserving the existing frame boundaries and ordering.
    pub async fn send_batch(
        &mut self,
        messages: &[WireMessage],
        bytes: &mut Vec<u8>,
    ) -> Result<()> {
        bytes.clear();
        let mut small = [0; 128];
        for msg in messages {
            if let Some(frame) = mylink_protocol::encode_small_frame(msg, &mut small) {
                bytes.extend_from_slice(frame);
            } else {
                bytes.extend_from_slice(&encode_frame(msg)?);
            }
        }
        self.inner
            .write_all(bytes)
            .await
            .context("TLS batch write failed")?;
        self.inner.flush().await.context("TLS batch flush failed")
    }

    pub async fn shutdown(&mut self) {
        let _ = self.inner.shutdown().await;
    }
}

/// Authenticated full-duplex TLS 1.3 channel over TCP.
pub struct WireChannel {
    pub reader: WireReader,
    pub writer: WireWriter,
    pub peer_name: String,
    pub peer_displays: Vec<DisplayInfo>,
    pub remote_addr: SocketAddr,
    pub supports_preview: bool,
}

impl WireChannel {
    pub async fn send_msg(&mut self, msg: &WireMessage) -> Result<()> {
        self.writer.send_msg(msg).await
    }

    pub async fn recv_msg(&mut self) -> Result<WireMessage> {
        self.reader.recv_msg().await
    }

    pub fn split(self) -> (WireReader, WireWriter) {
        (self.reader, self.writer)
    }
}

/// Receiver TCP + TLS 1.3 listener.
pub struct ReceiverListener {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    cert_sha256: [u8; 32],
}

impl ReceiverListener {
    pub fn bind(port: u16) -> Result<Self> {
        let (tls_cfg, cert_sha256) = make_server_tls_config()?;
        let bind_addr: SocketAddr = ([0, 0, 0, 0], port).into();
        let std_listener = std::net::TcpListener::bind(bind_addr)
            .with_context(|| format!("failed to bind TCP receiver on {bind_addr}"))?;
        std_listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(std_listener)?;
        Ok(Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(tls_cfg)),
            cert_sha256,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    pub fn acceptor(&self) -> TlsAcceptor {
        self.acceptor.clone()
    }

    pub fn cert_sha256(&self) -> [u8; 32] {
        self.cert_sha256
    }

    /// Accepts the next raw TCP connection (non-blocking with respect to TLS handshake).
    pub async fn accept_raw(&self) -> Result<(TcpStream, SocketAddr)> {
        let (stream, remote) = self.listener.accept().await?;
        configure_tcp_stream(&stream);
        Ok((stream, remote))
    }

    /// Accepts and authenticates one Windows Host connection sequentially (helper for tests).
    pub async fn accept_host(
        &self,
        secret: &str,
        local_displays: Vec<DisplayInfo>,
    ) -> Result<WireChannel> {
        loop {
            let (stream, remote) = self.accept_raw().await?;
            match authenticate_incoming(
                stream,
                remote,
                self.acceptor.clone(),
                self.cert_sha256,
                secret,
                local_displays.clone(),
            )
            .await
            {
                Ok(ch) => return Ok(ch),
                Err(e) => warn!("rejected incoming host {remote}: {e:#}"),
            }
        }
    }
}

fn configure_tcp_stream(stream: &TcpStream) {
    if let Err(e) = stream.set_nodelay(true) {
        warn!("failed to set TCP_NODELAY: {e}");
    }
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(5))
        .with_interval(Duration::from_secs(1));
    if let Err(e) = SockRef::from(stream).set_tcp_keepalive(&keepalive) {
        debug!("failed to set TCP keepalive: {e}");
    }
}

/// Writes a length-prefixed `WireMessage` onto an async stream and flushes immediately.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, msg: &WireMessage) -> Result<()> {
    let mut small = [0; 128];
    let big;
    let bytes = match mylink_protocol::encode_small_frame(msg, &mut small) {
        Some(frame) => frame,
        None => {
            big = encode_frame(msg)?;
            &big
        }
    };
    writer.write_all(bytes).await.context("TLS write failed")?;
    writer.flush().await.context("TLS flush failed")?;
    Ok(())
}

/// Reads a length-prefixed `WireMessage` from an async stream.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<WireMessage> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .await
        .context("TLS read frame length failed")?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        bail!("incoming frame too large: {len} bytes");
    }
    let mut small = [0; 128];
    let mut big;
    let payload = if len <= small.len() {
        &mut small[..len]
    } else {
        big = vec![0; len];
        &mut big[..]
    };
    reader
        .read_exact(payload)
        .await
        .context("TLS read frame payload failed")?;
    Ok(decode_payload(payload)?)
}

#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn make_server_tls_config() -> Result<(rustls::ServerConfig, [u8; 32])> {
    let certified = rcgen::generate_simple_self_signed(vec!["mylink.local".to_string()])
        .context("failed to generate self-signed cert")?;
    let cert_der = CertificateDer::from(certified.cert.der().to_vec());
    let key_der =
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));
    let cert_sha256: [u8; 32] = Sha256::digest(cert_der.as_ref()).into();

    let mut tls = rustls::ServerConfig::builder_with_provider(ring_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("TLS protocol versions failed")?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .context("invalid TLS server cert")?;
    tls.alpn_protocols = vec![PREVIEW_ALPN.to_vec()];
    Ok((tls, cert_sha256))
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

/// Completes TLS 1.3 handshake and mutual PIN authentication for an incoming TCP connection.
pub async fn authenticate_incoming(
    stream: TcpStream,
    remote: SocketAddr,
    acceptor: TlsAcceptor,
    cert_sha256: [u8; 32],
    secret: &str,
    local_displays: Vec<DisplayInfo>,
) -> Result<WireChannel> {
    let tls_stream = tokio::time::timeout(Duration::from_secs(5), acceptor.accept(stream))
        .await
        .with_context(|| format!("TLS handshake timeout from {remote}"))?
        .with_context(|| format!("TLS handshake failed from {remote}"))?;

    let supports_preview = tls_stream.get_ref().1.alpn_protocol() == Some(PREVIEW_ALPN);
    #[cfg(windows)]
    let socket = std::os::windows::io::AsRawSocket::as_raw_socket(tls_stream.get_ref().0);
    let (read_half, write_half) = tokio::io::split(TlsStream::Server(tls_stream));
    let mut reader = WireReader { inner: read_half };
    let mut writer = WireWriter {
        inner: write_half,
        #[cfg(windows)]
        socket,
    };

    let hello = tokio::time::timeout(Duration::from_secs(5), reader.recv_msg())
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
                let _ = writer
                    .send_msg(&WireMessage::AuthReject {
                        reason: format!(
                            "protocol version mismatch: got {version}, expected {PROTOCOL_VERSION}"
                        ),
                    })
                    .await;
                bail!("protocol version mismatch from {remote}");
            }
            if !verify_auth_proof(secret, &cert_sha256, PeerRole::Host, &auth_proof) {
                warn!("rejected host {device_name} ({remote}): invalid PIN/secret");
                let _ = writer
                    .send_msg(&WireMessage::AuthReject {
                        reason: "invalid PIN / secret".into(),
                    })
                    .await;
                bail!("invalid PIN/secret from {remote}");
            }

            let local_name = gethostname::gethostname().to_string_lossy().into_owned();
            let resp_proof = compute_auth_proof(secret, &cert_sha256, PeerRole::Receiver);
            writer
                .send_msg(&WireMessage::Welcome {
                    version: PROTOCOL_VERSION,
                    device_name: local_name,
                    displays: local_displays,
                    auth_proof: resp_proof,
                })
                .await?;

            info!("authenticated host '{device_name}' from {remote}");
            Ok(WireChannel {
                supports_preview,
                reader,
                writer,
                peer_name: device_name,
                peer_displays: Vec::new(),
                remote_addr: remote,
            })
        }
        other => bail!("unexpected first frame from {remote}: {other:?}"),
    }
}

/// Connects from the Windows Host to a macOS Receiver over TCP + TLS 1.3 (`TCP_NODELAY`)
/// and performs mutual PIN authentication.
pub async fn connect_to_receiver(addr: SocketAddr, secret: &str) -> Result<WireChannel> {
    connect_inner(&[addr], secret, false).await
}

/// Only retry TCP establishment, never bypass a TLS or pairing rejection.
/// Multiple addresses may belong to the same advertised Mac (e.g. Wi-Fi and Ethernet).
pub async fn connect_to_addresses(addresses: &[SocketAddr], secret: &str) -> Result<WireChannel> {
    connect_inner(addresses, secret, true).await
}

async fn connect_inner(
    addresses: &[SocketAddr],
    secret: &str,
    preview: bool,
) -> Result<WireChannel> {
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addresses))
        .await
        .with_context(|| format!("timed out connecting TCP to {addresses:?}"))?
        .with_context(|| format!("TCP connect to {addresses:?} failed"))?;
    let addr = tcp.peer_addr()?;
    configure_tcp_stream(&tcp);

    let provider = ring_provider();
    let observed_sha256 = Arc::new(Mutex::new(None));
    let verifier = Arc::new(CaptureCertVerifier {
        provider: provider.clone(),
        observed_sha256: observed_sha256.clone(),
    });

    let mut tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("TLS protocol versions failed")?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();

    if preview {
        tls_cfg.alpn_protocols = vec![PREVIEW_ALPN.to_vec()];
    }
    let connector = TlsConnector::from(Arc::new(tls_cfg));
    let server_name = ServerName::try_from("mylink.local").expect("valid DNS name");
    let tls_stream =
        tokio::time::timeout(Duration::from_secs(5), connector.connect(server_name, tcp))
            .await
            .with_context(|| format!("TLS handshake timeout with {addr}"))?
            .with_context(|| format!("TLS handshake failed with {addr}"))?;

    let cert_sha256 = observed_sha256
        .lock()
        .ok()
        .and_then(|g| *g)
        .context("missing peer TLS certificate fingerprint")?;

    let supports_preview = tls_stream.get_ref().1.alpn_protocol() == Some(PREVIEW_ALPN);
    #[cfg(windows)]
    let socket = std::os::windows::io::AsRawSocket::as_raw_socket(tls_stream.get_ref().0);
    let (read_half, write_half) = tokio::io::split(TlsStream::Client(tls_stream));
    let mut reader = WireReader { inner: read_half };
    let mut writer = WireWriter {
        inner: write_half,
        #[cfg(windows)]
        socket,
    };

    let local_name = gethostname::gethostname().to_string_lossy().into_owned();
    let proof = compute_auth_proof(secret, &cert_sha256, PeerRole::Host);
    writer
        .send_msg(&WireMessage::Hello {
            version: PROTOCOL_VERSION,
            device_name: local_name,
            role: PeerRole::Host,
            auth_proof: proof,
        })
        .await?;

    let reply = tokio::time::timeout(Duration::from_secs(5), reader.recv_msg())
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
                "connected & authenticated (TCP+TLS1.3) to receiver '{device_name}' ({addr}), {} display(s)",
                displays.len()
            );
            Ok(WireChannel {
                supports_preview,
                reader,
                writer,
                peer_name: device_name,
                peer_displays: displays,
                remote_addr: addr,
            })
        }
        WireMessage::AuthReject { reason } => bail!("receiver rejected connection: {reason}"),
        other => bail!("unexpected response from receiver: {other:?}"),
    }
}

/// Advertises the macOS Receiver via mDNS (`_mylink._tcp.local.`).
pub struct MdnsAdvertiser {
    daemon: ServiceDaemon,
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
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
            &[("role", "receiver"), ("v", "1"), ("transport", "tcp-tls")][..],
        )?
        .enable_addr_auto();
        daemon.register(info)?;
        info!("mDNS advertising {instance} on TCP port {port}");
        Ok(Self { daemon })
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
            match rx.recv_timeout(rem) {
                Ok(ServiceEvent::ServiceResolved(info)) => {
                    let mut addresses: Vec<_> = info.get_addresses().iter()
                        .filter(|ip| matches!(ip, IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() && !v4.is_multicast()))
                        .map(|ip| SocketAddr::new(*ip, info.get_port()))
                        .collect();
                    addresses.sort_by_key(|addr| (!matches!(addr.ip(), IpAddr::V4(ip) if ip.is_private()), *addr));
                    if let Some(&addr) = addresses.first() {
                        let name = info.get_fullname().to_string();
                        debug!("mDNS resolved receiver {name} at {addr}");
                        let _ = daemon.shutdown();
                        return Ok(DiscoveredPeer { name, addr, addresses });
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let _ = daemon.shutdown();
        bail!(
            "no MyLink receiver discovered via mDNS within {timeout:?}; pass --peer <MAC_IP:PORT>"
        )
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use mylink_core::{KeyCode, Rect};

    #[tokio::test]
    async fn discovery_tries_another_address_after_tcp_refusal() {
        let listener = ReceiverListener::bind(0).unwrap();
        let addr: SocketAddr = ([127, 0, 0, 1], listener.local_addr().unwrap().port()).into();
        let unused = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let server =
            tokio::spawn(async move { listener.accept_host("482910", vec![]).await.unwrap() });
        let channel = connect_to_addresses(&[unused, addr], "482910")
            .await
            .unwrap();
        assert_eq!(channel.remote_addr, addr);
        assert!(channel.supports_preview);
        assert!(server.await.unwrap().supports_preview);
    }

    #[tokio::test]
    async fn tcp_tls_mutual_auth_and_input_roundtrip() {
        let listener = ReceiverListener::bind(0).unwrap();
        let addr: SocketAddr = ([127, 0, 0, 1], listener.local_addr().unwrap().port()).into();
        let displays = vec![DisplayInfo {
            id: "mac-main".into(),
            name: "MacBook Pro".into(),
            bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
            scale_factor: 2.0,
            is_primary: true,
        }];

        let server = tokio::spawn({
            let displays = displays.clone();
            async move {
                let mut ch = listener.accept_host("482910", displays).await.unwrap();
                let m1 = ch.recv_msg().await.unwrap();
                let m2 = ch.recv_msg().await.unwrap();
                let m3 = ch.recv_msg().await.unwrap();
                (m1, m2, m3)
            }
        });

        // Wrong PIN must be rejected.
        let bad = connect_to_receiver(addr, "000000").await;
        assert!(bad.is_err(), "wrong PIN should be rejected");

        // Correct PIN authenticates and receives macOS display list.
        let mut client = connect_to_receiver(addr, "482910").await.unwrap();
        assert!(!client.supports_preview);
        assert_eq!(client.peer_displays, displays);

        let enter = WireMessage::FocusEnter {
            epoch: 1,
            x: 10.0,
            y: 491.0,
        };
        let mv = WireMessage::PointerMove {
            epoch: 1,
            x: 256.5,
            y: 300.25,
            dx: 3.5,
            dy: -1.5,
        };
        let key = WireMessage::Key {
            epoch: 1,
            code: KeyCode::LEFT_GUI,
            pressed: true,
        };
        client.send_msg(&enter).await.unwrap();
        client.send_msg(&mv).await.unwrap();
        client.send_msg(&key).await.unwrap();

        let (r1, r2, r3) = server.await.unwrap();
        assert_eq!(r1, enter);
        assert_eq!(r2, mv);
        assert_eq!(r3, key);
    }

    #[tokio::test]
    async fn full_duplex_high_rate_moves_and_heartbeats() {
        let listener = ReceiverListener::bind(0).unwrap();
        let addr: SocketAddr = ([127, 0, 0, 1], listener.local_addr().unwrap().port()).into();

        let server = tokio::spawn(async move {
            let ch = listener.accept_host("999888", vec![]).await.unwrap();
            let (mut reader, mut writer) = ch.split();
            let mut moves = 0usize;
            let mut pings = 0usize;
            while let Ok(msg) = reader.recv_msg().await {
                match msg {
                    WireMessage::Ping { seq } => {
                        pings += 1;
                        writer.send_msg(&WireMessage::Pong { seq }).await.unwrap();
                        if pings == 100 && moves == 500 {
                            break;
                        }
                    }
                    WireMessage::PointerMove { .. } => {
                        moves += 1;
                        if pings == 100 && moves == 500 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            (moves, pings)
        });

        let ch = connect_to_receiver(addr, "999888").await.unwrap();
        let (mut reader, mut writer) = ch.split();
        let reader_task = tokio::spawn(async move {
            for expected in 1..=100u64 {
                let msg = reader.recv_msg().await.unwrap();
                assert_eq!(msg, WireMessage::Pong { seq: expected });
            }
        });

        for i in 1..=500u64 {
            writer
                .send_msg(&WireMessage::PointerMove {
                    epoch: 1,
                    x: i as f64,
                    y: i as f64,
                    dx: 1.0,
                    dy: 1.0,
                })
                .await
                .unwrap();
            if i % 5 == 0 {
                writer
                    .send_msg(&WireMessage::Ping { seq: i / 5 })
                    .await
                    .unwrap();
            }
        }
        reader_task.await.unwrap();
        assert_eq!(server.await.unwrap(), (500, 100));
    }
}
