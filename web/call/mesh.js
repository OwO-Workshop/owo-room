// 2-5 peer full-mesh WebRTC manager implementing W3C Perfect Negotiation,
// H.264 SDP preference, ICE candidate queueing, ICE restart, and per-peer ICE state reporting.

import { preferH264 } from './sdp.js';

export function isPolitePeer(localPeerId, remotePeerId) {
  return String(localPeerId) < String(remotePeerId);
}

export class MeshManager {
  constructor(options) {
    this.localPeerId = options.localPeerId;
    this.iceServers = Array.isArray(options.iceServers) ? options.iceServers : [];
    this.sendSignal = options.sendSignal;
    this.createPeerConnection =
      options.createPeerConnection || ((cfg) => new RTCPeerConnection(cfg));
    this.onRemoteStream = options.onRemoteStream || (() => {});
    this.onPeerIceState = options.onPeerIceState || (() => {});
    this.onPeerRemoved = options.onPeerRemoved || (() => {});
    this.transformSdp = options.transformSdp || preferH264;
    this.localStream = options.localStream || null;
    this.peers = new Map();
  }

  peerIds() {
    return Array.from(this.peers.keys());
  }

  ensurePeer(remotePeerId) {
    if (this.peers.has(remotePeerId)) {
      return this.peers.get(remotePeerId);
    }

    const pc = this.createPeerConnection({ iceServers: this.iceServers });
    const entry = {
      peerId: remotePeerId,
      pc,
      polite: isPolitePeer(this.localPeerId, remotePeerId),
      makingOffer: false,
      ignoreOffer: false,
      isSettingRemoteAnswerPending: false,
      negotiationGen: 0,
      pendingCandidates: [],
      iceRestartedOnDisconnected: false,
      iceRestartedOnFailed: false,
      iceState: 'new',
      remoteStream: null,
    };

    pc.onicecandidate = (event) => {
      if (!event || !event.candidate) {
        return;
      }
      const msg = {
        type: 'signal_ice',
        to: remotePeerId,
        candidate: event.candidate.candidate,
      };
      if (event.candidate.sdpMid !== null && event.candidate.sdpMid !== undefined) {
        msg.sdp_mid = event.candidate.sdpMid;
      }
      if (
        event.candidate.sdpMLineIndex !== null &&
        event.candidate.sdpMLineIndex !== undefined
      ) {
        msg.sdp_m_line_index = event.candidate.sdpMLineIndex;
      }
      this.sendSignal(msg);
    };

    pc.onnegotiationneeded = async () => {
      const gen = entry.negotiationGen;
      try {
        entry.makingOffer = true;
        const offer = await pc.createOffer();
        // Guard against a remote offer completing while createOffer() was in flight.
        if (entry.negotiationGen !== gen || pc.signalingState !== 'stable') {
          return;
        }
        const tuned = { type: offer.type, sdp: this.transformSdp(offer.sdp) };
        await pc.setLocalDescription(tuned);
        if (pc.localDescription && pc.localDescription.sdp) {
          this.sendSignal({
            type: 'signal_offer',
            to: remotePeerId,
            sdp: pc.localDescription.sdp,
          });
        }
      } catch (_err) {
        // Renegotiation errors surface through ICE/connection state transitions.
      } finally {
        entry.makingOffer = false;
      }
    };

    pc.ontrack = (event) => {
      const stream = (event && event.streams && event.streams[0]) || null;
      if (stream) {
        entry.remoteStream = stream;
        this.onRemoteStream(remotePeerId, stream);
      } else if (event && event.track && typeof MediaStream !== 'undefined') {
        if (!entry.remoteStream) {
          entry.remoteStream = new MediaStream();
        }
        entry.remoteStream.addTrack(event.track);
        this.onRemoteStream(remotePeerId, entry.remoteStream);
      }
    };

    const handleConnectionStateChange = () => {
      const iceState = pc.iceConnectionState || 'new';
      const connState = pc.connectionState || 'new';
      let nextState = entry.iceState;

      if (connState === 'failed' || iceState === 'failed') {
        nextState = 'failed';
        if (!entry.iceRestartedOnFailed && typeof pc.restartIce === 'function') {
          entry.iceRestartedOnFailed = true;
          pc.restartIce();
        }
      } else if (iceState === 'disconnected' || connState === 'disconnected') {
        nextState = 'reconnecting';
        if (!entry.iceRestartedOnDisconnected && typeof pc.restartIce === 'function') {
          entry.iceRestartedOnDisconnected = true;
          pc.restartIce();
        }
      } else if (iceState === 'connected' || iceState === 'completed') {
        entry.iceRestartedOnDisconnected = false;
        entry.iceRestartedOnFailed = false;
        nextState = 'connected';
      }

      if (nextState !== entry.iceState) {
        entry.iceState = nextState;
        this.onPeerIceState(remotePeerId, nextState);
      }
    };

    pc.oniceconnectionstatechange = handleConnectionStateChange;
    pc.onconnectionstatechange = handleConnectionStateChange;

    if (this.localStream) {
      attachLocalTracks(pc, this.localStream);
    }

    this.peers.set(remotePeerId, entry);
    return entry;
  }

