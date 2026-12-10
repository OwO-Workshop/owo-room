// Same-origin WebSocket signaling client + fragment-only secret extraction/scrubbing.

export function extractAndScrubFragmentToken(locationObj, historyObj) {
  if (!locationObj || typeof locationObj.hash !== 'string' || !locationObj.hash.startsWith('#')) {
    return null;
  }

  const rawHash = locationObj.hash.slice(1);
  if (historyObj && typeof historyObj.replaceState === 'function') {
    const cleanUrl = `${locationObj.pathname || ''}${locationObj.search || ''}`;
    historyObj.replaceState(null, '', cleanUrl);
  }

  if (!rawHash) {
    return null;
  }

  const params = new URLSearchParams(rawHash);
  const hostToken = params.get('h');
  if (hostToken && hostToken.trim().length > 0) {
    return { mode: 'host', token: hostToken.trim() };
  }

  const guestToken = params.get('k');
  if (guestToken && guestToken.trim().length > 0) {
    return { mode: 'guest', token: guestToken.trim() };
  }

  return null;
}

export function mapCloseEventToUiState(code, reason = '') {
  const lowered = String(reason || '').toLowerCase();
  if (code === 4009) {
    if (lowered.includes('lobby')) {
      return {
        state: 'lobby_full',
        title: 'Lobby full (16/16)',
        detail: 'The knocking lobby is currently full (16/16). Try again shortly.',
      };
    }
    return {
      state: 'room_full',
      title: 'Room full (5/5)',
      detail: 'This room has reached its maximum capacity of 5 participants (5/5).',
    };
  }
  if (code === 4001) {
    return {
      state: 'invalid_token',
      title: 'Invalid or expired join link',
      detail: reason || 'This join token is invalid or has already been claimed.',
    };
  }
  if (code === 4003) {
    return {
      state: 'denied',
      title: 'Admission denied',
      detail: reason || 'The host declined your request or the knock expired.',
    };
  }
  if (code === 4008) {
    return {
      state: 'kicked',
      title: 'Removed from room',
      detail: reason || 'The host removed you from this room.',
    };
  }
  if (code === 1001) {
    return {
      state: 'room_ended',
      title: 'Room ended',
      detail: reason || 'The host closed this room session.',
    };
  }
  return {
    state: 'disconnected',
    title: 'Disconnected',
    detail: reason || 'Connection to the room closed.',
  };
}

export function mapServerErrorToUiState(code, message = '') {
  const normalized = String(code || '').toLowerCase();
  if (normalized === 'room_full') {
    return mapCloseEventToUiState(4009, 'room full');
  }
  if (normalized === 'lobby_full') {
    return mapCloseEventToUiState(4009, 'lobby full');
  }
  if (normalized === 'invalid_token' || normalized === 'unauthorized') {
    return mapCloseEventToUiState(4001, message);
  }
  if (normalized === 'room_ended') {
    return mapCloseEventToUiState(1001, message);
  }
  return null;
}

export class SignalingClient {
  constructor(handlers = {}) {
    this.handlers = handlers;
    this.ws = null;
    this.closedByUser = false;
    this.terminalEmitted = false;
  }

  connect(locationObj = window.location, WebSocketImpl = WebSocket) {
    this.closedByUser = false;
    this.terminalEmitted = false;
    const wsProto = locationObj.protocol === 'https:' ? 'wss:' : 'ws:';
    // Strictly same-origin /ws with zero query params so secrets never touch HTTP logs.
    const url = `${wsProto}//${locationObj.host}/ws`;
    const ws = new WebSocketImpl(url);
    this.ws = ws;

    ws.addEventListener('open', () => {
      if (typeof this.handlers.onOpen === 'function') {
        this.handlers.onOpen();
      }
    });

    ws.addEventListener('message', (event) => {
      let msg;
      try {
        msg = JSON.parse(event.data);
      } catch (_err) {
        return;
      }
      if (!msg || typeof msg.type !== 'string') {
        return;
      }
      this._dispatch(msg);
    });

    ws.addEventListener('close', (event) => {
      this.ws = null;
      if (this.closedByUser || this.terminalEmitted) {
        return;
      }
      this.terminalEmitted = true;
      const mapped = mapCloseEventToUiState(event.code, event.reason);
      if (typeof this.handlers.onTerminalState === 'function') {
        this.handlers.onTerminalState(mapped);
      }
    });

    ws.addEventListener('error', () => {
      if (typeof this.handlers.onError === 'function') {
        this.handlers.onError({ code: 'ws_error', message: 'Signaling connection error.' });
      }
    });
  }

  send(payload) {
    if (this.ws && this.ws.readyState === 1) {
      this.ws.send(JSON.stringify(payload));
      return true;
    }
    return false;
  }

  sendKnock(capabilityToken, displayName) {
    return this.send({
      type: 'knock',
      capability_token: capabilityToken,
      display_name: displayName,
    });
  }

  sendHostJoin(hostSeatToken, displayName) {
    return this.send({
      type: 'host_join',
      host_seat_token: hostSeatToken,
      display_name: displayName,
    });
  }

  close() {
    this.closedByUser = true;
    if (this.ws) {
      this.ws.close(1000, 'client leaving');
      this.ws = null;
    }
  }

  _dispatch(msg) {
    const h = this.handlers;
    switch (msg.type) {
      case 'lobby_waiting':
        if (typeof h.onLobbyWaiting === 'function') h.onLobbyWaiting(msg);
        break;
      case 'admitted':
        if (typeof h.onAdmitted === 'function') h.onAdmitted(msg);
        break;
      case 'peer_joined':
        if (typeof h.onPeerJoined === 'function') h.onPeerJoined(msg.peer);
        break;
      case 'peer_left':
        if (typeof h.onPeerLeft === 'function') h.onPeerLeft(msg);
        break;
      case 'signal_offer':
        if (typeof h.onSignalOffer === 'function') h.onSignalOffer(msg);
        break;
      case 'signal_answer':
        if (typeof h.onSignalAnswer === 'function') h.onSignalAnswer(msg);
        break;
      case 'signal_ice':
        if (typeof h.onSignalIce === 'function') h.onSignalIce(msg);
        break;
      case 'recording_status':
      case 'recording_state':
        if (typeof h.onRecordingState === 'function') h.onRecordingState(msg);
        break;
      case 'terminal_grant':
        if (typeof h.onTerminalGrant === 'function') h.onTerminalGrant(msg);
        break;
      case 'terminal_revoked':
        if (typeof h.onTerminalRevoked === 'function') h.onTerminalRevoked(msg);
        break;
      case 'error': {
        const terminal = mapServerErrorToUiState(msg.code, msg.message);
        if (terminal && typeof h.onTerminalState === 'function') {
          this.terminalEmitted = true;
          h.onTerminalState(terminal);
          this.close();
        } else if (typeof h.onError === 'function') {
          h.onError(msg);
        }
        break;
      }
      default:
        break;
    }
  }
}
