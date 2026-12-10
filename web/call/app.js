// OwO Room Guest WebRTC Call SPA entry point.
// Strictly uses textContent + document.createElement (no HTML string sinks)
// and scrubs #k=/#h= fragment secrets immediately via history.replaceState.

import { MediaManager } from './media.js';
import { MeshManager } from './mesh.js';
import {
  SignalingClient,
  extractAndScrubFragmentToken,
} from './signaling.js';

window.owoRoomReady = true;

const dom = {
  recBanner: document.getElementById('rec-banner'),
  modeBadge: document.getElementById('room-mode-badge'),
  peerCount: document.getElementById('room-peer-count'),
  lobbyView: document.getElementById('lobby-view'),
  lobbyPreview: document.getElementById('lobby-preview'),
  lobbyPreviewFallback: document.getElementById('lobby-preview-fallback'),
  lobbySubtitle: document.getElementById('lobby-subtitle'),
  knockForm: document.getElementById('knock-form'),
  displayNameInput: document.getElementById('display-name-input'),
  lobbyAudioSelect: document.getElementById('lobby-audio-select'),
  lobbyVideoSelect: document.getElementById('lobby-video-select'),
  lobbyError: document.getElementById('lobby-error'),
  lobbyWaiting: document.getElementById('lobby-waiting-status'),
  knockSubmitBtn: document.getElementById('knock-submit-btn'),
  callView: document.getElementById('call-view'),
  peerGrid: document.getElementById('peer-grid'),
  btnToggleMic: document.getElementById('btn-toggle-mic'),
  btnToggleCam: document.getElementById('btn-toggle-cam'),
  btnToggleScreen: document.getElementById('btn-toggle-screen'),
  callAudioSelect: document.getElementById('call-audio-select'),
  callVideoSelect: document.getElementById('call-video-select'),
  btnLeaveRoom: document.getElementById('btn-leave-room'),
  statusView: document.getElementById('status-view'),
  statusTitle: document.getElementById('status-title'),
  statusDetail: document.getElementById('status-detail'),
};

const state = {
  auth: null,
  localPeerId: null,
  localDisplayName: '',
  admitted: false,
  recording: false,
  peers: new Map(), // peerId -> { displayName, role, tileEl, videoEl, iceBadgeEl }
  localTile: null,
  media: new MediaManager(),
  signaling: null,
  mesh: null,
};

function showView(name) {
  dom.lobbyView.classList.toggle('is-hidden', name !== 'lobby');
  dom.callView.classList.toggle('is-hidden', name !== 'call');
  dom.statusView.classList.toggle('is-hidden', name !== 'status');
}

function showTerminalStatus(info) {
  state.admitted = false;
  if (state.mesh) {
    state.mesh.closeAll();
    state.mesh = null;
  }
  state.media.stopAll();
  dom.statusView.dataset.statusCode = info.state || 'disconnected';
  dom.statusTitle.textContent = info.title || 'Disconnected';
  dom.statusDetail.textContent = info.detail || '';
  showView('status');
}

function setRecordingState(active) {
  state.recording = Boolean(active);
  dom.recBanner.dataset.recording = state.recording ? 'true' : 'false';
  dom.recBanner.classList.toggle('is-hidden', !state.recording);
}

function updatePeerCount() {
  const total = (state.localTile ? 1 : 0) + state.peers.size;
  const clamped = Math.max(1, Math.min(5, total));
  dom.peerGrid.dataset.peerCount = String(clamped);
  dom.peerGrid.dataset.screenShare = state.media.isScreenSharing ? 'true' : 'false';
  dom.peerCount.textContent = `${total} / 5 peers`;
}

