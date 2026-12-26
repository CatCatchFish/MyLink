//! Compact binary wire protocol for MyLink (length-prefixed `postcard` frames).

use hmac::{Hmac, Mac};
use mylink_core::{DisplayInfo, KeyCode, MouseButton, PeerRole};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Compressed preview limit, before decoding.
pub const MAX_WALLPAPER_BYTES: usize = 64 * 1024;
/// Wire protocol version.
pub const PROTOCOL_VERSION: u16 = 1;

/// Maximum payload size for a single control/input/clipboard frame (4 MiB).
pub const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Maximum UTF-8 byte length for a synchronized clipboard text payload (2 MiB).
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum compressed PNG byte length for a synchronized clipboard image (16 MiB).
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Chunk size for streaming clipboard images without blocking input/heartbeats.
pub const CLIPBOARD_CHUNK_BYTES: usize = 128 * 1024;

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

/// All messages exchanged over the encrypted TLS stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WireMessage {
    /// Sent by Windows Host immediately after TLS stream opens.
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
    /// Bidirectional UTF-8 clipboard text synchronization.
    ClipboardText { text: String },
    /// Optional, one per authenticated desktop session negotiated via ALPN.
    WallpaperPreview { jpeg: Vec<u8> },
    /// Starts a chunked PNG clipboard image transfer.
    ClipboardImageStart {
        transfer_id: u64,
        total_bytes: u32,
        sha256: [u8; 32],
    },
    /// Streams a chunk (<= `CLIPBOARD_CHUNK_BYTES`) of an active clipboard image transfer.
    ClipboardChunk {
        transfer_id: u64,
        data: Vec<u8>,
    },
    /// Commits an active chunked clipboard image transfer after SHA-256 verification.
    ClipboardFinish { transfer_id: u64 },
}

/// Derives a channel-bound mutual-authentication proof tying the shared secret/PIN
/// to the TLS server certificate SHA-256 fingerprint and sender role.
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

/// Small input frames fit on the stack. Larger display lists use encode_frame.
pub fn encode_small_frame<'a>(msg: &WireMessage, buf: &'a mut [u8; 128]) -> Option<&'a [u8]> {
    let len = postcard::to_slice(msg, &mut buf[4..]).ok()?.len();
    buf[..4].copy_from_slice(&(len as u32).to_be_bytes());
    Some(&buf[..4 + len])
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
        assert!(!verify_auth_proof(
            "123456",
            &cert,
            PeerRole::Receiver,
            &proof
        ));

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
