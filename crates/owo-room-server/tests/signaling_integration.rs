//! Tier 2 (Integration), Tier 3 (Sim), and Tier 4 (Adversarial Fuzzing) tests for
//! `[ROOM-05]` knocking-room lobby, Pillar 5 `admit_peer` Micro-Approval Card gate,
//! 2–5 peer WebRTC mesh signaling relay, and instant `kick_peer` revocation.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use owo_room_core::approval::{
    ACTION_ADMIT_PEER, AdmitApprovalStore, AdmitPeerPayload, ApprovalCardState, ApprovalError,
    ApprovalId,
};
use owo_room_core::config::IngressMode;
use owo_room_core::peer::{
    DisplayName, HostSeatToken, MAX_LOBBY_WAITERS, MAX_PEERS, PeerError, PeerId, PeerRole,
    SessionToken,
};
use owo_room_core::token::{CapabilityToken, RoomId};
use owo_room_server::listener::{RoomServer, StartRoomParams};
use owo_room_server::rate_limit::RateLimitConfig;
use owo_room_server::signaling::{
    ClientMessage, DEFAULT_STUN_SERVERS, PeerLeaveReason, PeerSink, ServerMessage, SignalingError,
    SignalingHub, WS_CLOSE_ADMISSION_DENIED, WS_CLOSE_CAPACITY, WS_CLOSE_KICKED,
    WS_CLOSE_UNAUTHORIZED, resolve_ice_servers,
};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as ClientMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
type WsStream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

async fn connect_ws(
    addr: SocketAddr,
    origin: &str,
    xff: Option<&str>,
    user_agent: Option<&str>,
) -> Result<WsStream, Box<dyn std::error::Error + Send + Sync>> {
    let mut req = format!("ws://{addr}/ws").into_client_request()?;
    req.headers_mut()
        .insert("Origin", HeaderValue::from_str(origin)?);
    if let Some(ip) = xff {
        req.headers_mut()
            .insert("X-Forwarded-For", HeaderValue::from_str(ip)?);
    }
    if let Some(ua) = user_agent {
        req.headers_mut()
            .insert("User-Agent", HeaderValue::from_str(ua)?);
    }
    let (ws, _) = tokio_tungstenite::connect_async(req).await?;
    Ok(ws)
}

async fn send_json(ws: &mut WsStream, json: &str) -> TestResult {
    ws.send(ClientMsg::Text(json.to_owned().into())).await?;
    Ok(())
}

async fn recv_server_msg(
    ws: &mut WsStream,
) -> Result<(String, ServerMessage), Box<dyn std::error::Error + Send + Sync>> {
    let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await?
        .ok_or("unexpected EOF waiting for server message")??;
    match frame {
        ClientMsg::Text(text) => {
            let parsed: ServerMessage = serde_json::from_str(text.as_str())?;
            Ok((text.to_string(), parsed))
        }
        other => Err(format!("expected Text frame, got {other:?}").into()),
    }
}

async fn recv_close_code(
    ws: &mut WsStream,
) -> Result<u16, Box<dyn std::error::Error + Send + Sync>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(2), ws.next()).await? {
            Some(Ok(ClientMsg::Close(Some(frame)))) => return Ok(frame.code.into()),
            Some(Ok(ClientMsg::Ping(_) | ClientMsg::Pong(_))) => continue,
            Some(Ok(other)) => return Err(format!("expected Close frame, got {other:?}").into()),
            Some(Err(e)) => return Err(e.into()),
            None => return Err("stream closed without CloseFrame".into()),
        }
    }
    Err("timed out waiting for CloseFrame".into())
}

fn relaxed_params(max_peers: u8, origin: &str) -> StartRoomParams {
    let mut params = StartRoomParams::loopback(max_peers, IngressMode::Serve, origin);
    params.rate_limit = RateLimitConfig {
        requests_per_window: 500,
        window: Duration::from_secs(60),
        burst: 500,
        max_tracked_ips: 4096,
    };
    params.max_concurrent_sockets = 64;
    params
}

// ============================================================================
// Tier 2 — Integration Tests (Live WebSocket End-to-End)
// ============================================================================

