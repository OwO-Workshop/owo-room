/* OwO Room local control-plane runtime (strict-CSP, zero-network, pure DOM). */
(function initOwORoomControlPlane() {
  'use strict';

  const POLL_INTERVAL_MS = 2500;
  const DEFAULT_MAX_PEERS = 5;

  const state = {
    daemonState: 'starting', // 'online' | 'starting' | 'offline'
    daemonMessage: '',
    room: null,
    ingressStatus: { available: true, mode: 'funnel', reason: '' },
    peers: [],
    knocks: [],
    terminals: [],
    recording: { speak_available: false, recording: false },
    busy: false,
    pollInFlight: false,
    pollSeq: 0,
    pollTimer: null,
  };

  let productBadge = null;

  function byId(id) {
    return document.getElementById(id);
  }

  function bootstrapLoopbackToken() {
    if (typeof location === 'undefined' || !location.hash) {
      return;
    }
    const match = location.hash.match(/^#t=([0-9a-f]{32,128})(?:\/|$)/i);
    if (match && window.OwOUI && typeof window.OwOUI.setToken === 'function') {
      window.OwOUI.setToken(match[1]);
      if (typeof window.history !== 'undefined' && typeof window.history.replaceState === 'function') {
        window.history.replaceState(null, '', location.pathname + location.search);
      }
    }
  }

  // owo-control proxies POST /api/svc/<service>/<action> using unprefixed action names
  // (normalize_wire_tool_name strips the "owo_room_" prefix).
  async function svcCall(action, body) {
    const payload = body === undefined ? {} : body;
    return window.OwOUI.call(`/api/svc/room/${action}`, payload, { method: 'POST' });
  }

  function isApprovalStaged(res) {
    return Boolean(
      res &&
        (res.status === 'approval_required' ||
          res.status === 'prompt_user_required' ||
          res.approval_required === true)
    );
  }

  function normalizeKnock(raw) {
    if (!raw || typeof raw !== 'object') {
      return null;
    }
    const meta = raw.metadata && typeof raw.metadata === 'object' ? raw.metadata : {};
    return {
      knock_id: raw.knock_id || meta.knock_id || '',
      approval_id: raw.approval_id || raw.id || '',
      peer_id: raw.peer_id || meta.peer_id || '',
      display_name: raw.display_name || meta.display_name || '',
      fingerprint: raw.fingerprint || meta.fingerprint || '',
      user_agent: raw.user_agent || meta.user_agent || '',
      action: raw.action || '',
      kind: raw.kind || '',
      state: raw.state || 'pending',
    };
  }

  function setHidden(el, hidden) {
    if (!el) {
      return;
    }
    el.classList.toggle('is-hidden', Boolean(hidden));
    if (hidden) {
      el.setAttribute('aria-hidden', 'true');
    } else {
      el.removeAttribute('aria-hidden');
    }
  }

  function setPill(el, text, variant) {
    if (!el) {
      return;
    }
    el.textContent = text;
    el.className = `owo-pill owo-pill--${variant}`;
  }

  function clearElement(el) {
    while (el && el.firstChild) {
      el.firstChild.remove();
    }
  }

  function isSafeCallUrl(raw) {
    if (typeof raw !== 'string') {
      return false;
    }
    const trimmed = raw.trim();
    if (!trimmed || /[\s\r\n\0]/.test(trimmed)) {
      return false;
    }
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol === 'https:') {
        return true;
      }
      if (
        parsed.protocol === 'http:' &&
        (parsed.hostname === '127.0.0.1' || parsed.hostname === 'localhost')
      ) {
        return true;
      }
      return false;
    } catch (_err) {
      return false;
    }
  }

  function computeJoinLink(room) {
    if (!room) {
      return '';
    }
    if (typeof room.join_link === 'string' && room.join_link.length > 0) {
      return room.join_link;
    }
    if (typeof room.universal_join_link === 'string' && room.universal_join_link.length > 0) {
      return room.universal_join_link;
    }
    return '';
  }

  function computeHostCallUrl(room) {
    if (!room) {
      return '';
    }
    if (typeof room.host_call_url === 'string' && isSafeCallUrl(room.host_call_url)) {
      return room.host_call_url;
    }
    const link = computeJoinLink(room);
    if (isSafeCallUrl(link)) {
      return link;
    }
    return '';
  }

  function isSelectedIngressUnavailable() {
    if (!state.ingressStatus || state.ingressStatus.available !== false) {
      return false;
    }
    const selectedMode = byId('ingress-select').value;
    return !state.ingressStatus.mode || state.ingressStatus.mode === selectedMode;
  }

  function renderBanners() {
    const daemonBanner = byId('banner-daemon');
    const ingressBanner = byId('banner-ingress');
    const capacityBanner = byId('banner-capacity');

    if (state.daemonState === 'offline') {
      daemonBanner.textContent =
        state.daemonMessage ||
        'OwO Room daemon (owo-roomd) is offline. Start the daemon or run "owo room status" to reconnect.';
      setHidden(daemonBanner, false);
    } else if (state.daemonState === 'starting') {
      daemonBanner.textContent =
        state.daemonMessage || 'OwO Room daemon (owo-roomd) is starting up...';
      setHidden(daemonBanner, false);
    } else {
      daemonBanner.textContent = '';
      setHidden(daemonBanner, true);
    }

    if (state.daemonState === 'online' && isSelectedIngressUnavailable()) {
      const detail =
        state.ingressStatus.reason ||
        'Selected ingress is unavailable (Tailscale not logged in or Funnel disabled).';
      ingressBanner.textContent = `Ingress unavailable: ${detail}`;
      setHidden(ingressBanner, false);
    } else {
      ingressBanner.textContent = '';
      setHidden(ingressBanner, true);
    }

    const maxPeers = (state.room && state.room.max_peers) || DEFAULT_MAX_PEERS;
    const atCapacity = Boolean(state.room) && state.peers.length >= maxPeers;
    if (atCapacity) {
      capacityBanner.textContent = `Room at capacity (${state.peers.length}/${maxPeers}). Kick an existing peer or stop the room before admitting more guests.`;
      setHidden(capacityBanner, false);
    } else {
      capacityBanner.textContent = '';
      setHidden(capacityBanner, true);
    }
  }

  function renderRecordingPill() {
    const pill = byId('speak-rec-pill');
    if (!pill) {
      return;
    }
    const rec = state.recording || { speak_available: false, recording: false };
    if (rec.speak_available === false) {
      pill.textContent = 'REC unavailable';
      pill.className = 'owo-pill owo-pill--idle is-hidden';
      pill.setAttribute('aria-hidden', 'true');
      pill.setAttribute('aria-pressed', 'false');
      pill.disabled = true;
      return;
    }
    pill.removeAttribute('aria-hidden');
    pill.disabled = state.busy || state.daemonState !== 'online';
    if (rec.recording) {
      pill.textContent = 'REC ACTIVE';
      pill.className = 'owo-pill owo-pill--alert room-rec-active';
      pill.setAttribute('aria-pressed', 'true');
      pill.title = 'Click to stop OwO Speak Meeting Mode recording';
    } else {
      pill.textContent = 'Speak Ready';
      pill.className = 'owo-pill owo-pill--idle';
      pill.setAttribute('aria-pressed', 'false');
      pill.title = 'Click to start OwO Speak Meeting Mode recording';
    }
  }

  function renderTopbarAndSession() {
    const statusPill = byId('room-status-pill');
    const capacityPill = byId('room-capacity-pill');
    const ingressPill = byId('ingress-readiness-pill');
    const btnStart = byId('btn-start-room');
    const btnStop = byId('btn-stop-room');
    const btnCopy = byId('btn-copy-link');
    const btnOpenCall = byId('btn-open-call-tab');
    const joinInput = byId('join-link-input');
    const btnShare = byId('btn-share-terminal');
    const ingressSelect = byId('ingress-select');
    const customWrap = byId('custom-url-wrap');

    const maxPeers = (state.room && state.room.max_peers) || DEFAULT_MAX_PEERS;
    const active = Boolean(state.room);
    const atCapacity = active && state.peers.length >= maxPeers;

    if (state.daemonState === 'offline') {
      setPill(statusPill, 'Daemon Offline', 'alert');
      if (productBadge) {
        productBadge.setState('alert');
      }
    } else if (state.daemonState === 'starting') {
      setPill(statusPill, 'Daemon Starting', 'thinking');
      if (productBadge) {
        productBadge.setState('thinking');
      }
    } else if (active) {
      setPill(statusPill, `Active (${state.room.room_id})`, 'happy');
      if (productBadge) {
        productBadge.setState('working');
      }
    } else {
      setPill(statusPill, 'Idle (0 ports)', 'idle');
      if (productBadge) {
        productBadge.setState('idle');
      }
    }

    setPill(
      capacityPill,
      `${state.peers.length}/${maxPeers} peers`,
      atCapacity ? 'alert' : active ? 'working' : 'idle'
    );

    const ingressUnavailable = isSelectedIngressUnavailable();
    if (state.daemonState !== 'online') {
      setPill(ingressPill, 'Unavailable', 'alert');
    } else if (ingressUnavailable) {
      setPill(ingressPill, 'Ingress Unavailable', 'alert');
    } else {
      setPill(ingressPill, `Ready (${ingressSelect.value})`, 'happy');
    }

    const canStart = state.daemonState === 'online' && !active && !state.busy && !ingressUnavailable;
    btnStart.disabled = !canStart;
    btnStop.disabled = state.daemonState !== 'online' || !active || state.busy;

    const joinLink = computeJoinLink(state.room);
    joinInput.value = joinLink;
    btnCopy.disabled = !joinLink;

    const hostCallUrl = computeHostCallUrl(state.room);
    btnOpenCall.disabled = !hostCallUrl;

    btnShare.disabled = state.daemonState !== 'online' || !active || state.busy;
    setHidden(customWrap, ingressSelect.value !== 'custom');
  }

  function renderKnocks() {
    const countPill = byId('knock-count-pill');
    const emptyEl = byId('knocks-empty');
    const listEl = byId('knocks-list');

    const pending = state.knocks.filter((k) => !k.state || k.state === 'pending');
    setPill(countPill, `${pending.length} pending`, pending.length > 0 ? 'working' : 'idle');

    clearElement(listEl);
    setHidden(emptyEl, pending.length > 0);

    const maxPeers = (state.room && state.room.max_peers) || DEFAULT_MAX_PEERS;
    const atCapacity = Boolean(state.room) && state.peers.length >= maxPeers;

    for (const knock of pending) {
      const card = document.createElement('div');
      card.className = 'room-knock-card';
      card.setAttribute('data-knock-id', knock.knock_id || knock.approval_id || knock.peer_id || '');

      const head = document.createElement('div');
      head.className = 'room-knock-head';

      const title = document.createElement('span');
      title.className = 'room-item-title';
      title.textContent = knock.display_name || knock.peer_id || 'Incoming Guest';
      head.appendChild(title);

      const badge = document.createElement('span');
      badge.className = 'owo-pill owo-pill--working';
      badge.textContent = 'Pillar 5 Knock';
      head.appendChild(badge);
      card.appendChild(head);

      const meta = document.createElement('div');
      meta.className = 'room-item-sub';
      const parts = [];
      if (knock.peer_id) {
        parts.push(`peer: ${knock.peer_id}`);
      }
      if (knock.knock_id) {
        parts.push(`knock: ${knock.knock_id}`);
      }
      if (knock.fingerprint) {
        parts.push(`fp: ${knock.fingerprint}`);
      }
      if (knock.user_agent) {
        parts.push(`client: ${knock.user_agent}`);
      }
      meta.textContent = parts.join(' | ') || 'Unverified knocking guest';
      card.appendChild(meta);

      const actions = document.createElement('div');
      actions.className = 'room-knock-actions';

      const denyBtn = document.createElement('button');
      denyBtn.type = 'button';
      denyBtn.className = 'owo-btn';
      denyBtn.textContent = 'Deny';
      denyBtn.disabled = state.busy;
      denyBtn.addEventListener('click', () => {
        void handleDenyKnock(knock);
      });

      const admitBtn = document.createElement('button');
      admitBtn.type = 'button';
      admitBtn.className = 'owo-btn owo-btn-primary';
      admitBtn.textContent = 'Review & Admit';
      admitBtn.disabled = atCapacity || state.busy;
      admitBtn.addEventListener('click', () => {
        void handleApproveKnock(knock);
      });

      actions.appendChild(denyBtn);
      actions.appendChild(admitBtn);
      card.appendChild(actions);
      listEl.appendChild(card);
    }
  }

  function renderPeers() {
    const countPill = byId('peer-count-pill');
    const emptyEl = byId('peers-empty');
    const listEl = byId('peers-list');

    const maxPeers = (state.room && state.room.max_peers) || DEFAULT_MAX_PEERS;
    const atCapacity = Boolean(state.room) && state.peers.length >= maxPeers;
    setPill(countPill, `${state.peers.length}/${maxPeers}`, atCapacity ? 'alert' : 'idle');

    clearElement(listEl);
    setHidden(emptyEl, state.peers.length > 0);

    for (const peer of state.peers) {
      const li = document.createElement('li');
      li.className = 'room-item';
      li.setAttribute('data-peer-id', peer.peer_id);

      const meta = document.createElement('div');
      meta.className = 'room-item-meta';

      const title = document.createElement('span');
      title.className = 'room-item-title';
      title.textContent = peer.display_name ? `${peer.display_name} (${peer.peer_id})` : peer.peer_id;
      meta.appendChild(title);

      const sub = document.createElement('span');
      sub.className = 'room-item-sub';
      sub.textContent = peer.admitted_at_unix_ms
        ? `admitted ${new Date(peer.admitted_at_unix_ms).toLocaleTimeString()}`
        : 'connected';
      meta.appendChild(sub);

      const actions = document.createElement('div');
      actions.className = 'room-item-actions';

      const kickBtn = document.createElement('button');
      kickBtn.type = 'button';
      kickBtn.className = 'owo-btn owo-btn-danger';
      kickBtn.textContent = 'Kick';
      kickBtn.disabled = state.busy;
      kickBtn.addEventListener('click', () => {
        void handleKickPeer(peer.peer_id);
      });

      actions.appendChild(kickBtn);
      li.appendChild(meta);
      li.appendChild(actions);
      listEl.appendChild(li);
    }
  }

  function renderTerminals() {
    const countPill = byId('terminal-count-pill');
    const emptyEl = byId('terminals-empty');
    const listEl = byId('terminals-list');

    setPill(countPill, `${state.terminals.length} shared`, state.terminals.length > 0 ? 'working' : 'idle');

    clearElement(listEl);
    setHidden(emptyEl, state.terminals.length > 0);

    for (const term of state.terminals) {
      const li = document.createElement('li');
      li.className = 'room-item';
      li.setAttribute('data-pane-id', term.pane_id);

      const meta = document.createElement('div');
      meta.className = 'room-item-meta';

      const title = document.createElement('span');
      title.className = 'room-item-title room-mono';
      title.textContent = term.pane_id;
      meta.appendChild(title);

      const mode = term.remote_input_granted ? 'drive' : 'watch';
      const sub = document.createElement('span');
      sub.className = 'room-item-sub';
      sub.textContent =
        mode === 'drive'
          ? 'mode: drive (approved remote input)'
          : 'mode: watch (read-only stream)';
      meta.appendChild(sub);

      const actions = document.createElement('div');
      actions.className = 'room-item-actions';

      const modePill = document.createElement('span');
      modePill.className = mode === 'drive' ? 'owo-pill owo-pill--alert' : 'owo-pill owo-pill--working';
      modePill.textContent = mode;
      actions.appendChild(modePill);

      const revokeBtn = document.createElement('button');
      revokeBtn.type = 'button';
      revokeBtn.className = 'owo-btn owo-btn-danger';
      revokeBtn.textContent = 'Revoke';
      revokeBtn.disabled = state.busy;
      revokeBtn.addEventListener('click', () => {
        void handleRevokeTerminal(term.pane_id);
      });
      actions.appendChild(revokeBtn);

      li.appendChild(meta);
      li.appendChild(actions);
      listEl.appendChild(li);
    }
  }

  function renderAll() {
    renderBanners();
    renderRecordingPill();
    renderTopbarAndSession();
    renderKnocks();
    renderPeers();
    renderTerminals();
  }

  async function refreshState(options) {
    const force = Boolean(options && options.force);
    if (!force && (state.busy || state.pollInFlight)) {
      return;
    }

    const seq = ++state.pollSeq;
    state.pollInFlight = true;
    try {
      const status = await svcCall('status', {});
      if (seq !== state.pollSeq) {
        return;
      }

      if (status && (status.daemon_state === 'starting' || status.daemon_state === 'offline')) {
        state.daemonState = status.daemon_state;
        state.daemonMessage =
          status.message ||
          (status.daemon_state === 'offline'
            ? 'OwO Room daemon (owo-roomd) is offline.'
            : 'OwO Room daemon is starting...');
        state.room = null;
        state.peers = [];
        state.knocks = [];
        state.terminals = [];
        renderAll();
        return;
      }

      state.daemonState = 'online';
      state.daemonMessage = '';
      state.room = (status && status.room) || null;
      if (status && status.ingress_status) {
        state.ingressStatus = status.ingress_status;
      } else {
        state.ingressStatus = { available: true, mode: byId('ingress-select').value, reason: '' };
      }

      const [peersOut, recOut, termsOut, approvalsOut] = await Promise.allSettled([
        svcCall('list_peers', {}),
        svcCall('get_recording_state', {}),
        svcCall('list_shared_terminals', {}),
        svcCall('list_approvals', {}),
      ]);
      if (seq !== state.pollSeq) {
        return;
      }

      if (peersOut.status === 'fulfilled' && Array.isArray(peersOut.value && peersOut.value.peers)) {
        state.peers = peersOut.value.peers;
      }
      if (recOut.status === 'fulfilled' && recOut.value) {
        state.recording = {
          speak_available: Boolean(
            recOut.value.speak_available === true || recOut.value.recording === true
          ),
          recording: Boolean(recOut.value.recording),
        };
      }
      if (termsOut.status === 'fulfilled' && Array.isArray(termsOut.value && termsOut.value.terminals)) {
        state.terminals = termsOut.value.terminals;
      }

      const rawKnocks = Array.isArray(status && status.knocks)
        ? status.knocks
        : approvalsOut.status === 'fulfilled' &&
            Array.isArray(approvalsOut.value && approvalsOut.value.approvals)
          ? approvalsOut.value.approvals.filter(
              (a) => a.action === 'owo_room_admit_peer' || a.kind === 'knock'
            )
          : [];
      state.knocks = rawKnocks.map(normalizeKnock).filter(Boolean);
      renderAll();
    } catch (err) {
      if (seq !== state.pollSeq) {
        return;
      }
      state.daemonState = 'offline';
      state.daemonMessage =
        err && typeof err.message === 'string'
          ? `Daemon offline: ${err.message}`
          : 'OwO Room daemon (owo-roomd) is offline.';
      state.room = null;
      state.peers = [];
      state.knocks = [];
      state.terminals = [];
      renderAll();
    } finally {
      if (seq === state.pollSeq) {
        state.pollInFlight = false;
      }
    }
  }

  async function handleStartRoom() {
    const ingress = byId('ingress-select').value;
    const maxPeers = Number(byId('max-peers-select').value) || DEFAULT_MAX_PEERS;
    const args = { max_peers: maxPeers };
    if (ingress === 'serve') {
      args.private = true;
    } else if (ingress === 'lan') {
      args.lan = true;
    } else if (ingress === 'custom') {
      const urlVal = byId('custom-url-input').value.trim();
      if (!urlVal.startsWith('https://')) {
        window.OwOUI.toast('Custom ingress requires an https:// origin URL', 'error');
        return;
      }
      args.url = urlVal;
    }

    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      const res = await svcCall('start_room', args);
      if (isApprovalStaged(res)) {
        window.OwOUI.toast('Room start staged for Pillar 5 approval', 'warn');
      } else {
        window.OwOUI.toast('Room started', 'ok');
      }
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to start room', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleStopRoom() {
    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      await svcCall('stop_room', {});
      window.OwOUI.toast('Room stopped — zero idle ports restored', 'ok');
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to stop room', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleCopyLink() {
    const link = computeJoinLink(state.room);
    if (!link) {
      return;
    }
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        await navigator.clipboard.writeText(link);
      } else {
        const input = byId('join-link-input');
        input.focus();
        input.select();
        document.execCommand('copy');
      }
      window.OwOUI.toast('Universal Join Link copied', 'ok');
    } catch (_err) {
      window.OwOUI.toast('Unable to copy join link', 'warn');
    }
  }

  function handleOpenCallTab() {
    const url = computeHostCallUrl(state.room);
    if (!url) {
      window.OwOUI.toast('No valid host call URL available', 'warn');
      return;
    }
    window.open(url, '_blank', 'noopener,noreferrer');
    window.OwOUI.toast('Opened Host Call Tab', 'ok');
  }

  async function handleApproveKnock(knock) {
    const label = knock.display_name || knock.peer_id || 'Unknown guest';
    const scopeParts = [];
    if (knock.peer_id) {
      scopeParts.push(`peer_id=${knock.peer_id}`);
    }
    if (knock.knock_id) {
      scopeParts.push(`knock_id=${knock.knock_id}`);
    }
    if (knock.fingerprint) {
      scopeParts.push(`fingerprint=${knock.fingerprint}`);
    }

    const approved = await window.OwOUI.confirmApproval({
      title: `Admit ${label} into room?`,
      badge: 'Pillar 5 Knock',
      summary: 'Confirm this guest identity before granting WebRTC signaling and media access.',
      scope: scopeParts.join(' · ') || 'Pillar 5 knocking-room admission',
      approveLabel: 'Admit Guest',
      denyLabel: 'Deny',
      modal: true,
    });

    if (!approved) {
      await handleDenyKnock(knock);
      return;
    }

    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      const admitArgs = {};
      if (knock.peer_id) {
        admitArgs.peer_id = knock.peer_id;
      }
      if (knock.knock_id) {
        admitArgs.knock_id = knock.knock_id;
      }

      if (knock.approval_id) {
        try {
          const confirmRes = await window.OwOUI.call('/api/approve/confirm', {
            id: knock.approval_id,
            decision: 'approve',
          });
          const token = confirmRes && (confirmRes.approval_token || confirmRes.token);
          if (typeof token === 'string' && token.length > 0) {
            admitArgs.approval_id = knock.approval_id;
            admitArgs.approval_token = token;
          }
        } catch (_err) {
          // Room-scoped approval IDs may not live in owo-control's approval store; fall through to admit_peer.
        }
      }

      const res = await svcCall('admit_peer', admitArgs);
      if (isApprovalStaged(res)) {
        window.OwOUI.toast(`Admission for ${label} staged for Pillar 5 approval`, 'warn');
      } else {
        window.OwOUI.toast(`Admitted ${label}`, 'ok');
      }
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to admit guest', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleDenyKnock(knock) {
    const label = knock.display_name || knock.peer_id || 'guest';
    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      let rejectedRemotely = false;
      if (knock.approval_id) {
        try {
          await window.OwOUI.call('/api/approve/confirm', {
            id: knock.approval_id,
            decision: 'deny',
          });
          rejectedRemotely = true;
        } catch (_err) {
          // Fall through to service reject_knock if supported.
        }
      }
      if (!rejectedRemotely) {
        try {
          await svcCall('reject_knock', {
            knock_id: knock.knock_id || knock.peer_id || '',
          });
        } catch (err) {
          if (!err || err.status !== 404) {
            throw err;
          }
        }
      }
      state.knocks = state.knocks.filter(
        (k) =>
          (knock.knock_id ? k.knock_id !== knock.knock_id : true) &&
          (knock.approval_id ? k.approval_id !== knock.approval_id : true)
      );
      window.OwOUI.toast(`Denied ${label}`, 'warn');
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to deny knock', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleKickPeer(peerId) {
    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      await svcCall('kick_peer', { peer_id: peerId });
      window.OwOUI.toast(`Kicked ${peerId}`, 'warn');
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to kick peer', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleShareTerminal() {
    const input = byId('pane-id-input');
    const paneId = input.value.trim();
    if (!paneId) {
      window.OwOUI.toast('Enter an OwO Mux pane ID to share', 'warn');
      return;
    }
    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      const res = await svcCall('share_terminal', { pane_id: paneId, read_only: true });
      input.value = '';
      if (isApprovalStaged(res)) {
        window.OwOUI.toast(`Terminal share for ${paneId} staged for Pillar 5 approval`, 'warn');
      } else {
        window.OwOUI.toast(`Shared ${paneId} (watch)`, 'ok');
      }
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to share terminal', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleRevokeTerminal(paneId) {
    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      await svcCall('revoke_terminal_share', { pane_id: paneId });
      window.OwOUI.toast(`Revoked terminal share ${paneId}`, 'warn');
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to revoke terminal share', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleKillSwitch() {
    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      // Fire all terminal revocations and unconditional idempotent stop_room concurrently.
      const tasks = state.terminals.map((term) =>
        svcCall('revoke_terminal_share', { pane_id: term.pane_id })
      );
      tasks.push(svcCall('stop_room', {}));

      const results = await Promise.allSettled(tasks);
      const errors = results
        .filter((r) => r.status === 'rejected')
        .map((r) => (r.reason && r.reason.message) || 'kill-switch call failed');

      state.terminals = [];
      state.peers = [];
      state.knocks = [];
      state.room = null;
      renderAll();

      if (errors.length > 0) {
        window.OwOUI.toast(`Kill-Switch executed with warnings: ${errors.join('; ')}`, 'warn');
      } else {
        window.OwOUI.toast('Kill-Switch engaged — terminal shares revoked and room stopped', 'warn');
      }
      await refreshState({ force: true });
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  async function handleThemeChange(preset) {
    const applied = window.OwOUI.applyTheme(preset);
    const select = byId('theme-select');
    if (select && select.value !== applied) {
      select.value = applied;
    }
    try {
      await window.OwOUI.call('/api/theme', { preset: applied }, { method: 'POST' });
    } catch (_err) {
      // Theme still applies locally when offline or before daemon connect.
    }
  }

  async function loadInitialTheme() {
    const select = byId('theme-select');
    const initial = window.OwOUI.getTheme();
    if (select) {
      select.value = initial;
    }
    try {
      const res = await window.OwOUI.call('/api/theme', undefined, { method: 'GET' });
      const activePreset = res && (res.active_preset || res.preset);
      if (typeof activePreset === 'string' && activePreset.length > 0) {
        const applied = window.OwOUI.applyTheme(activePreset);
        if (select) {
          select.value = applied;
        }
      }
    } catch (_err) {
      // Default data-owo-theme="owo_brass" stays active.
    }
  }

  async function handleToggleSpeakRecording() {
    const rec = state.recording || { speak_available: false, recording: false };
    if (!rec.speak_available || state.daemonState !== 'online') {
      return;
    }
    const action = rec.recording ? 'speak_meeting_stop' : 'speak_meeting_start';
    state.busy = true;
    state.pollSeq += 1;
    renderAll();
    try {
      await svcCall(action, {});
      window.OwOUI.toast(
        action === 'speak_meeting_start'
          ? 'OwO Speak recording started'
          : 'OwO Speak recording stopped',
        'ok'
      );
      await refreshState({ force: true });
    } catch (err) {
      window.OwOUI.toast(err.message || 'Failed to toggle OwO Speak recording', 'error');
    } finally {
      state.busy = false;
      renderAll();
    }
  }

  function wireEvents() {
    byId('speak-rec-pill').addEventListener('click', () => {
      void handleToggleSpeakRecording();
    });
    byId('theme-select').addEventListener('change', (ev) => {
      void handleThemeChange(ev.target.value);
    });
    byId('btn-refresh').addEventListener('click', () => {
      void refreshState({ force: true });
    });
    byId('btn-kill-switch').addEventListener('click', () => {
      void handleKillSwitch();
    });
    byId('ingress-select').addEventListener('change', () => {
      renderBanners();
      renderTopbarAndSession();
    });
    byId('btn-start-room').addEventListener('click', () => {
      void handleStartRoom();
    });
    byId('btn-stop-room').addEventListener('click', () => {
      void handleStopRoom();
    });
    byId('btn-copy-link').addEventListener('click', () => {
      void handleCopyLink();
    });
    byId('btn-open-call-tab').addEventListener('click', () => {
      handleOpenCallTab();
    });
    byId('btn-share-terminal').addEventListener('click', () => {
      void handleShareTerminal();
    });
  }

  async function boot() {
    bootstrapLoopbackToken();
    productBadge = window.OwOUI.mountProductBadge({
      slug: 'owo-room',
      name: 'OwO Room',
      iconBase: '/room/assets/product-icons/svg',
      state: 'idle',
    });
    wireEvents();
    renderAll();
    await loadInitialTheme();
    await refreshState({ force: true });
    state.pollTimer = setInterval(() => {
      void refreshState();
    }, POLL_INTERVAL_MS);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => {
      void boot();
    });
  } else {
    void boot();
  }
})();
