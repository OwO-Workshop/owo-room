/* OwO Room local control-plane runtime (strict-CSP, zero-network, pure DOM). */
(function initOwORoomControlPlane() {
  'use strict';

  const POLL_INTERVAL_MS = 2500;
  const DEFAULT_MAX_PEERS = 5;
  const VALID_TABS = ['active-room', 'people-settings', 'recordings'];

  const state = {
    activeTab: 'active-room',
    daemonState: 'starting', // 'online' | 'starting' | 'offline'
    daemonMessage: '',
    room: null,
    ingressStatus: { available: true, mode: 'funnel', reason: '' },
    peers: [],
    knocks: [],
    terminals: [],
    recordings: [],
    recording: { speak_available: false, recording: false, elapsed_label: '' },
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

  function initialsFor(label) {
    const cleaned = String(label || 'OwO').replace(/[^A-Za-z0-9\s._-]/g, '').trim();
    if (!cleaned) {
      return 'OW';
    }
    const parts = cleaned.split(/[\s._-]+/).filter(Boolean);
    if (parts.length >= 2) {
      return (parts[0][0] + parts[1][0]).toUpperCase();
    }
    return cleaned.slice(0, 2).toUpperCase();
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

  function normalizeIngressMode(ingress) {
    if (ingress && typeof ingress === 'object' && typeof ingress.mode === 'string') {
      return ingress.mode;
    }
    if (typeof ingress === 'string' && ingress.length > 0) {
      return ingress;
    }
    return '';
  }

  function isPeerSpeaking(peer) {
    return Boolean(peer && peer.speaking && !peer.muted);
  }

  function resetDisconnectedState() {
    state.room = null;
    state.peers = [];
    state.knocks = [];
    state.terminals = [];
    state.recordings = [];
    state.recording = { speak_available: false, recording: false, elapsed_label: '' };
  }

  function isSelectedIngressUnavailable() {
    if (!state.ingressStatus || state.ingressStatus.available !== false) {
      return false;
    }
    const selectedMode = byId('ingress-select').value;
    return !state.ingressStatus.mode || state.ingressStatus.mode === selectedMode;
  }

  function setActiveTab(tabId) {
    if (!VALID_TABS.includes(tabId)) {
      return;
    }
    state.activeTab = tabId;
    renderTabs();
  }

  function renderTabs() {
    for (const tabId of VALID_TABS) {
      const btn = byId(`tab-${tabId}`);
      const panel = byId(`panel-${tabId}`);
      const active = state.activeTab === tabId;
      if (btn) {
        btn.setAttribute('aria-selected', active ? 'true' : 'false');
        btn.setAttribute('tabindex', active ? '0' : '-1');
      }
      if (panel) {
        setHidden(panel, !active);
      }
    }

    const e2eePill = byId('subnav-e2ee-pill');
    const recCountPill = byId('subnav-recordings-pill');
    const ingressMode =
      normalizeIngressMode(state.room && state.room.ingress) ||
      byId('ingress-select').value ||
      'funnel';
    const modeLabels = {
      funnel: 'E2EE Funnel',
      serve: 'E2EE Tailnet',
      private: 'E2EE Tailnet',
      lan: 'E2EE LAN',
      custom: 'E2EE Custom',
      custom_url: 'E2EE Custom',
    };
    if (e2eePill) {
      setPill(e2eePill, modeLabels[ingressMode] || 'E2EE', state.room ? 'happy' : 'idle');
      setHidden(e2eePill, state.activeTab !== 'people-settings');
    }
    if (recCountPill) {
      setPill(recCountPill, `${state.recordings.length} Saved`, state.recordings.length > 0 ? 'working' : 'idle');
      setHidden(recCountPill, state.activeTab !== 'recordings');
    }
  }

  function renderBanners() {
    const bannersWrap = byId('room-banners');
    const daemonBanner = byId('banner-daemon');
    const ingressBanner = byId('banner-ingress');
    const capacityBanner = byId('banner-capacity');
    let visibleCount = 0;

    if (state.daemonState === 'offline') {
      daemonBanner.textContent =
        state.daemonMessage ||
        'OwO Room daemon (owo-roomd) is offline. Start the daemon or run "owo room status" to reconnect.';
      setHidden(daemonBanner, false);
      visibleCount += 1;
    } else if (state.daemonState === 'starting') {
      daemonBanner.textContent =
        state.daemonMessage || 'OwO Room daemon (owo-roomd) is starting up...';
      setHidden(daemonBanner, false);
      visibleCount += 1;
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
      visibleCount += 1;
    } else {
      ingressBanner.textContent = '';
      setHidden(ingressBanner, true);
    }

    const maxPeers = (state.room && state.room.max_peers) || DEFAULT_MAX_PEERS;
    const atCapacity = Boolean(state.room) && state.peers.length >= maxPeers;
    if (atCapacity) {
      capacityBanner.textContent = `Room at capacity (${state.peers.length}/${maxPeers}). Kick an existing peer or stop the room before admitting more guests.`;
      setHidden(capacityBanner, false);
      visibleCount += 1;
    } else {
      capacityBanner.textContent = '';
      setHidden(capacityBanner, true);
    }

    setHidden(bannersWrap, visibleCount === 0);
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
      const suffix = rec.elapsed_label ? ` · ${rec.elapsed_label}` : '';
      pill.textContent = `REC ACTIVE${suffix}`;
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

    const btnStageStart = byId('btn-stage-start');
    const btnStageStop = byId('btn-stage-stop');
    const btnStageCopy = byId('btn-stage-copy-link');
    const btnStageOpenCall = byId('btn-stage-open-call');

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
    const canStop = state.daemonState === 'online' && active && !state.busy;
    btnStart.disabled = !canStart;
    btnStop.disabled = !canStop;
    if (btnStageStart) {
      btnStageStart.disabled = !canStart;
      setHidden(btnStageStart, active);
    }
    if (btnStageStop) {
      btnStageStop.disabled = !canStop;
      setHidden(btnStageStop, !active);
    }

    const joinLink = computeJoinLink(state.room);
    joinInput.value = joinLink;
    btnCopy.disabled = !joinLink;
    if (btnStageCopy) {
      btnStageCopy.disabled = !joinLink;
    }

    const hostCallUrl = computeHostCallUrl(state.room);
    btnOpenCall.disabled = !hostCallUrl;
    if (btnStageOpenCall) {
      btnStageOpenCall.disabled = !hostCallUrl;
    }

    btnShare.disabled = state.daemonState !== 'online' || !active || state.busy;
    setHidden(customWrap, ingressSelect.value !== 'custom');

    const policyTermMode = byId('policy-terminal-mode');
    if (policyTermMode) {
      const hasDrive = state.terminals.some((t) => Boolean(t.remote_input_granted));
      policyTermMode.textContent = hasDrive ? 'Drive (Approved)' : 'Watch (Read-Only)';
    }
    const policyAudioRoute = byId('policy-audio-route');
    if (policyAudioRoute) {
      policyAudioRoute.textContent = state.recording.speak_available
        ? 'Sync to OwO Speak'
        : 'Local Monitor Only';
    }
  }

  function buildStageTile(tile) {
    const card = document.createElement('article');
    card.className = 'room-tile';
    if (tile.speaking) {
      card.classList.add('room-tile--speaking');
    } else if (tile.role === 'observer') {
      card.classList.add('room-tile--observer');
    }
    card.setAttribute('data-stage-peer', tile.id);
    if (tile.speaking) {
      card.setAttribute('data-speaking', 'true');
    }

    const top = document.createElement('div');
    top.className = 'room-tile-top';

    const roleEl = document.createElement('span');
    roleEl.className = 'room-tile-role';
    if (tile.speaking) {
      roleEl.classList.add('room-tile-role--speaking');
      roleEl.textContent = '● SPEAKING';
    } else if (tile.role === 'observer') {
      roleEl.classList.add('room-tile-role--observer');
      roleEl.textContent = 'OBSERVER';
    } else if (tile.role === 'screen') {
      roleEl.classList.add('room-tile-role--screen');
      roleEl.textContent = 'SCREEN';
    } else if (tile.role === 'host') {
      roleEl.classList.add('room-tile-role--host');
      roleEl.textContent = 'HOST';
    } else {
      roleEl.textContent = 'CO-WORKING';
    }
    top.appendChild(roleEl);

    const metaEl = document.createElement('span');
    metaEl.className = 'room-tile-meta';
    metaEl.textContent = tile.meta;
    top.appendChild(metaEl);
    card.appendChild(top);

    const center = document.createElement('div');
    center.className = 'room-tile-center';

    const avatar = document.createElement('div');
    avatar.className = 'room-avatar';
    if (tile.speaking) {
      avatar.classList.add('room-avatar--speaking');
    } else if (tile.role === 'observer') {
      avatar.classList.add('room-avatar--observer');
    }
    avatar.textContent = initialsFor(tile.name);
    center.appendChild(avatar);
    card.appendChild(center);

    const bottom = document.createElement('div');
    bottom.className = 'room-tile-bottom';

    const nameEl = document.createElement('span');
    nameEl.className = 'room-tile-name';
    nameEl.textContent = tile.name;
    bottom.appendChild(nameEl);

    const mediaEl = document.createElement('span');
    mediaEl.className = 'room-tile-media';
    if (tile.muted) {
      mediaEl.classList.add('room-tile-media--muted');
    }
    if (tile.speaking && !tile.muted) {
      const dot = document.createElement('span');
      dot.className = 'room-speaking-dot';
      dot.setAttribute('aria-hidden', 'true');
      mediaEl.appendChild(dot);
    }
    const mediaLabel = document.createElement('span');
    mediaLabel.textContent = tile.mediaLabel;
    mediaEl.appendChild(mediaLabel);
    bottom.appendChild(mediaEl);
    card.appendChild(bottom);

    return card;
  }

  function renderStage() {
    const grid = byId('room-stage-grid');
    if (!grid) {
      return;
    }
    clearElement(grid);

    const tiles = [];
    const hostSpeaking =
      Boolean(state.room) && !state.peers.some((p) => isPeerSpeaking(p));
    const roomIngress = normalizeIngressMode(state.room && state.room.ingress) || 'funnel';

    tiles.push({
      id: 'local-host',
      name: 'Host (Local)',
      role: 'host',
      speaking: hostSpeaking,
      muted: false,
      meta: state.room ? `${roomIngress} · 1080p` : 'idle · 0 ports',
      mediaLabel: state.room ? 'mic open' : 'standby',
    });

    for (const peer of state.peers) {
      const role = peer.role || 'co-working';
      const muted = Boolean(peer.muted);
      const speaking = isPeerSpeaking(peer);
      tiles.push({
        id: peer.peer_id,
        name: peer.display_name || peer.peer_id,
        role,
        speaking,
        muted,
        meta: peer.stream_label || (role === 'observer' ? 'transcript' : role === 'screen' ? 'screen' : 'cam on'),
        mediaLabel: muted
          ? 'muted'
          : speaking
            ? 'speaking'
            : role === 'observer'
              ? 'listening'
              : role === 'screen'
                ? 'synced'
                : 'mic open',
      });
    }

    for (const tile of tiles) {
      grid.appendChild(buildStageTile(tile));
    }
  }

  function renderKnocks() {
    const stripEl = byId('card-knocks');
    const stripHead = stripEl ? stripEl.querySelector('.room-knock-strip-head') : null;
    const countPill = byId('knock-count-pill');
    const listEl = byId('knocks-list');

    const pending = state.knocks.filter((k) => !k.state || k.state === 'pending');
    if (pending.length === 0) {
      setPill(countPill, '0 pending', 'idle');
    }
    if (stripEl) {
      stripEl.classList.toggle('room-knock-strip--pending', pending.length > 0);
    }

    clearElement(listEl);
    setHidden(stripHead, pending.length > 0);

    const maxPeers = (state.room && state.room.max_peers) || DEFAULT_MAX_PEERS;
    const atCapacity = Boolean(state.room) && state.peers.length >= maxPeers;

    for (const knock of pending) {
      const card = document.createElement('div');
      card.className = 'room-knock-card';
      card.setAttribute('data-knock-id', knock.knock_id || knock.approval_id || knock.peer_id || '');

      const info = document.createElement('div');
      info.className = 'room-knock-info';

      const badge = document.createElement('span');
      badge.className = 'owo-pill owo-pill--working';
      badge.textContent = 'KNOCKING';
      info.appendChild(badge);

      const title = document.createElement('span');
      title.className = 'room-item-title';
      title.textContent = knock.display_name || knock.peer_id || 'Incoming Guest';
      info.appendChild(title);

      const meta = document.createElement('span');
      meta.className = 'room-item-sub';
      const parts = [];
      if (knock.peer_id) {
        parts.push(knock.peer_id);
      }
      if (knock.fingerprint) {
        parts.push(`fp: ${knock.fingerprint}`);
      }
      if (knock.user_agent) {
        parts.push(knock.user_agent);
      }
      meta.textContent = parts.join(' · ') || 'requests audio + view';
      info.appendChild(meta);
      card.appendChild(info);

      const actions = document.createElement('div');
      actions.className = 'room-knock-actions';

      const admitBtn = document.createElement('button');
      admitBtn.type = 'button';
      admitBtn.className = 'owo-btn owo-btn-primary';
      admitBtn.textContent = 'Admit';
      admitBtn.disabled = atCapacity || state.busy;
      admitBtn.addEventListener('click', () => {
        void handleApproveKnock(knock);
      });

      const denyBtn = document.createElement('button');
      denyBtn.type = 'button';
      denyBtn.className = 'owo-btn owo-btn-danger';
      denyBtn.textContent = 'Deny';
      denyBtn.disabled = state.busy;
      denyBtn.addEventListener('click', () => {
        void handleDenyKnock(knock);
      });

      actions.appendChild(admitBtn);
      actions.appendChild(denyBtn);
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
    setPill(countPill, `${state.peers.length}/${maxPeers}`, atCapacity ? 'alert' : state.peers.length > 0 ? 'happy' : 'idle');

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

      const rolePill = document.createElement('span');
      if (isPeerSpeaking(peer)) {
        rolePill.className = 'owo-pill owo-pill--happy';
        rolePill.textContent = 'SPEAKING';
      } else if (peer.role === 'observer') {
        rolePill.className = 'owo-pill owo-pill--idle';
        rolePill.textContent = 'OBSERVER';
      } else {
        rolePill.className = 'owo-pill owo-pill--working';
        rolePill.textContent = (peer.role || 'PEER').toUpperCase();
      }
      actions.appendChild(rolePill);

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

  function renderRecordings() {
    const syncPill = byId('recordings-sync-pill');
    const emptyEl = byId('recordings-empty');
    const listEl = byId('recordings-list');
    if (!listEl) {
      return;
    }

    if (syncPill) {
      setPill(
        syncPill,
        state.recording.speak_available ? 'OWO SPEAK SYNCED' : 'OWO SPEAK OFFLINE',
        state.recording.speak_available ? 'happy' : 'idle'
      );
    }

    clearElement(listEl);
    setHidden(emptyEl, state.recordings.length > 0);

    state.recordings.forEach((rec, index) => {
      const li = document.createElement('li');
      li.className = index === 0 ? 'room-item room-item--featured' : 'room-item';
      li.setAttribute('data-recording-id', rec.id || `rec-${index}`);

      const meta = document.createElement('div');
      meta.className = 'room-item-meta';

      const title = document.createElement('span');
      title.className = 'room-item-title';
      title.textContent = rec.title || `${rec.date || 'Session'} · ${rec.room_id || 'room'}`;
      meta.appendChild(title);

      const subParts = [];
      if (rec.duration) {
        subParts.push(rec.duration);
      }
      if (rec.participants) {
        subParts.push(rec.participants);
      }
      if (rec.transcript_status) {
        subParts.push(rec.transcript_status);
      }
      const sub = document.createElement('span');
      sub.className = 'room-item-sub';
      sub.textContent = subParts.join(' · ') || 'local recording';
      meta.appendChild(sub);

      const actions = document.createElement('div');
      actions.className = 'room-item-actions';

      const openBtn = document.createElement('button');
      openBtn.type = 'button';
      openBtn.className = index === 0 ? 'owo-btn owo-btn-primary' : 'owo-btn';
      openBtn.textContent = 'Open Transcript';
      const recLabel = rec.title || rec.id || `rec-${index}`;
      openBtn.addEventListener('click', () => {
        window.OwOUI.toast(`Transcript ready in OwO Speak (${recLabel})`, 'ok');
      });
      actions.appendChild(openBtn);

      li.appendChild(meta);
      li.appendChild(actions);
      listEl.appendChild(li);
    });
  }

  function renderAll() {
    renderTabs();
    renderBanners();
    renderRecordingPill();
    renderTopbarAndSession();
    renderStage();
    renderKnocks();
    renderPeers();
    renderTerminals();
    renderRecordings();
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
        resetDisconnectedState();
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
          elapsed_label: typeof recOut.value.elapsed_label === 'string' ? recOut.value.elapsed_label : '',
        };
        if (Array.isArray(recOut.value.recordings)) {
          state.recordings = recOut.value.recordings;
        }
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
      resetDisconnectedState();
      renderAll();
    } finally {
      if (seq === state.pollSeq) {
        state.pollInFlight = false;
      }
    }
  }

  // shortcut: device selection is display-only until owo-roomd/call-tab syncs preferred device IDs.
  async function populateMediaDevices() {
    const micSelect = byId('mic-select');
    const camSelect = byId('cam-select');
    if (
      !micSelect ||
      !camSelect ||
      typeof navigator === 'undefined' ||
      !navigator.mediaDevices ||
      typeof navigator.mediaDevices.enumerateDevices !== 'function'
    ) {
      return;
    }
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      const mics = devices.filter((d) => d.kind === 'audioinput' && d.label);
      const cams = devices.filter((d) => d.kind === 'videoinput' && d.label);
      if (mics.length > 0) {
        clearElement(micSelect);
        for (const mic of mics) {
          const opt = document.createElement('option');
          opt.value = mic.deviceId;
          opt.textContent = mic.label;
          micSelect.appendChild(opt);
        }
      }
      if (cams.length > 0) {
        clearElement(camSelect);
        for (const cam of cams) {
          const opt = document.createElement('option');
          opt.value = cam.deviceId;
          opt.textContent = cam.label;
          camSelect.appendChild(opt);
        }
      }
    } catch (_err) {
      // Retain default device options when media permissions are not yet granted.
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
        const tmp = document.createElement('textarea');
        tmp.value = link;
        tmp.className = 'room-sr-only';
        tmp.setAttribute('readonly', '');
        document.body.appendChild(tmp);
        tmp.select();
        const copied = document.execCommand('copy');
        tmp.remove();
        if (!copied) {
          throw new Error('copy command rejected');
        }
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
    for (const tabId of VALID_TABS) {
      const btn = byId(`tab-${tabId}`);
      if (!btn) {
        continue;
      }
      btn.addEventListener('click', () => {
        setActiveTab(tabId);
      });
      btn.addEventListener('keydown', (ev) => {
        const idx = VALID_TABS.indexOf(tabId);
        if (ev.key === 'ArrowRight') {
          ev.preventDefault();
          const next = VALID_TABS[(idx + 1) % VALID_TABS.length];
          setActiveTab(next);
          byId(`tab-${next}`).focus();
        } else if (ev.key === 'ArrowLeft') {
          ev.preventDefault();
          const prev = VALID_TABS[(idx - 1 + VALID_TABS.length) % VALID_TABS.length];
          setActiveTab(prev);
          byId(`tab-${prev}`).focus();
        } else if (ev.key === 'Home') {
          ev.preventDefault();
          setActiveTab(VALID_TABS[0]);
          byId(`tab-${VALID_TABS[0]}`).focus();
        } else if (ev.key === 'End') {
          ev.preventDefault();
          const last = VALID_TABS[VALID_TABS.length - 1];
          setActiveTab(last);
          byId(`tab-${last}`).focus();
        }
      });
    }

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
    byId('btn-stage-kill-switch').addEventListener('click', () => {
      void handleKillSwitch();
    });
    byId('btn-stage-start').addEventListener('click', () => {
      void handleStartRoom();
    });
    byId('btn-stage-stop').addEventListener('click', () => {
      void handleStopRoom();
    });
    byId('btn-stage-copy-link').addEventListener('click', () => {
      void handleCopyLink();
    });
    byId('btn-stage-open-call').addEventListener('click', () => {
      handleOpenCallTab();
    });
    // shortcut: #btn-toggle-mute and #btn-toggle-cam stay disabled until owo-roomd exposes mute_local RPC.
    byId('btn-stage-share-pane').addEventListener('click', () => {
      setActiveTab('people-settings');
      const input = byId('pane-id-input');
      if (input) {
        input.focus();
      }
    });
    byId('ingress-select').addEventListener('change', () => {
      renderTabs();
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
    if (window.OwOUI && typeof window.OwOUI.syncEmbeddedMode === 'function') {
      window.OwOUI.syncEmbeddedMode();
    }
    productBadge = window.OwOUI.mountProductBadge({
      slug: 'owo-room',
      name: 'OwO Room',
      iconBase: '/room/assets/product-icons/svg',
      state: 'idle',
    });
    wireEvents();
    renderAll();
    await loadInitialTheme();
    void populateMediaDevices();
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