#[tokio::test]
async fn full_ws_flow_host_join_invalid_knock_valid_knock_admit_and_5_peer_mesh_relay() -> TestResult
{
    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let addr = server.start(relaxed_params(5, origin)).await?;

    let hub = server.signaling().ok_or("missing signaling hub")?.clone();
    let host_token = server
        .host_seat_token()
        .ok_or("missing host seat token")?
        .encode();
    let cap_token = server
        .session()
        .ok_or("missing active session")?
        .secrets()
        .capability_token()
        .encode();

    // 1. Host Browser Tab joins directly using ephemeral HostSeatToken (no knock, no card)
    let mut host_ws = connect_ws(addr, origin, Some("127.0.0.1"), Some("OwO-Host/1.0")).await?;
    send_json(
        &mut host_ws,
        &format!(
            r#"{{"type":"host_join","host_seat_token":"{}","display_name":"Host"}}"#,
            host_token.as_str()
        ),
    )
    .await?;
    let (_, host_msg) = recv_server_msg(&mut host_ws).await?;
    let host_peer_id = match &host_msg {
        ServerMessage::Admitted {
            peer_id,
            session_token,
            ice_servers,
            peers,
        } => {
            assert!(!session_token.is_empty());
            assert_eq!(ice_servers[0].urls.len(), DEFAULT_STUN_SERVERS.len());
            assert!(peers.is_empty());
            *peer_id
        }
        other => return Err(format!("expected Host Admitted, got {other:?}").into()),
    };
    assert_eq!(hub.total_staged_approvals(), 0);
    assert!(hub.pending_knocks().is_empty());

    // 2. Guest Knock with invalid capability_token rejected BEFORE lobby/card allocation
    let mut bad_ws = connect_ws(addr, origin, Some("198.51.100.99"), Some("EvilBot/1.0")).await?;
    let wrong_cap = CapabilityToken::generate()?.encode();
    send_json(
        &mut bad_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Attacker"}}"#,
            wrong_cap.as_str()
        ),
    )
    .await?;
    assert_eq!(recv_close_code(&mut bad_ws).await?, WS_CLOSE_UNAUTHORIZED);
    assert_eq!(hub.total_staged_approvals(), 0);
    assert!(hub.pending_knocks().is_empty());

    // 3. Valid guest Knock -> LobbyWaiting with ZERO peer/ICE/SDP leak + card metadata check
    let mut guest1_ws = connect_ws(
        addr,
        origin,
        Some("203.0.113.10"),
        Some("Mozilla/5.0 (Macintosh) OwO-Test"),
    )
    .await?;
    send_json(
        &mut guest1_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Alice\u202E"}}"#,
            cap_token.as_str()
        ),
    )
    .await?;
    let (raw_lobby, lobby_msg) = recv_server_msg(&mut guest1_ws).await?;
    assert!(!raw_lobby.contains("peers"));
    assert!(!raw_lobby.contains("ice_servers"));
    assert!(!raw_lobby.contains("session_token"));
    assert!(!raw_lobby.contains("stun:"));
    assert!(!raw_lobby.contains(&host_peer_id.encode()));

    let (guest1_id, approval1_id) = match lobby_msg {
        ServerMessage::LobbyWaiting {
            peer_id,
            approval_id,
        } => (peer_id, approval_id),
        other => return Err(format!("expected LobbyWaiting, got {other:?}").into()),
    };

    let card1 = hub
        .approval_card(approval1_id)
        .ok_or("expected staged Pillar 5 card")?;
    assert_eq!(card1.state, ApprovalCardState::Pending);
    assert_eq!(
        card1.metadata.client_ip,
        Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)))
    );
    assert_eq!(
        card1.metadata.user_agent,
        "Mozilla/5.0 (Macintosh) OwO-Test"
    );
    assert_eq!(card1.metadata.display_name.as_deref(), Some("Alice"));

    // Knocking peer cannot send SignalOffer before admission
    send_json(
        &mut guest1_ws,
        &format!(
            r#"{{"type":"signal_offer","to":"{}","sdp":"v=0 pre-admit"}}"#,
            host_peer_id.encode()
        ),
    )
    .await?;
    let (_, pre_admit_err) = recv_server_msg(&mut guest1_ws).await?;
    assert!(matches!(
        pre_admit_err,
        ServerMessage::Error { ref code, .. } if code == "not_admitted"
    ));

    // 4. Pillar 5 approve -> Admitted + PeerJoined
    let admitted1 = hub.admit_peer(approval1_id, Instant::now())?;
    assert_eq!(admitted1, guest1_id);

    let (_, g1_admit) = recv_server_msg(&mut guest1_ws).await?;
    match &g1_admit {
        ServerMessage::Admitted {
            peer_id,
            session_token,
            ice_servers,
            peers,
        } => {
            assert_eq!(*peer_id, guest1_id);
            assert!(SessionToken::parse(session_token).is_ok());
            assert_eq!(ice_servers[0].urls[0], DEFAULT_STUN_SERVERS[0]);
            assert_eq!(peers.len(), 1);
            assert_eq!(peers[0].peer_id, host_peer_id);
            assert_eq!(peers[0].role, PeerRole::Host);
        }
        other => return Err(format!("expected guest1 Admitted, got {other:?}").into()),
    }

    let (_, host_joined1) = recv_server_msg(&mut host_ws).await?;
    match &host_joined1 {
        ServerMessage::PeerJoined { peer } => {
            assert_eq!(peer.peer_id, guest1_id);
            assert_eq!(peer.display_name, "Alice");
            assert_eq!(peer.role, PeerRole::Guest);
        }
        other => return Err(format!("expected PeerJoined on host, got {other:?}").into()),
    }

    // 5. Admit 3 more guests to reach full 5-peer mesh (1 host + 4 guests)
    let mut guest_sockets = vec![(guest1_id, guest1_ws)];
    for idx in 2..=4u8 {
        let mut ws = connect_ws(
            addr,
            origin,
            Some(&format!("203.0.113.{}", 10 + idx)),
            Some("OwO-Guest/1.0"),
        )
        .await?;
        send_json(
            &mut ws,
            &format!(
                r#"{{"type":"knock","capability_token":"{}","display_name":"Guest{idx}"}}"#,
                cap_token.as_str()
            ),
        )
        .await?;
        let (_, msg) = recv_server_msg(&mut ws).await?;
        let (pid, aid) = match msg {
            ServerMessage::LobbyWaiting {
                peer_id,
                approval_id,
            } => (peer_id, approval_id),
            other => return Err(format!("expected LobbyWaiting, got {other:?}").into()),
        };
        hub.admit_peer(aid, Instant::now())?;
        let (_, admit_msg) = recv_server_msg(&mut ws).await?;
        assert!(matches!(admit_msg, ServerMessage::Admitted { .. }));
        // Drain PeerJoined on host and prior guests
        let _ = recv_server_msg(&mut host_ws).await?;
        for (_, prior_ws) in &mut guest_sockets {
            let _ = recv_server_msg(prior_ws).await?;
        }
        guest_sockets.push((pid, ws));
    }
    assert_eq!(hub.admitted_peers().len(), MAX_PEERS);

    // 6. Verify SignalOffer / SignalAnswer / SignalIce relay with server-stamped `from`
    let (g4_id, ref mut g4_ws) = guest_sockets[3];
    send_json(
        g4_ws,
        &format!(
            r#"{{"type":"signal_offer","to":"{}","sdp":"v=0 offer-from-g4"}}"#,
            host_peer_id.encode()
        ),
    )
    .await?;
    let (_, relayed_offer) = recv_server_msg(&mut host_ws).await?;
    assert_eq!(
        relayed_offer,
        ServerMessage::SignalOffer {
            from: g4_id,
            sdp: "v=0 offer-from-g4".to_owned(),
        }
    );

    send_json(
        &mut host_ws,
        &format!(
            r#"{{"type":"signal_answer","to":"{}","sdp":"v=0 answer-from-host"}}"#,
            g4_id.encode()
        ),
    )
    .await?;
    let (_, relayed_answer) = recv_server_msg(g4_ws).await?;
    assert_eq!(
        relayed_answer,
        ServerMessage::SignalAnswer {
            from: host_peer_id,
            sdp: "v=0 answer-from-host".to_owned(),
        }
    );

    send_json(
        g4_ws,
        &format!(
            r#"{{"type":"signal_ice","to":"{}","candidate":"candidate:1 1 UDP","sdp_mid":"0","sdp_m_line_index":0}}"#,
            host_peer_id.encode()
        ),
    )
    .await?;
    let (_, relayed_ice) = recv_server_msg(&mut host_ws).await?;
    assert_eq!(
        relayed_ice,
        ServerMessage::SignalIce {
            from: g4_id,
            candidate: "candidate:1 1 UDP".to_owned(),
            sdp_mid: Some("0".to_owned()),
            sdp_m_line_index: Some(0),
        }
    );

    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn host_denial_closes_ws_4003_and_consumes_card_single_use() -> TestResult {
    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let addr = server.start(relaxed_params(5, origin)).await?;
    let hub = server.signaling().ok_or("missing hub")?.clone();
    let cap = server
        .session()
        .ok_or("missing session")?
        .secrets()
        .capability_token()
        .encode();

    let mut guest_ws = connect_ws(addr, origin, Some("203.0.113.55"), Some("Safari/17")).await?;
    send_json(
        &mut guest_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Uninvited"}}"#,
            cap.as_str()
        ),
    )
    .await?;
    let (_, msg) = recv_server_msg(&mut guest_ws).await?;
    let approval_id = match msg {
        ServerMessage::LobbyWaiting { approval_id, .. } => approval_id,
        other => return Err(format!("expected LobbyWaiting, got {other:?}").into()),
    };

    hub.deny_peer(approval_id, Instant::now())?;
    assert_eq!(
        recv_close_code(&mut guest_ws).await?,
        WS_CLOSE_ADMISSION_DENIED
    );

    // Single-use consumption: replay admit or deny fails closed
    assert!(matches!(
        hub.admit_peer(approval_id, Instant::now()),
        Err(SignalingError::Approval(ApprovalError::AlreadyConsumed {
            state: ApprovalCardState::Denied
        }))
    ));
    assert!(matches!(
        hub.deny_peer(approval_id, Instant::now()),
        Err(SignalingError::Approval(ApprovalError::AlreadyConsumed {
            state: ApprovalCardState::Denied
        }))
    ));

    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn kick_peer_closes_ws_4008_broadcasts_peer_left_and_rejects_revoked_token() -> TestResult {
    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let addr = server.start(relaxed_params(5, origin)).await?;
    let hub = server.signaling().ok_or("missing hub")?.clone();
    let host_token = server
        .host_seat_token()
        .ok_or("missing host token")?
        .encode();
    let cap = server
        .session()
        .ok_or("missing session")?
        .secrets()
        .capability_token()
        .encode();

    // Host joins
    let mut host_ws = connect_ws(addr, origin, Some("127.0.0.1"), None).await?;
    send_json(
        &mut host_ws,
        &format!(
            r#"{{"type":"host_join","host_seat_token":"{}","display_name":"Host"}}"#,
            host_token.as_str()
        ),
    )
    .await?;
    let _ = recv_server_msg(&mut host_ws).await?;

    // Guest joins & gets admitted
    let mut guest_ws = connect_ws(addr, origin, Some("203.0.113.77"), None).await?;
    send_json(
        &mut guest_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Bob"}}"#,
            cap.as_str()
        ),
    )
    .await?;
    let (_, msg) = recv_server_msg(&mut guest_ws).await?;
    let (guest_id, aid) = match msg {
        ServerMessage::LobbyWaiting {
            peer_id,
            approval_id,
        } => (peer_id, approval_id),
        other => return Err(format!("expected LobbyWaiting, got {other:?}").into()),
    };
    hub.admit_peer(aid, Instant::now())?;
    let (_, admit_msg) = recv_server_msg(&mut guest_ws).await?;
    let revoked_token_str = match &admit_msg {
        ServerMessage::Admitted { session_token, .. } => session_token.clone(),
        other => return Err(format!("expected Admitted, got {other:?}").into()),
    };
    let _ = recv_server_msg(&mut host_ws).await?;

    let parsed_tok = SessionToken::parse(&revoked_token_str)?;
    assert!(hub.verify_active_session_token(guest_id, &parsed_tok));

    // Kick guest -> WS Close 4008 + PeerLeft to host + token revoked
    hub.kick_peer(guest_id)?;
    assert_eq!(recv_close_code(&mut guest_ws).await?, WS_CLOSE_KICKED);
    assert!(hub.is_session_token_revoked(&parsed_tok));
    assert!(!hub.verify_active_session_token(guest_id, &parsed_tok));

    let (_, left_msg) = recv_server_msg(&mut host_ws).await?;
    assert_eq!(
        left_msg,
        ServerMessage::PeerLeft {
            peer_id: guest_id,
            reason: PeerLeaveReason::Kicked,
        }
    );

    // Reconnect attempt with revoked session_token rejected with Close 4008
    let mut reconnect_ws = connect_ws(addr, origin, Some("203.0.113.77"), None).await?;
    send_json(
        &mut reconnect_ws,
        &format!(r#"{{"type":"resume","session_token":"{revoked_token_str}"}}"#),
    )
    .await?;
    assert_eq!(recv_close_code(&mut reconnect_ws).await?, WS_CLOSE_KICKED);

    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn lobby_overflow_17th_waiter_and_room_full_6th_peer_rejected() -> TestResult {
    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let addr = server.start(relaxed_params(5, origin)).await?;
    let hub = server.signaling().ok_or("missing hub")?.clone();
    let host_token = server
        .host_seat_token()
        .ok_or("missing host token")?
        .encode();
    let cap = server
        .session()
        .ok_or("missing session")?
        .secrets()
        .capability_token()
        .encode();

    // Fill lobby with 16 knocking waiters
    let mut waiters = Vec::with_capacity(MAX_LOBBY_WAITERS);
    let mut approval_ids = Vec::with_capacity(MAX_LOBBY_WAITERS);
    for idx in 0..MAX_LOBBY_WAITERS {
        let mut ws = connect_ws(addr, origin, Some("203.0.113.20"), None).await?;
        send_json(
            &mut ws,
            &format!(
                r#"{{"type":"knock","capability_token":"{}","display_name":"W{idx}"}}"#,
                cap.as_str()
            ),
        )
        .await?;
        let (_, msg) = recv_server_msg(&mut ws).await?;
        match msg {
            ServerMessage::LobbyWaiting { approval_id, .. } => approval_ids.push(approval_id),
            other => return Err(format!("expected LobbyWaiting, got {other:?}").into()),
        }
        waiters.push(ws);
    }
    assert_eq!(hub.pending_knocks().len(), MAX_LOBBY_WAITERS);

    // 17th waiter rejected with Close 4009
    let mut waiter17 = connect_ws(addr, origin, Some("203.0.113.21"), None).await?;
    send_json(
        &mut waiter17,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Overflow"}}"#,
            cap.as_str()
        ),
    )
    .await?;
    assert_eq!(recv_close_code(&mut waiter17).await?, WS_CLOSE_CAPACITY);
    assert_eq!(hub.pending_knocks().len(), MAX_LOBBY_WAITERS);

    // Host joins + admit 4 waiters = 5 admitted peers
    let mut host_ws = connect_ws(addr, origin, Some("127.0.0.1"), None).await?;
    send_json(
        &mut host_ws,
        &format!(
            r#"{{"type":"host_join","host_seat_token":"{}","display_name":"Host"}}"#,
            host_token.as_str()
        ),
    )
    .await?;
    let _ = recv_server_msg(&mut host_ws).await?;

    for aid in &approval_ids[0..4] {
        hub.admit_peer(*aid, Instant::now())?;
    }
    assert_eq!(hub.admitted_peers().len(), MAX_PEERS);

    // Attempting to admit 5th guest (6th total peer) rejected with RoomFull
    assert!(matches!(
        hub.admit_peer(approval_ids[4], Instant::now()),
        Err(SignalingError::Peer(PeerError::RoomFull {
            current: 5,
            limit: 5
        }))
    ));
    assert_eq!(hub.admitted_peers().len(), MAX_PEERS);

    server.stop().await?;
    Ok(())
}

