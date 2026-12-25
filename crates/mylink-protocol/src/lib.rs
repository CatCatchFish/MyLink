//! Compact binary wire protocol for MyLink (length-prefixed `postcard` frames).

use hmac::{Hmac, Mac};
use mylink_core::{DisplayInfo, KeyCode, MouseButton, PeerRole};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Wire protocol version.
pub const PROTOCOL_VERSION: u16 = 1;

/// Maximum payload size for a single control/input frame (64 KiB).
pub const MAX_FRAME_LEN: usize = 64 * 1024;

/// Fixed-size zero-allocation QUIC unreliable datagram for ultra-low-latency pointer moves.
/// Wire layout (32 bytes, little-endian):
/// `[epoch: u64][seq: u64][x: f32][y: f32][dx: f32][dy: f32]`
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerDatagram {
    pub epoch: u64,
    pub seq: u64,
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
}

impl PointerDatagram {
    pub const SIZE: usize = 32;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        buf[0..8].copy_from_slice(&self.epoch.to_le_bytes());
        buf[8..16].copy_from_slice(&self.seq.to_le_bytes());
        buf[16..20].copy_from_slice(&self.x.to_le_bytes());
        buf[20..24].copy_from_slice(&self.y.to_le_bytes());
        buf[24..28].copy_from_slice(&self.dx.to_le_bytes());
        buf[28..32].copy_from_slice(&self.dy.to_le_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self {
            epoch: u64::from_le_bytes(bytes[0..8].try_into().ok()?),
            seq: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            x: f32::from_le_bytes(bytes[16..20].try_into().ok()?),
            y: f32::from_le_bytes(bytes[20..24].try_into().ok()?),
            dx: f32::from_le_bytes(bytes[24..28].try_into().ok()?),
            dy: f32::from_le_bytes(bytes[28..32].try_into().ok()?),
        })
    }
}

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("frame length {0} exceeds maximum {MAX_FRAME_LEN}")]
    FrameTooLarge(usize),
    #[error("serialization failed: {0}")]
    Codec(#[from] postcard::Error),
    #[error("unexpected EOF while reading frame")]
    UnexpectedEof,
}

/// All messages exchanged over the encrypted QUIC reliable stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WireMessage {
    /// Sent by Windows Host immediately after QUIC stream opens.
    Hello {
        version: u16,
        device_name: String,
        role: PeerRole,
        /// Channel-bound HMAC proof of shared PIN/secret + server TLS cert fingerprint.
        auth_proof: [u8; 32],
    },
    /// Sent by macOS Receiver after validating `Hello`.
    Welcome {
        version: u16,
        device_name: String,
        displays: Vec<DisplayInfo>,
        /// Mutual authentication proof from Receiver.
        auth_proof: [u8; 32],
    },
    /// Sent by Receiver if authentication or protocol version fails.
    AuthReject { reason: String },
    /// Sent by Receiver whenever macOS display layout changes.
    DisplayUpdate { displays: Vec<DisplayInfo> },
    /// Host hands control over to Receiver at absolute logical coordinate `(x, y)`.
    FocusEnter { epoch: u64, x: f64, y: f64 },
    /// Host reclaims control; Receiver releases all remotely held keys and buttons.
    FocusLeave { epoch: u64 },
    /// Absolute pointer move on Receiver with original relative delta.
    PointerMove {
        epoch: u64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    /// Mouse button press/release on Receiver.
    Button {
        epoch: u64,
        button: MouseButton,
        pressed: bool,
    },
    /// Normalized scroll wheel event (`dy > 0` up, `dx > 0` left, in wheel notches).
    Scroll { epoch: u64, dx: f64, dy: f64 },
    /// Keyboard press/release (USB HID Usage key code, already mapped for macOS).
    Key {
        epoch: u64,
        code: KeyCode,
        pressed: bool,
    },
    /// Liveness heartbeat request.
    Ping { seq: u64 },
    /// Liveness heartbeat response.
    Pong { seq: u64 },
}

/// Derives a channel-bound mutual-authentication proof tying the shared secret/PIN
/// to the QUIC server certificate SHA-256 fingerprint and sender role.
pub fn compute_auth_proof(secret: &str, cert_sha256: &[u8; 32], role: PeerRole) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(b"mylink-v1-auth:");
    match role {
        PeerRole::Host => mac.update(b"host:"),
        PeerRole::Receiver => mac.update(b"receiver:"),
    }
    mac.update(cert_sha256);
    mac.finalize().into_bytes().into()
}

/// Constant-time verification of an authentication proof.
pub fn verify_auth_proof(
    secret: &str,
    cert_sha256: &[u8; 32],
    role: PeerRole,
    proof: &[u8; 32],
) -> bool {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(b"mylink-v1-auth:");
    match role {
        PeerRole::Host => mac.update(b"host:"),
        PeerRole::Receiver => mac.update(b"receiver:"),
    }
    mac.update(cert_sha256);
    mac.verify_slice(proof).is_ok()
}

/// Encodes a `WireMessage` into a length-prefixed byte vector (`[u32 BE len][payload]`).
pub fn encode_frame(msg: &WireMessage) -> Result<Vec<u8>, ProtocolError> {
    let payload = postcard::to_allocvec(msg)?;
    if payload.len() > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge(payload.len()));
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decodes a `WireMessage` from its raw payload bytes (after the 4-byte length prefix).
pub fn decode_payload(payload: &[u8]) -> Result<WireMessage, ProtocolError> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge(payload.len()));
    }
    Ok(postcard::from_bytes(payload)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_wire_messages() {
        let cert = [0xAB; 32];
        let proof = compute_auth_proof("123456", &cert, PeerRole::Host);
        assert!(verify_auth_proof("123456", &cert, PeerRole::Host, &proof));
        assert!(!verify_auth_proof("654321", &cert, PeerRole::Host, &proof));
        assert!(!verify_auth_proof("123456", &cert, PeerRole::Receiver, &proof));

        let msg = WireMessage::PointerMove {
            epoch: 7,
            x: 512.5,
            y: 300.25,
            dx: 4.0,
            dy: -2.0,
        };
        let frame = encode_frame(&msg).unwrap();
        let len = u32::from_be_bytes(frame[0..4].try_into().unwrap()) as usize;
        assert_eq!(len, frame.len() - 4);
        let decoded = decode_payload(&frame[4..]).unwrap();
        assert_eq!(decoded, msg);
    }
}