function createPeerTile({ peerId, displayName, isLocal }) {
  const tile = document.createElement('article');
  tile.className = isLocal ? 'peer-tile peer-tile--local' : 'peer-tile';
  tile.dataset.peerId = peerId;

  const video = document.createElement('video');
  video.className = 'video-el';
  video.autoplay = true;
  video.playsInline = true;
  if (isLocal) {
    video.muted = true;
  }
  tile.appendChild(video);

  const footer = document.createElement('div');
  footer.className = 'peer-tile-footer';

  const namePill = document.createElement('span');
  namePill.className = 'peer-name-pill';
  namePill.textContent = isLocal ? `${displayName} (You)` : displayName;
  footer.appendChild(namePill);

  const iceBadge = document.createElement('span');
  iceBadge.className = 'peer-ice-badge is-hidden';
  iceBadge.dataset.iceState = 'connected';
  footer.appendChild(iceBadge);

  tile.appendChild(footer);
  return { tileEl: tile, videoEl: video, iceBadgeEl: iceBadge };
}

function setPeerIceBadge(peerId, iceState) {
  const peer = state.peers.get(peerId);
  if (!peer) {
    return;
  }
  peer.iceBadgeEl.dataset.iceState = iceState;
  peer.iceBadgeEl.classList.remove(
    'is-hidden',
    'peer-ice-badge--reconnecting',
    'peer-ice-badge--failed',
  );
  if (iceState === 'reconnecting') {
    peer.iceBadgeEl.textContent = 'ICE reconnecting';
    peer.iceBadgeEl.classList.add('peer-ice-badge--reconnecting');
  } else if (iceState === 'failed') {
    peer.iceBadgeEl.textContent = 'ICE failed';
    peer.iceBadgeEl.classList.add('peer-ice-badge--failed');
  } else {
    peer.iceBadgeEl.textContent = '';
    peer.iceBadgeEl.classList.add('is-hidden');
  }
}

function addRemotePeer(summary) {
  if (!summary || !summary.peer_id || summary.peer_id === state.localPeerId) {
    return;
  }
  if (!state.peers.has(summary.peer_id)) {
    const ui = createPeerTile({
      peerId: summary.peer_id,
      displayName: summary.display_name || 'Guest',
      isLocal: false,
    });
    dom.peerGrid.appendChild(ui.tileEl);
    state.peers.set(summary.peer_id, {
      displayName: summary.display_name || 'Guest',
      role: summary.role || 'guest',
      ...ui,
    });
    updatePeerCount();
  }
  if (state.mesh) {
    state.mesh.ensurePeer(summary.peer_id);
  }
}

function removeRemotePeer(peerId) {
  const existing = state.peers.get(peerId);
  if (existing) {
    existing.tileEl.remove();
    state.peers.delete(peerId);
    updatePeerCount();
  }
  if (state.mesh) {
    state.mesh.removePeer(peerId);
  }
}

function populateDeviceSelect(selectEl, devices, fallbackPrefix) {
  const previous = selectEl.value;
  while (selectEl.firstChild) {
    selectEl.removeChild(selectEl.firstChild);
  }
  devices.forEach((device, idx) => {
    const option = document.createElement('option');
    option.value = device.deviceId;
    option.textContent = device.label || `${fallbackPrefix} ${idx + 1}`;
    selectEl.appendChild(option);
  });
  if (previous && devices.some((d) => d.deviceId === previous)) {
    selectEl.value = previous;
  }
}

async function refreshDevices() {
  const { audioInputs, videoInputs } = await state.media.listDevices();
  populateDeviceSelect(dom.lobbyAudioSelect, audioInputs, 'Microphone');
  populateDeviceSelect(dom.callAudioSelect, audioInputs, 'Microphone');
  populateDeviceSelect(dom.lobbyVideoSelect, videoInputs, 'Camera');
  populateDeviceSelect(dom.callVideoSelect, videoInputs, 'Camera');
}

async function initPreviewMedia() {
  try {
    const stream = await state.media.startLocalMedia();
    dom.lobbyPreview.srcObject = stream;
    dom.lobbyPreviewFallback.classList.add('is-hidden');
    await refreshDevices();
  } catch (_err) {
    dom.lobbyPreviewFallback.classList.remove('is-hidden');
  }
}