// ============================================================================
// Tier 3 — Deterministic Multi-Peer Concurrent Simulation
// ============================================================================

#[test]
fn sim_concurrent_5_admitted_16_knocking_flood_interleaved_lifecycle() -> TestResult {
    let room_id = RoomId::generate()?;
    let cap = CapabilityToken::generate()?;
    let host_tok = HostSeatToken::generate()?;
    let hub = SignalingHub::new(
        room_id,
        cap.clone(),
        host_tok.clone(),
        5,
        resolve_ice_servers(None, &[]),
        AdmitApprovalStore::new(),
    );
    let t0 = Instant::now();
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));

    // Host seat joins directly
    let (host_sink, mut host_rx, _host_close_rx) = PeerSink::channel();
    let mut host_peer = None;
    assert!(!hub.handle_client_message(
        &mut host_peer,
        ClientMessage::HostJoin {
            host_seat_token: host_tok.encode().as_str().to_owned(),
            display_name: "SimHost".to_owned(),
        },
        ip,
        Some("SimHost/1.0"),
        &host_sink,
        t0,
    ));
    let host_id = host_peer.ok_or("host not joined")?;
    let _ = host_rx.try_recv();

    // Flood 50 invalid-token knocks -> 0 cards staged, 0 lobby slots
    for i in 0..50u32 {
        let (sink, _rx, close_rx) = PeerSink::channel();
        let mut peer = None;
        let bad_cap = CapabilityToken::generate()?.encode();
        assert!(hub.handle_client_message(
            &mut peer,
            ClientMessage::Knock {
                capability_token: bad_cap.as_str().to_owned(),
                display_name: format!("Flood{i}"),
            },
            ip,
            Some("FloodBot/1.0"),
            &sink,
            t0,
        ));
        assert_eq!(
            close_rx.borrow().map(|(c, _)| c),
            Some(WS_CLOSE_UNAUTHORIZED)
        );
    }
    assert_eq!(hub.total_staged_approvals(), 0);
    assert!(hub.pending_knocks().is_empty());

    // Queue 16 valid knocking waiters
    let mut waiters = Vec::with_capacity(MAX_LOBBY_WAITERS);
    for i in 0..MAX_LOBBY_WAITERS {
        let (sink, mut rx, close_rx) = PeerSink::channel();
        let mut peer = None;
        assert!(!hub.handle_client_message(
            &mut peer,
            ClientMessage::Knock {
                capability_token: cap.encode().as_str().to_owned(),
                display_name: format!("Waiter{i}"),
            },
            ip,
            Some("SimGuest/1.0"),
            &sink,
            t0,
        ));
        let Ok(ServerMessage::LobbyWaiting {
            peer_id,
            approval_id,
        }) = rx.try_recv()
        else {
            return Err("expected LobbyWaiting".into());
        };
        waiters.push((peer_id, approval_id, sink, rx, close_rx));
    }
    assert_eq!(hub.pending_knocks().len(), MAX_LOBBY_WAITERS);

    // Admit 4 guests -> reaches MAX_PEERS = 5
    for waiter in waiters.iter().take(4) {
        hub.admit_peer(waiter.1, t0 + Duration::from_secs(1))?;
    }
    assert_eq!(hub.admitted_peers().len(), MAX_PEERS);

    // Deny waiters 4..8 -> Close 4003 even if a peer floods its own outbound data queue
    for _ in 0..100 {
        waiters[4].2.send(ServerMessage::Error {
            code: "flood".to_owned(),
            message: "fill data queue".to_owned(),
        });
    }
    for waiter in waiters.iter().take(8).skip(4) {
        hub.deny_peer(waiter.1, t0 + Duration::from_secs(2))?;
        assert_eq!(
            waiter.4.borrow().map(|(c, _)| c),
            Some(WS_CLOSE_ADMISSION_DENIED)
        );
    }

    // Mid-handshake kick of admitted guest 0 -> Close 4008, then room has 4 admitted peers
    let kicked_id = waiters[0].0;
    hub.kick_peer(kicked_id)?;
    assert_eq!(waiters[0].4.borrow().map(|(c, _)| c), Some(WS_CLOSE_KICKED));
    assert_eq!(hub.admitted_peers().len(), 4);

    // Kicked guest attempting to relay SignalOffer is blocked with Close 4008
    let mut kicked_opt = Some(kicked_id);
    assert!(hub.handle_client_message(
        &mut kicked_opt,
        ClientMessage::SignalOffer {
            to: host_id.encode(),
            sdp: "v=0 post-kick".to_owned(),
        },
        ip,
        None,
        &waiters[0].2,
        t0 + Duration::from_secs(3),
    ));

    // Disconnecting a knocking waiter consumes its approval card (never returns PayloadMismatch)
    let disc_waiter_id = waiters[8].0;
    let disc_approval_id = waiters[8].1;
    hub.on_disconnect(disc_waiter_id);
    assert!(matches!(
        hub.admit_peer(disc_approval_id, t0 + Duration::from_secs(4)),
        Err(SignalingError::Approval(ApprovalError::AlreadyConsumed {
            state: ApprovalCardState::Denied
        }))
    ));

    // Expire remaining knocking waiters 9..16 via handle_knock at t0 + 120s -> auto-reclaimed!
    let (fresh_sink, mut fresh_rx, _fresh_close) = PeerSink::channel();
    let mut fresh_peer = None;
    assert!(!hub.handle_client_message(
        &mut fresh_peer,
        ClientMessage::Knock {
            capability_token: cap.encode().as_str().to_owned(),
            display_name: "FreshAfterExpiry".to_owned(),
        },
        ip,
        Some("SimGuest/2.0"),
        &fresh_sink,
        t0 + Duration::from_secs(120),
    ));
    assert!(matches!(
        fresh_rx.try_recv(),
        Ok(ServerMessage::LobbyWaiting { .. })
    ));
    for waiter in waiters.iter().take(16).skip(9) {
        assert_eq!(
            waiter.4.borrow().map(|(c, _)| c),
            Some(WS_CLOSE_ADMISSION_DENIED)
        );
    }
    assert_eq!(hub.pending_knocks().len(), 1);

    // Disconnect admitted guest 1 -> leaves 3 admitted peers
    hub.on_disconnect(waiters[1].0);
    assert_eq!(hub.admitted_peers().len(), 3);
    Ok(())
}

