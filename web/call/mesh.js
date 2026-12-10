// 2-5 peer full-mesh WebRTC manager implementing W3C Perfect Negotiation,
// H.264 SDP preference, ICE restart, and per-peer ICE state reporting.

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

  setLocalStream(stream) {
    this.localStream = stream;
    if (!stream) {
      return;
    }
    for (const entry of this.peers.values()) {
      attachLocalTracks(entry.pc, stream);
    }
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
      iceRestarted: false,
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
      try {
        entry.makingOffer = true;
        const offer = await pc.createOffer();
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

    const handleIceChange = () => {
      const raw = pc.iceConnectionState || pc.connectionState || 'new';
      if (raw === 'disconnected') {
        entry.iceState = 'reconnecting';
        this.onPeerIceState(remotePeerId, 'reconnecting');
        if (!entry.iceRestarted && typeof pc.restartIce === 'function') {
          entry.iceRestarted = true;
          pc.restartIce();
        }
      } else if (raw === 'failed') {
        entry.iceState = 'failed';
        this.onPeerIceState(remotePeerId, 'failed');
        if (!entry.iceRestarted && typeof pc.restartIce === 'function') {
          entry.iceRestarted = true;
          pc.restartIce();
        }
      } else if (raw === 'connected' || raw === 'completed') {
        entry.iceRestarted = false;
        entry.iceState = 'connected';
        this.onPeerIceState(remotePeerId, 'connected');
      }
    };

    pc.oniceconnectionstatechange = handleIceChange;
    pc.onconnectionstatechange = handleIceChange;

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

    if (offerCollision && pc.signalingState !== 'stable') {
      await pc.setLocalDescription({ type: 'rollback' });
    }

    await pc.setRemoteDescription({ type: 'offer', sdp });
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
    } finally {
      entry.isSettingRemoteAnswerPending = false;
    }
  }

  async handleIceCandidate(fromPeerId, payload) {
    const entry = this.peers.get(fromPeerId);
    if (!entry) {
      return;
    }
    try {
      await entry.pc.addIceCandidate({
        candidate: payload.candidate,
        sdpMid: payload.sdp_mid ?? null,
        sdpMLineIndex: payload.sdp_m_line_index ?? null,
      });
    } catch (err) {
      if (!entry.ignoreOffer) {
        throw err;
      }
    }
  }

  getSenders(kind) {
    const out = [];
    for (const entry of this.peers.values()) {
      for (const sender of entry.pc.getSenders()) {
        if (sender.track && sender.track.kind === kind) {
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