function enterActiveCall(admittedMsg) {
  state.admitted = true;
  state.localPeerId = admittedMsg.peer_id;
  dom.peerGrid.replaceChildren();
  state.peers.clear();

  state.localTile = createPeerTile({
    peerId: admittedMsg.peer_id,
    displayName: state.localDisplayName,
    isLocal: true,
  });
  state.localTile.videoEl.srcObject = state.media.localStream;
  dom.peerGrid.appendChild(state.localTile.tileEl);

  state.mesh = new MeshManager({
    localPeerId: admittedMsg.peer_id,
    iceServers: admittedMsg.ice_servers || [],
    localStream: state.media.localStream,
    sendSignal: (payload) => {
      if (state.signaling) {
        state.signaling.send(payload);
      }
    },
    onRemoteStream: (peerId, stream) => {
      const peer = state.peers.get(peerId);
      if (peer) {
        peer.videoEl.srcObject = stream;
      }
    },
    onPeerIceState: (peerId, iceState) => {
      setPeerIceBadge(peerId, iceState);
    },
  });

  if (Array.isArray(admittedMsg.peers)) {
    for (const peerSummary of admittedMsg.peers) {
      addRemotePeer(peerSummary);
    }
  }

  updatePeerCount();
  showView('call');
}

function connectAndAuthenticate(displayName) {
  state.localDisplayName = displayName;
  dom.lobbyError.classList.add('is-hidden');

  if (state.signaling) {
    state.signaling.close();
  }

  const client = new SignalingClient({
    onOpen: () => {
      if (state.auth.mode === 'host') {
        client.sendHostJoin(state.auth.token, displayName);
      } else {
        client.sendKnock(state.auth.token, displayName);
      }
    },
    onLobbyWaiting: () => {
      dom.knockSubmitBtn.disabled = true;
      dom.lobbyWaiting.textContent = 'Knocking... waiting for the host to admit you.';
      dom.lobbyWaiting.classList.remove('is-hidden');
    },
    onAdmitted: (msg) => {
      enterActiveCall(msg);
    },
    onPeerJoined: (peer) => {
      addRemotePeer(peer);
    },
    onPeerLeft: (msg) => {
      removeRemotePeer(msg.peer_id);
    },
    onSignalOffer: (msg) => {
      if (state.mesh) {
        void state.mesh.handleOffer(msg.from, msg.sdp);
      }
    },
    onSignalAnswer: (msg) => {
      if (state.mesh) {
        void state.mesh.handleAnswer(msg.from, msg.sdp);
      }
    },
    onSignalIce: (msg) => {
      if (state.mesh) {
        void state.mesh.handleIceCandidate(msg.from, msg);
      }
    },
    onRecordingState: (msg) => {
      setRecordingState(Boolean(msg.recording));
    },
    onError: (err) => {
      dom.knockSubmitBtn.disabled = false;
      dom.lobbyError.textContent = err.message || 'Signaling error.';
      dom.lobbyError.classList.remove('is-hidden');
    },
    onTerminalState: (info) => {
      showTerminalStatus(info);
    },
  });

  state.signaling = client;
  client.connect(window.location, WebSocket);
}