  async handleOffer(fromPeerId, sdp) {
    const entry = this.ensurePeer(fromPeerId);
    const { pc } = entry;
    const readyForOffer =
      !entry.makingOffer &&
      (pc.signalingState === 'stable' || entry.isSettingRemoteAnswerPending);
    const offerCollision = !readyForOffer;

    entry.ignoreOffer = !entry.polite && offerCollision;
    if (entry.ignoreOffer) {
      return;
    }

    entry.negotiationGen += 1;
    if (offerCollision && pc.signalingState !== 'stable') {
      await pc.setLocalDescription({ type: 'rollback' });
    }

    await pc.setRemoteDescription({ type: 'offer', sdp });
    await flushPendingCandidates(entry);

    const answer = await pc.createAnswer();
    const tuned = { type: answer.type, sdp: this.transformSdp(answer.sdp) };
    await pc.setLocalDescription(tuned);
    if (pc.localDescription && pc.localDescription.sdp) {
      this.sendSignal({
        type: 'signal_answer',
        to: fromPeerId,
        sdp: pc.localDescription.sdp,
      });
    }
  }

  async handleAnswer(fromPeerId, sdp) {
    const entry = this.peers.get(fromPeerId);
    if (!entry) {
      return;
    }
    entry.isSettingRemoteAnswerPending = true;
    try {
      await entry.pc.setRemoteDescription({ type: 'answer', sdp });
      await flushPendingCandidates(entry);
    } finally {
      entry.isSettingRemoteAnswerPending = false;
    }
  }

  async handleIceCandidate(fromPeerId, payload) {
    const entry = this.peers.get(fromPeerId);
    if (!entry) {
      return;
    }
    const candidateInit = {
      candidate: payload.candidate,
      sdpMid: payload.sdp_mid ?? null,
      sdpMLineIndex: payload.sdp_m_line_index ?? null,
    };
    // Queue trickle ICE candidates until remoteDescription is applied.
    if (!entry.pc.remoteDescription) {
      entry.pendingCandidates.push(candidateInit);
      return;
    }
    try {
      await entry.pc.addIceCandidate(candidateInit);
    } catch (err) {
      if (!entry.ignoreOffer) {
        throw err;
      }
    }
  }

  getSenders(kind) {
    const out = [];
    for (const entry of this.peers.values()) {
      const matched = new Set();
      if (typeof entry.pc.getTransceivers === 'function') {
        for (const transceiver of entry.pc.getTransceivers()) {
          const sender = transceiver.sender;
          const trackKind =
            (sender && sender.track && sender.track.kind) ||
            (transceiver.receiver && transceiver.receiver.track && transceiver.receiver.track.kind);
          if (sender && trackKind === kind && !matched.has(sender)) {
            matched.add(sender);
            out.push(sender);
          }
        }
      }
      for (const sender of entry.pc.getSenders()) {
        if (sender.track && sender.track.kind === kind && !matched.has(sender)) {
          matched.add(sender);
          out.push(sender);
        }
      }
    }
    return out;
  }

  removePeer(remotePeerId) {
    const entry = this.peers.get(remotePeerId);
    if (!entry) {
      return;
    }
    this.peers.delete(remotePeerId);
    entry.pendingCandidates.length = 0;
    entry.pc.onicecandidate = null;
    entry.pc.onnegotiationneeded = null;
    entry.pc.ontrack = null;
    entry.pc.oniceconnectionstatechange = null;
    entry.pc.onconnectionstatechange = null;
    entry.pc.close();
    this.onPeerRemoved(remotePeerId);
  }

  closeAll() {
    for (const peerId of this.peerIds()) {
      this.removePeer(peerId);
    }
  }
}

async function flushPendingCandidates(entry) {
  while (entry.pendingCandidates.length > 0) {
    const next = entry.pendingCandidates.shift();
    try {
      await entry.pc.addIceCandidate(next);
    } catch (_err) {
      // Ignore stale candidates from rolled-back offers.
    }
  }
}

function attachLocalTracks(pc, stream) {
  const existingTracks = new Set(
    pc
      .getSenders()
      .map((s) => s.track)
      .filter(Boolean),
  );
  for (const track of stream.getTracks()) {
    if (!existingTracks.has(track)) {
      pc.addTrack(track, stream);
    }
  }
}
