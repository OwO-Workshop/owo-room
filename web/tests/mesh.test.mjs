import test from 'node:test';
import assert from 'node:assert/strict';
import { isPolitePeer, MeshManager } from '../call/mesh.js';

class FakeRTCPeerConnection {
  constructor(config) {
    this.config = config;
    this.signalingState = 'stable';
    this.iceConnectionState = 'new';
    this.connectionState = 'new';
    this.localDescription = null;
    this.remoteDescription = null;
    this.senders = [];
    this.addedCandidates = [];
    this.restartedIce = 0;
    this.closed = false;
  }

  addTrack(track, stream) {
    const sender = {
      track,
      stream,
      async replaceTrack(next) {
        this.track = next;
      },
    };
    this.senders.push(sender);
    return sender;
  }

  getSenders() {
    return this.senders;
  }

  async createOffer() {
    return { type: 'offer', sdp: 'v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 102\r\na=rtpmap:96 VP8/90000\r\na=rtpmap:102 H264/90000\r\n' };
  }

  async createAnswer() {
    return { type: 'answer', sdp: 'v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 102\r\na=rtpmap:96 VP8/90000\r\na=rtpmap:102 H264/90000\r\n' };
  }

  async setLocalDescription(desc) {
    if (desc.type === 'rollback') {
      this.signalingState = 'stable';
      return;
    }
    this.localDescription = desc;
    this.signalingState = desc.type === 'offer' ? 'have-local-offer' : 'stable';
  }

  async setRemoteDescription(desc) {
    this.remoteDescription = desc;
    this.signalingState = desc.type === 'offer' ? 'have-remote-offer' : 'stable';
  }

  async addIceCandidate(cand) {
    this.addedCandidates.push(cand);
  }

  restartIce() {
    this.restartedIce += 1;
  }

  close() {
    this.closed = true;
    this.signalingState = 'closed';
  }
}

test('isPolitePeer is deterministic and antisymmetric for distinct peer IDs', () => {
  assert.equal(isPolitePeer('peer-a', 'peer-b'), true);
  assert.equal(isPolitePeer('peer-b', 'peer-a'), false);
  assert.notEqual(isPolitePeer('p1', 'p2'), isPolitePeer('p2', 'p1'));
});

test('MeshManager handles glare: impolite ignores colliding offer, polite rolls back and answers', async () => {
  const sentImpolite = [];
  const impolite = new MeshManager({
    localPeerId: 'peer-z',
    iceServers: [{ urls: ['stun:stun.example:3478'] }],
    sendSignal: (msg) => sentImpolite.push(msg),
    createPeerConnection: (cfg) => new FakeRTCPeerConnection(cfg),
  });

  const entryZ = impolite.ensurePeer('peer-a');
  entryZ.makingOffer = true; // Simulate simultaneous local offer
  await impolite.handleOffer('peer-a', 'v=0\r\nremote-offer');
  assert.equal(entryZ.ignoreOffer, true);
  assert.equal(sentImpolite.length, 0);

  const sentPolite = [];
  const polite = new MeshManager({
    localPeerId: 'peer-a',
    iceServers: [{ urls: ['stun:stun.example:3478'] }],
    sendSignal: (msg) => sentPolite.push(msg),
    createPeerConnection: (cfg) => new FakeRTCPeerConnection(cfg),
  });

  const entryA = polite.ensurePeer('peer-z');
  entryA.pc.signalingState = 'have-local-offer';
  await polite.handleOffer('peer-z', 'v=0\r\nremote-offer');
  assert.equal(entryA.ignoreOffer, false);
  assert.equal(sentPolite.length, 1);
  assert.equal(sentPolite[0].type, 'signal_answer');
  assert.equal(sentPolite[0].to, 'peer-z');
  assert.ok(sentPolite[0].sdp.includes('m=video 9 UDP/TLS/RTP/SAVPF 102 96'));
});

test('MeshManager reports ICE reconnecting/failed, triggers restartIce, and cleans up on leave', () => {
  const iceEvents = [];
  const removed = [];
  const mgr = new MeshManager({
    localPeerId: 'peer-a',
    iceServers: [],
    sendSignal: () => {},
    createPeerConnection: (cfg) => new FakeRTCPeerConnection(cfg),
    onPeerIceState: (peerId, state) => iceEvents.push([peerId, state]),
    onPeerRemoved: (peerId) => removed.push(peerId),
  });

  const entry = mgr.ensurePeer('peer-b');
  entry.pc.iceConnectionState = 'disconnected';
  entry.pc.oniceconnectionstatechange();
  entry.pc.iceConnectionState = 'failed';
  entry.pc.oniceconnectionstatechange();
  entry.pc.iceConnectionState = 'connected';
  entry.pc.oniceconnectionstatechange();

  assert.deepEqual(iceEvents, [
    ['peer-b', 'reconnecting'],
    ['peer-b', 'failed'],
    ['peer-b', 'connected'],
  ]);
  assert.equal(entry.pc.restartedIce, 2);

  // DTLS failure (connectionState === 'failed' while iceConnectionState stays 'connected')
  entry.pc.connectionState = 'failed';
  entry.pc.onconnectionstatechange();
  assert.equal(iceEvents[iceEvents.length - 1][1], 'failed');

  mgr.removePeer('peer-b');
  assert.equal(entry.pc.closed, true);
  assert.deepEqual(removed, ['peer-b']);
  assert.equal(mgr.peerIds().length, 0);
});

test('MeshManager queues early ICE candidates until remoteDescription is set', async () => {
  const mgr = new MeshManager({
    localPeerId: 'peer-a',
    iceServers: [],
    sendSignal: () => {},
    createPeerConnection: (cfg) => new FakeRTCPeerConnection(cfg),
  });
  const entry = mgr.ensurePeer('peer-b');
  await mgr.handleIceCandidate('peer-b', { candidate: 'candidate:1', sdp_mid: '0', sdp_m_line_index: 0 });
  assert.equal(entry.pc.addedCandidates.length, 0);

  await mgr.handleOffer('peer-b', 'v=0\r\nremote-offer');
  assert.equal(entry.pc.addedCandidates.length, 1);
  assert.equal(entry.pc.addedCandidates[0].candidate, 'candidate:1');
});
