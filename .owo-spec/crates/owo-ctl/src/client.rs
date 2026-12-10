//! Synchronous bidirectional `owo-ctl` SemVer 2.0.0 client primitives.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::MAX_FRAME_BYTES;
use crate::codec::{read_frame, write_frame};
use crate::error::CtlError;
use crate::model::{Envelope, HelloParams, HelloResult};
use crate::peer::{PeerAuthPolicy, VerifiedPeer};
use crate::transport::{connect_verified, connect_verified_with_policy};
use crate::version::UnsupportedVersionData;

/// Bidirectional `owo-ctl` client using odd request IDs (`1, 3, 5, ...`).
pub struct CtlClient<S> {
    stream: S,
    peer: VerifiedPeer,
    next_id: u64,
    max_frame_bytes: usize,
    handshaken: bool,
}

impl CtlClient<UnixStream> {
    /// Connects to a verified `0600` `AF_UNIX` socket with default fail-closed peer auth.
    pub fn connect(path: &Path, timeout: Duration) -> Result<Self, CtlError> {
        let (stream, peer) = connect_verified(path, timeout)?;
        Ok(Self::from_stream(stream, peer))
    }

    /// Connects to a verified `0600` `AF_UNIX` socket with an explicit [`PeerAuthPolicy`].
    pub fn connect_with_policy(
        path: &Path,
        timeout: Duration,
        policy: &PeerAuthPolicy,
    ) -> Result<Self, CtlError> {
        let (stream, peer) = connect_verified_with_policy(path, timeout, policy)?;
        Ok(Self::from_stream(stream, peer))
    }
}

impl<S: Read + Write> CtlClient<S> {
    /// Wraps an already-verified transport stream.
    #[must_use]
    pub fn from_stream(stream: S, peer: VerifiedPeer) -> Self {
        Self {
            stream,
            peer,
            next_id: 1,
            max_frame_bytes: MAX_FRAME_BYTES,
            handshaken: false,
        }
    }

    /// Returns the kernel-verified peer credentials of the remote daemon.
    #[must_use]
    pub fn peer(&self) -> &VerifiedPeer {
        &self.peer
    }

    /// Returns the negotiated maximum frame size in bytes.
    #[must_use]
    pub const fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    /// Returns whether the mandatory `hello` handshake has completed.
    #[must_use]
    pub const fn is_handshaken(&self) -> bool {
        self.handshaken
    }

    /// Consumes the client and returns the underlying stream (e.g. for `SplitStream::split`).
    #[must_use]
    pub fn into_inner(self) -> S {
        self.stream
    }

    /// Allocates the next odd client request ID (`1, 3, 5, ...`).
    pub fn next_request_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(2);
        id
    }

    /// Executes the mandatory frame #1 `hello` handshake and applies negotiated limits.
    pub fn handshake(&mut self, hello: &HelloParams) -> Result<HelloResult, CtlError> {
        hello.validate()?;
        let params_val = serde_json::to_value(hello)
            .map_err(|err| CtlError::InvalidFrame(format!("serialize hello: {err}")))?;
        let Value::Object(params) = params_val else {
            return Err(CtlError::InvalidFrame(
                "hello params did not serialize to object".into(),
            ));
        };
        let result_map = self.call_raw("hello", params)?;
        let res: HelloResult = serde_json::from_value(Value::Object(result_map))
            .map_err(|err| CtlError::InvalidFrame(format!("invalid hello result: {err}")))?;
        res.validate()?;
        if res.negotiated_protocol_version.major != hello.protocol_version.major
            || res.negotiated_protocol_version < hello.min_protocol_version
            || res.negotiated_protocol_version > hello.protocol_version
        {
            return Err(CtlError::UnsupportedVersion(UnsupportedVersionData::new(
                res.server_protocol_version.to_string(),
                res.server_min_protocol_version.to_string(),
                hello.protocol_version.to_string(),
            )));
        }
        self.max_frame_bytes = (res.max_frame_bytes as usize).min(MAX_FRAME_BYTES);
        self.handshaken = true;
        Ok(res)
    }

    /// Sends a raw `req` envelope and returns its allocated odd `id`.
    pub fn send_request(
        &mut self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<u64, CtlError> {
        let id = self.next_request_id();
        let env = Envelope::Req {
            id,
            method: method.to_owned(),
            params,
        };
        write_frame(&mut self.stream, &env, self.max_frame_bytes)?;
        Ok(id)
    }

    /// Sends a one-way `notify` envelope.
    pub fn send_notify(
        &mut self,
        method: &str,
        seq: Option<u64>,
        ts_ms: Option<u64>,
        params: Map<String, Value>,
    ) -> Result<(), CtlError> {
        let env = Envelope::Notify {
            method: method.to_owned(),
            seq,
            ts_ms,
            params,
        };
        write_frame(&mut self.stream, &env, self.max_frame_bytes)
    }

    /// Sends a `ping` frame.
    pub fn send_ping(&mut self, ts_ms: u64) -> Result<(), CtlError> {
        write_frame(&mut self.stream, &Envelope::Ping { ts_ms }, self.max_frame_bytes)
    }

    /// Sends a `pong` frame echoing `ts_ms`.
    pub fn send_pong(&mut self, ts_ms: u64) -> Result<(), CtlError> {
        write_frame(&mut self.stream, &Envelope::Pong { ts_ms }, self.max_frame_bytes)
    }

    /// Reads and decodes the next [`Envelope`] from the stream.
    pub fn recv_envelope(&mut self) -> Result<Envelope, CtlError> {
        read_frame(&mut self.stream, self.max_frame_bytes)
    }

    /// Performs a synchronous request-response call after `hello` has completed.
    pub fn call(
        &mut self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Map<String, Value>, CtlError> {
        if !self.handshaken {
            return Err(CtlError::HandshakeRequired);
        }
        self.call_raw(method, params)
    }

    fn call_raw(
        &mut self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Map<String, Value>, CtlError> {
        let id = self.send_request(method, params)?;
        match self.recv_envelope()? {
            Envelope::ResOk { id: res_id, result } if res_id == id => Ok(result),
            Envelope::ResErr { id: res_id, error } if res_id == id => Err(CtlError::Remote(error)),
            other => Err(CtlError::InvalidFrame(format!(
                "unexpected envelope while awaiting response for id {id}: {other:?}"
            ))),
        }
    }
}
