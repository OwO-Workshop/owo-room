//! Sans-IO `u32 BE` length-prefixed UTF-8 JSON framing codec for `owo-ctl/v1`.

use std::io::{Read, Write};

use crate::error::CtlError;
use crate::model::Envelope;
use crate::{MAX_FRAME_BYTES, MAX_JSON_DEPTH};

/// Length of the big-endian `u32` frame header in bytes.
pub const FRAME_HEADER_LEN: usize = 4;

/// Iterative O(n) JSON nesting depth check over raw UTF-8 bytes before invoking `serde_json`.
///
/// Counts `{` and `[` outside JSON string literals (respecting `\"` and `\\` escapes) and
/// fails closed with [`CtlError::JsonDepthExceeded`] if nesting exceeds `max_depth`.
pub fn check_json_depth(raw: &[u8], max_depth: usize) -> Result<(), CtlError> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;

    for &byte in raw {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                if depth > max_depth {
                    return Err(CtlError::JsonDepthExceeded { max_depth });
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Validates a 4-byte `u32 BE` frame header length before allocating payload storage.
pub fn validate_frame_len(declared_len: u32, max_frame_bytes: usize) -> Result<usize, CtlError> {
    let len = declared_len as usize;
    if len == 0 {
        return Err(CtlError::InvalidFrame(
            "zero-length frame is forbidden".into(),
        ));
    }
    if len > max_frame_bytes {
        return Err(CtlError::FrameTooLarge {
            len,
            max: max_frame_bytes,
        });
    }
    Ok(len)
}

/// Encodes an [`Envelope`] into a compact `u32 BE` length-prefixed UTF-8 JSON frame.
pub fn encode_frame(envelope: &Envelope, max_frame_bytes: usize) -> Result<Vec<u8>, CtlError> {
    envelope.validate()?;
    let payload = serde_json::to_vec(envelope)
        .map_err(|err| CtlError::InvalidFrame(format!("failed to serialize envelope: {err}")))?;
    let cap = max_frame_bytes.min(MAX_FRAME_BYTES);
    if payload.is_empty() {
        return Err(CtlError::InvalidFrame(
            "serialized envelope cannot be empty".into(),
        ));
    }
    if payload.len() > cap {
        return Err(CtlError::FrameTooLarge {
            len: payload.len(),
            max: cap,
        });
    }
    let len_u32 = u32::try_from(payload.len()).map_err(|_| CtlError::FrameTooLarge {
        len: payload.len(),
        max: cap,
    })?;

    let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    frame.extend_from_slice(&len_u32.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a validated payload slice (without the 4-byte length prefix) into an [`Envelope`].
pub fn decode_payload(payload: &[u8]) -> Result<Envelope, CtlError> {
    if payload.is_empty() {
        return Err(CtlError::InvalidFrame(
            "zero-length payload is forbidden".into(),
        ));
    }
    if matches!(payload.last(), Some(b'\n' | b'\r')) {
        return Err(CtlError::InvalidFrame(
            "trailing CR/LF is forbidden on wire frames".into(),
        ));
    }
    let text = std::str::from_utf8(payload)
        .map_err(|err| CtlError::InvalidUtf8(format!("invalid UTF-8 payload: {err}")))?;
    check_json_depth(payload, MAX_JSON_DEPTH)?;
    serde_json::from_str::<Envelope>(text)
        .map_err(|err| CtlError::InvalidFrame(format!("malformed or invalid envelope JSON: {err}")))
}

/// Decodes a complete single `u32 BE` length-prefixed frame (rejecting truncated or trailing bytes).
pub fn decode_frame(frame_bytes: &[u8], max_frame_bytes: usize) -> Result<Envelope, CtlError> {
    if frame_bytes.len() < FRAME_HEADER_LEN {
        return Err(CtlError::InvalidFrame(format!(
            "frame shorter than 4-byte length prefix ({} B)",
            frame_bytes.len()
        )));
    }
    let header = [
        frame_bytes[0],
        frame_bytes[1],
        frame_bytes[2],
        frame_bytes[3],
    ];
    let declared_len = validate_frame_len(
        u32::from_be_bytes(header),
        max_frame_bytes.min(MAX_FRAME_BYTES),
    )?;
    let payload = &frame_bytes[FRAME_HEADER_LEN..];
    if payload.len() != declared_len {
        return Err(CtlError::InvalidFrame(format!(
            "declared length {declared_len} does not match payload length {}",
            payload.len()
        )));
    }
    decode_payload(payload)
}

/// Incremental sans-IO frame decoder for non-blocking `kqueue` / `poll(2)` loops.
///
/// Validates the 4-byte `u32 BE` header immediately before buffering a full payload,
/// failing closed on zero-length or oversized frames and poisoning the decoder on error.
#[derive(Debug)]
pub struct FrameDecoder {
    max_frame_bytes: usize,
    buf: Vec<u8>,
    poisoned: bool,
}

impl FrameDecoder {
    /// Creates a new incremental decoder capped at `max_frame_bytes.min(MAX_FRAME_BYTES)`.
    #[must_use]
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            max_frame_bytes: max_frame_bytes.min(MAX_FRAME_BYTES),
            buf: Vec::new(),
            poisoned: false,
        }
    }

    /// Updates the negotiated maximum frame size (never exceeding `MAX_FRAME_BYTES`).
    pub fn set_max_frame_bytes(&mut self, max_frame_bytes: usize) {
        self.max_frame_bytes = max_frame_bytes.min(MAX_FRAME_BYTES);
    }

    /// Returns the number of currently buffered undecoded bytes.
    #[must_use]
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    /// Appends newly read bytes into the internal buffer while enforcing the pre-allocation cap.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), CtlError> {
        if self.poisoned {
            return Err(CtlError::InvalidFrame(
                "decoder is poisoned after prior framing error".into(),
            ));
        }
        // Fail closed before buffering arbitrarily large chunks.
        let hard_cap = FRAME_HEADER_LEN
            .saturating_add(self.max_frame_bytes)
            .saturating_mul(2);
        let new_len = self.buf.len().saturating_add(chunk.len());
        if self.buf.len() < FRAME_HEADER_LEN && new_len >= FRAME_HEADER_LEN {
            let mut hdr = [0u8; FRAME_HEADER_LEN];
            let have = self.buf.len();
            hdr[..have].copy_from_slice(&self.buf);
            let need = FRAME_HEADER_LEN - have;
            hdr[have..].copy_from_slice(&chunk[..need]);
            if let Err(err) = validate_frame_len(u32::from_be_bytes(hdr), self.max_frame_bytes) {
                self.poisoned = true;
                self.buf.clear();
                return Err(err);
            }
        }
        if new_len > hard_cap {
            self.poisoned = true;
            self.buf.clear();
            return Err(CtlError::FrameTooLarge {
                len: new_len,
                max: hard_cap,
            });
        }
        self.buf.extend_from_slice(chunk);
        Ok(())
    }

    /// Attempts to decode the next complete [`Envelope`] from the buffer.
    ///
    /// Returns `Ok(None)` when more bytes are needed.
    pub fn next_frame(&mut self) -> Result<Option<Envelope>, CtlError> {
        if self.poisoned {
            return Err(CtlError::InvalidFrame(
                "decoder is poisoned after prior framing error".into(),
            ));
        }
        if self.buf.len() < FRAME_HEADER_LEN {
            return Ok(None);
        }
        let hdr = [self.buf[0], self.buf[1], self.buf[2], self.buf[3]];
        let declared_len = match validate_frame_len(u32::from_be_bytes(hdr), self.max_frame_bytes) {
            Ok(len) => len,
            Err(err) => {
                self.poisoned = true;
                self.buf.clear();
                return Err(err);
            }
        };
        let total = FRAME_HEADER_LEN.saturating_add(declared_len);
        if self.buf.len() < total {
            return Ok(None);
        }
        let res = decode_payload(&self.buf[FRAME_HEADER_LEN..total]);
        self.buf.drain(..total);
        if res.is_err() {
            self.poisoned = true;
            self.buf.clear();
        }
        res.map(Some)
    }
}

/// Synchronously reads one `owo-ctl/v1` frame from `reader`, checking the 4-byte length prefix
/// before allocating the payload buffer.
pub fn read_frame<R: Read>(reader: &mut R, max_frame_bytes: usize) -> Result<Envelope, CtlError> {
    let mut header = [0u8; FRAME_HEADER_LEN];
    read_exact_frame(reader, &mut header, "frame header")?;
    let len = validate_frame_len(
        u32::from_be_bytes(header),
        max_frame_bytes.min(MAX_FRAME_BYTES),
    )?;
    let mut payload = vec![0u8; len];
    read_exact_frame(reader, &mut payload, "frame payload")?;
    decode_payload(&payload)
}

/// Synchronously encodes and writes one `owo-ctl/v1` frame to `writer`, then flushes.
pub fn write_frame<W: Write>(
    writer: &mut W,
    envelope: &Envelope,
    max_frame_bytes: usize,
) -> Result<(), CtlError> {
    let bytes = encode_frame(envelope, max_frame_bytes)?;
    writer
        .write_all(&bytes)
        .map_err(|err| CtlError::io("write_frame", err))?;
    writer
        .flush()
        .map_err(|err| CtlError::io("flush_frame", err))?;
    Ok(())
}

fn read_exact_frame<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    what: &str,
) -> Result<(), CtlError> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(CtlError::InvalidFrame(format!(
                    "unexpected EOF while reading {what} ({filled}/{} bytes)",
                    buf.len()
                )));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(CtlError::Timeout(format!(
                    "timed out reading {what}: {err}"
                )));
            }
            Err(err) => return Err(CtlError::io(format!("read {what}"), err)),
        }
    }
    Ok(())
}