// ============================================================================
// Tier 4 — Adversarial Signaling & Approval Fuzzing
// ============================================================================

#[test]
fn fuzz_adversarial_signaling_and_approval_boundaries() -> TestResult {
    let room_id = RoomId::generate()?;
    let cap = CapabilityToken::generate()?;
    let host_tok = HostSeatToken::generate()?;
    let mut store = AdmitApprovalStore::new();
    let now = Instant::now();
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42));

    // 1. Tampered BLAKE3 payload & hostile User-Agent fuzzing
    let peer = PeerId::generate()?;
    let name = DisplayName::parse("ValidPeer")?;
    let hostile_ua = format!(
        "Evil\r\nX-Inject: 1\0\u{202E}\u{2066}{}",
        "A".repeat(10_000)
    );
    let card = store.stage_admit_peer(room_id, peer, &name, ip, Some(&hostile_ua), now)?;
    assert!(!card.metadata.user_agent.contains('\r'));
    assert!(!card.metadata.user_agent.contains('\n'));
    assert!(!card.metadata.user_agent.contains('\0'));
    assert!(!card.metadata.user_agent.contains('\u{202E}'));
    assert!(card.metadata.user_agent.chars().count() <= 256);

    let tampered_payload =
        AdmitPeerPayload::new(room_id, PeerId::generate()?, &name, ip).to_canonical_bytes()?;
    assert!(matches!(
        store.approve(card.approval_id, ACTION_ADMIT_PEER, &tampered_payload, now),
        Err(ApprovalError::PayloadMismatch)
    ));

    // 2. Forged HostSeatToken rejected without consuming host seat
    let hub = SignalingHub::new(
        room_id,
        cap,
        host_tok.clone(),
        5,
        resolve_ice_servers(None, &[]),
        AdmitApprovalStore::new(),
    );
    for _ in 0..25 {
        let forged = HostSeatToken::generate()?.encode();
        let (sink, _rx, close_rx) = PeerSink::channel();
        let mut conn = None;
        assert!(hub.handle_client_message(
            &mut conn,
            ClientMessage::HostJoin {
                host_seat_token: forged.as_str().to_owned(),
                display_name: "FakeHost".to_owned(),
            },
            ip,
            None,
            &sink,
            now,
        ));
        assert_eq!(
            close_rx.borrow().map(|(c, _)| c),
            Some(WS_CLOSE_UNAUTHORIZED)
        );
    }
    assert!(hub.admitted_peers().is_empty());

    // 3. Deterministic PRNG fuzzing (2,000 hostile JSON & display-name inputs, zero panics)
    let mut rng: u64 = 0x524F_4F4D_3035_F022;
    let mut next_u64 = || {
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    let chars: &[char] = &[
        '{', '}', '"', ':', ',', '[', ']', 'a', 'b', 't', 'y', 'p', 'e', 'f', 'r', 'o', 'm', ' ',
        '\n', '\r', '\0', '\u{202E}', '\u{2066}', '\u{200F}', '\\',
    ];
    for _ in 0..2_000 {
        let len = (next_u64() as usize) % 180;
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            s.push(chars[(next_u64() as usize) % chars.len()]);
        }
        let _ = serde_json::from_str::<ClientMessage>(&s);
        let _ = DisplayName::parse(&s);
        let _ = PeerId::parse(&s);
        let _ = ApprovalId::parse(&s);
    }

    Ok(())
}
