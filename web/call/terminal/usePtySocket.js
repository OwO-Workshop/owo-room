// Same-origin `/ws/pty/<session_id>` WebSocket controller for OwO Room Phase 3 co-working.
// Belt-and-suspenders client-side watch-mode input drop alongside server-side drop in pty_bridge.rs.
// Never sends peer resize mutations or `upgrade_to_drive` frames.

export function encodeBytesToBase64(bytes) {
  const arr = bytes instanceof Uint8Array ? bytes : new TextEncoder().encode(String(bytes || ''));
  if (typeof Buffer !== 'undefined') {
    return Buffer.from(arr).toString('base64');
  }
  let binary = '';
  for (let i = 0; i < arr.length; i += 1) {
    binary += String.fromCharCode(arr[i]);
  }
  return btoa(binary);
}

export function decodeBase64ToBytes(b64) {
  if (typeof b64 !== 'string' || b64.length === 0) {
    return new Uint8Array(0);
  }
  if (typeof Buffer !== 'undefined') {
    return new Uint8Array(Buffer.from(b64, 'base64'));
  }
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

function classifyPtyClose(code, reason) {
  const lowered = String(reason || '').toLowerCase();
  if (code === 1008) {
    return 'policy_closed';
  }
  if (lowered.includes('expir')) {
    return 'expired';
  }
  if (
    lowered.includes('kill') ||
    lowered.includes('revok') ||
    lowered.includes('kick') ||
    code === 1001
  ) {
    return 'revoked';
  }
  return 'closed';
}

export function usePtySocket({
  sessionId,
  initialMode = 'watch',
  initialExpiresAtUnixMs = 0,
  locationObj = typeof window !== 'undefined' ? window.location : null,
  WebSocketImpl = typeof WebSocket !== 'undefined' ? WebSocket : null,
  onOutput = null,
  onResize = null,
  onGrantUpdated = null,
  onStateChange = null,
  onError = null,
} = {}) {
  const state = {
    sessionId: String(sessionId),
    status: 'idle',
    mode: initialMode === 'drive' ? 'drive' : 'watch',
    expiresAtUnixMs: Number(initialExpiresAtUnixMs) || 0,
    cols: 80,
    rows: 24,
    closeCode: null,
    closeReason: '',
    lastError: null,
  };

  let ws = null;
  let closedByUser = false;

  const getState = () => ({ ...state });

  const emitState = () => {
    if (typeof onStateChange === 'function') {
      onStateChange(getState());
    }
  };

  const connect = () => {
    if (!locationObj || !WebSocketImpl) {
      throw new Error('locationObj and WebSocketImpl are required to connect PTY socket');
    }
    closedByUser = false;
    state.status = 'connecting';
    state.closeCode = null;
    state.closeReason = '';
    state.lastError = null;
    emitState();

    const wsProto = locationObj.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${wsProto}//${locationObj.host}/ws/pty/${encodeURIComponent(state.sessionId)}`;
    ws = new WebSocketImpl(url);

    ws.addEventListener('open', () => {
      state.status = 'connected';
      emitState();
    });

    ws.addEventListener('message', (event) => {
      let frame;
      try {
        frame = JSON.parse(event.data);
      } catch (_err) {
        return;
      }
      if (!frame || typeof frame.type !== 'string') {
        return;
      }

      if (frame.type === 'output' && typeof frame.data === 'string') {
        try {
          const bytes = decodeBase64ToBytes(frame.data);
          if (typeof onOutput === 'function') {
            onOutput(bytes);
          }
        } catch (_err) {
          // Drop malformed base64 frames without crashing the terminal session.
        }
        return;
      }

      if (frame.type === 'resize') {
        const cols = Number(frame.cols);
        const rows = Number(frame.rows);
        if (Number.isFinite(cols) && cols > 0 && Number.isFinite(rows) && rows > 0) {
          state.cols = Math.floor(cols);
          state.rows = Math.floor(rows);
          if (typeof onResize === 'function') {
            onResize({ cols: state.cols, rows: state.rows });
          }
          emitState();
        }
        return;
      }

      if (frame.type === 'grant_updated') {
        const nextMode = frame.mode === 'drive' ? 'drive' : 'watch';
        const nextExpires = Number(frame.expires_at_unix_ms);
        state.mode = nextMode;
        if (Number.isFinite(nextExpires) && nextExpires > 0) {
          state.expiresAtUnixMs = nextExpires;
        }
        if (typeof onGrantUpdated === 'function') {
          onGrantUpdated({
            mode: state.mode,
            expiresAtUnixMs: state.expiresAtUnixMs,
          });
        }
        emitState();
        return;
      }

      if (frame.type === 'error') {
        state.lastError = {
          code: String(frame.code || 'pty_error'),
          message: String(frame.message || 'Terminal error'),
        };
        if (typeof onError === 'function') {
          onError(state.lastError);
        }
        emitState();
      }
    });

    ws.addEventListener('close', (event) => {
      ws = null;
      const code = typeof event.code === 'number' ? event.code : 1006;
      const reason = typeof event.reason === 'string' ? event.reason : '';
      state.closeCode = code;
      state.closeReason = reason;
      state.status = closedByUser ? 'closed' : classifyPtyClose(code, reason);
      emitState();
    });

    ws.addEventListener('error', () => {
      state.lastError = { code: 'ws_error', message: 'Terminal socket error' };
      if (typeof onError === 'function') {
        onError(state.lastError);
      }
      emitState();
    });
  };

  // Belt-and-suspenders client gate: drops all input unless server-confirmed mode is `drive`.
  const sendInput = (input) => {
    if (state.status !== 'connected' || state.mode !== 'drive' || !ws || ws.readyState !== 1) {
      return false;
    }
    const bytes = input instanceof Uint8Array ? input : new TextEncoder().encode(String(input || ''));
    if (bytes.length === 0) {
      return false;
    }
    ws.send(JSON.stringify({ type: 'stdin', data: encodeBytesToBase64(bytes) }));
    return true;
  };

  const close = () => {
    closedByUser = true;
    if (ws) {
      ws.close(1000, 'client_closed');
      ws = null;
    }
    state.status = 'closed';
    emitState();
  };

  return {
    connect,
    sendInput,
    close,
    getState,
  };
}