function bindControls() {
  dom.knockForm.addEventListener('submit', (event) => {
    event.preventDefault();
    const name = dom.displayNameInput.value.trim();
    if (!name) {
      dom.lobbyError.textContent = 'Please enter a display name.';
      dom.lobbyError.classList.remove('is-hidden');
      return;
    }
    dom.knockSubmitBtn.disabled = true;
    connectAndAuthenticate(name);
  });

  dom.btnToggleMic.addEventListener('click', () => {
    const { audioMuted } = state.media.toggleAudioMute();
    dom.btnToggleMic.setAttribute('aria-pressed', String(audioMuted));
    dom.btnToggleMic.textContent = audioMuted ? 'Unmute Mic' : 'Mute Mic';
  });

  dom.btnToggleCam.addEventListener('click', () => {
    const { videoMuted } = state.media.toggleVideoMute();
    dom.btnToggleCam.setAttribute('aria-pressed', String(videoMuted));
    dom.btnToggleCam.textContent = videoMuted ? 'Camera On' : 'Camera Off';
  });

  dom.btnToggleScreen.addEventListener('click', async () => {
    const getVideoSenders = () => (state.mesh ? state.mesh.getSenders('video') : []);
    if (state.media.isScreenSharing) {
      await state.media.stopScreenShare(getVideoSenders);
      dom.btnToggleScreen.setAttribute('aria-pressed', 'false');
      dom.btnToggleScreen.textContent = 'Share Screen';
      if (state.localTile) {
        state.localTile.videoEl.srcObject = state.media.localStream;
      }
      updatePeerCount();
      return;
    }
    try {
      await state.media.startScreenShare(getVideoSenders, () => {
        dom.btnToggleScreen.setAttribute('aria-pressed', 'false');
        dom.btnToggleScreen.textContent = 'Share Screen';
        if (state.localTile) {
          state.localTile.videoEl.srcObject = state.media.localStream;
        }
        updatePeerCount();
      });
      dom.btnToggleScreen.setAttribute('aria-pressed', 'true');
      dom.btnToggleScreen.textContent = 'Stop Sharing';
      if (state.localTile) {
        state.localTile.videoEl.srcObject = state.media.localStream;
      }
      updatePeerCount();
    } catch (_err) {
      dom.btnToggleScreen.setAttribute('aria-pressed', 'false');
    }
  });

  const handleAudioSwitch = async (event) => {
    const deviceId = event.target.value;
    if (!deviceId) return;
    dom.lobbyAudioSelect.value = deviceId;
    dom.callAudioSelect.value = deviceId;
    const senders = state.mesh ? state.mesh.getSenders('audio') : [];
    await state.media.switchAudioDevice(deviceId, senders);
  };

  const handleVideoSwitch = async (event) => {
    const deviceId = event.target.value;
    if (!deviceId) return;
    dom.lobbyVideoSelect.value = deviceId;
    dom.callVideoSelect.value = deviceId;
    const senders = state.mesh ? state.mesh.getSenders('video') : [];
    await state.media.switchVideoDevice(deviceId, senders);
    if (state.localTile && !state.media.isScreenSharing) {
      state.localTile.videoEl.srcObject = state.media.localStream;
    }
    dom.lobbyPreview.srcObject = state.media.localStream;
  };

  dom.lobbyAudioSelect.addEventListener('change', (e) => void handleAudioSwitch(e));
  dom.callAudioSelect.addEventListener('change', (e) => void handleAudioSwitch(e));
  dom.lobbyVideoSelect.addEventListener('change', (e) => void handleVideoSwitch(e));
  dom.callVideoSelect.addEventListener('change', (e) => void handleVideoSwitch(e));

  dom.btnLeaveRoom.addEventListener('click', () => {
    if (state.signaling) {
      state.signaling.close();
      state.signaling = null;
    }
    showTerminalStatus({
      state: 'left',
      title: 'You left the room',
      detail: 'Your camera, microphone, and peer connections have been closed.',
    });
  });
}

async function boot() {
  // Immediately extract and scrub #k=<secret> or #h=<host_seat_token> before any I/O.
  state.auth = extractAndScrubFragmentToken(window.location, window.history);
  bindControls();

  if (!state.auth) {
    showTerminalStatus({
      state: 'invalid_token',
      title: 'Invalid or missing join link',
      detail: 'Open the full join link including its #k= fragment secret.',
    });
    return;
  }

  await initPreviewMedia();

  if (state.auth.mode === 'host') {
    dom.modeBadge.textContent = 'Host Tab';
    dom.lobbySubtitle.textContent = 'Connecting as room host...';
    dom.knockSubmitBtn.disabled = true;
    connectAndAuthenticate('Host');
  } else {
    dom.modeBadge.textContent = 'Guest Lobby';
    showView('lobby');
  }
}

void boot();
