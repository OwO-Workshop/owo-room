//! Tier 2 (Integration), Tier 3 (Sim churn), and Tier 4 (Boundary/Fuzz) tests for
//! `owo-room-server`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use owo_room_core::config::IngressMode;
use owo_room_core::lifecycle::RoomState;
use owo_room_core::token::RoomId;
use owo_room_server::heartbeat::{
    HeartbeatConfig, MAX_WS_MESSAGE_BYTES, WS_CLOSE_GOING_AWAY, WS_CLOSE_MESSAGE_TOO_BIG,
};
use owo_room_server::listener::{GUEST_CSP_HEADER, RoomServer, StartRoomParams};
use owo_room_server::rate_limit::{ClientIpPolicy, MAX_CONCURRENT_SOCKETS, RateLimitConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as ClientMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

async fn send_http_get(
    addr: SocketAddr,
    path: &str,
    extra_headers: &[(&str, &str)],
) -> Result<HttpResponse, Box<dyn std::error::Error + Send + Sync>> {
    let mut stream = TcpStream::connect(addr).await?;
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return Err(format!("malformed HTTP response: {text:?}").into());
    };
    let mut lines = head.lines();
    let Some(status_line) = lines.next() else {
        return Err("missing HTTP status line".into());
    };
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    Ok(HttpResponse {
        status,
        headers,
        body: body.to_owned(),
    })
}

async fn connect_ws(
    addr: SocketAddr,
    origin: Option<&str>,
    xff: Option<&str>,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let mut req = format!("ws://{addr}/ws").into_client_request()?;
    if let Some(o) = origin
        && let Ok(val) = HeaderValue::from_str(o)
    {
        req.headers_mut().insert("Origin", val);
    }
    if let Some(ip) = xff
        && let Ok(val) = HeaderValue::from_str(ip)
    {
        req.headers_mut().insert("X-Forwarded-For", val);
    }
    let (ws, _resp) = tokio_tungstenite::connect_async(req).await?;
    Ok(ws)
}

#[tokio::test]
async fn listener_zero_idle_ports_routes_headers_and_fast_teardown_1001() -> TestResult {
    let mut server = RoomServer::new();
    assert_eq!(server.state(), RoomState::Idle);
    assert!(server.local_addr().is_none());

    let expected_origin = "https://room.tail1234.ts.net";
    let mut params = StartRoomParams::loopback(3, IngressMode::Serve, expected_origin);
    params.rate_limit = RateLimitConfig {
        requests_per_window: 100,
        window: Duration::from_secs(60),
        burst: 100,
        max_tracked_ips: 4096,
    };

    let addr = server.start(params).await?;
    assert_eq!(server.state(), RoomState::Active);
    assert_eq!(server.local_addr(), Some(addr));
    assert!(addr.ip().is_loopback());

    let active_id = server
        .session()
        .ok_or("expected active session")?
        .room_id()
        .encode();

    // 1. /healthz
    let health = send_http_get(addr, "/healthz", &[]).await?;
    assert_eq!(health.status, 200);
    assert!(health.body.contains("\"status\":\"ok\""));
    assert_eq!(
        health
            .headers
            .get("content-security-policy")
            .map(String::as_str),
        Some(GUEST_CSP_HEADER)
    );
    assert_eq!(
        health.headers.get("referrer-policy").map(String::as_str),
        Some("no-referrer")
    );
    assert_eq!(
        health
            .headers
            .get("x-content-type-options")
            .map(String::as_str),
        Some("nosniff")
    );
    assert_eq!(
        health.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );

    // 2. /r/<active_id> -> 200, /r/<wrong_id> -> 404
    let spa_ok = send_http_get(addr, &format!("/r/{active_id}"), &[]).await?;
    assert_eq!(spa_ok.status, 200);
    assert!(spa_ok.body.contains("OwO Room"));
    assert_eq!(
        spa_ok.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );

    let wrong_id = RoomId::generate()?.encode();
    let spa_wrong = send_http_get(addr, &format!("/r/{wrong_id}"), &[]).await?;
    assert_eq!(spa_wrong.status, 404);

    let spa_bad = send_http_get(addr, "/r/not-valid-base64!!!", &[]).await?;
    assert_eq!(spa_bad.status, 404);

    // 3. Embedded static assets + traversal rejection
    let js = send_http_get(addr, "/assets/app.js", &[]).await?;
    assert_eq!(js.status, 200);
    assert!(js.body.contains("owoRoomReady"));
    assert_eq!(
        js.headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );

    let traversal = send_http_get(addr, "/assets/../Cargo.toml", &[]).await?;
    assert_eq!(traversal.status, 404);

    // 4. /ws Origin validation (CSWSH defense)
    let missing_origin = connect_ws(addr, None, None).await;
    assert!(missing_origin.is_err());

    let foreign_origin = connect_ws(addr, Some("https://evil.example"), None).await;
    assert!(foreign_origin.is_err());

    let mut valid_ws = connect_ws(addr, Some(expected_origin), None).await?;

    // 5. Teardown < 250ms, sends WS Close 1001, releases port back to Idle
    let stop_start = Instant::now();
    server.stop().await?;
    let elapsed = stop_start.elapsed();
    assert!(
        elapsed < Duration::from_millis(250),
        "teardown took {elapsed:?}, expected < 250ms"
    );
    assert_eq!(server.state(), RoomState::Idle);
    assert!(server.local_addr().is_none());

    // Connected WS client must receive Close 1001 (Going Away)
    let mut got_1001 = false;
    while let Ok(Some(frame)) =
        tokio::time::timeout(Duration::from_millis(200), valid_ws.next()).await
    {
        if let Ok(ClientMsg::Close(Some(cf))) = frame
            && u16::from(cf.code) == WS_CLOSE_GOING_AWAY
        {
            got_1001 = true;
            break;
        }
    }
    assert!(got_1001, "expected WebSocket Close 1001 on teardown");

    // Port must be unreachable after teardown
    assert!(TcpStream::connect(addr).await.is_err());
    Ok(())
}

#[tokio::test]
async fn rate_limit_live_429_retry_after_xff_loopback_vs_lan_and_33rd_socket() -> TestResult {
    let expected_origin = "https://room.tail1234.ts.net";

    // Part A: Loopback trusted proxy honors distinct X-Forwarded-For buckets
    let mut server = RoomServer::new();
    let addr = server
        .start(StartRoomParams::loopback(
            4,
            IngressMode::Funnel,
            expected_origin,
        ))
        .await?;

    for _ in 0..5 {
        let resp = send_http_get(addr, "/healthz", &[("X-Forwarded-For", "203.0.113.10")]).await?;
        assert_eq!(resp.status, 200);
    }
    let denied = send_http_get(addr, "/healthz", &[("X-Forwarded-For", "203.0.113.10")]).await?;
    assert_eq!(denied.status, 429);
    assert!(denied.headers.contains_key("retry-after"));

    // Distinct X-Forwarded-For IP succeeds immediately
    let other_ip = send_http_get(addr, "/healthz", &[("X-Forwarded-For", "203.0.113.11")]).await?;
    assert_eq!(other_ip.status, 200);

    // 32 concurrent WS sockets succeed (using distinct XFF IPs), 33rd is rejected with 429 + Retry-After
    let mut sockets = Vec::with_capacity(MAX_CONCURRENT_SOCKETS);
    for i in 0..MAX_CONCURRENT_SOCKETS {
        let ip = format!("198.51.100.{}", i + 1);
        let ws = connect_ws(addr, Some(expected_origin), Some(&ip)).await?;
        sockets.push(ws);
    }
    assert_eq!(server.active_sockets(), MAX_CONCURRENT_SOCKETS);

    let thirty_third =
        send_http_get(addr, "/healthz", &[("X-Forwarded-For", "198.51.100.200")]).await?;
    assert_eq!(thirty_third.status, 429);
    assert!(thirty_third.headers.contains_key("retry-after"));

    drop(sockets);
    server.stop().await?;

    // Part B: DirectPeerOnly (--lan policy) ignores X-Forwarded-For
    let mut lan_server = RoomServer::new();
    let mut lan_params = StartRoomParams::loopback(4, IngressMode::Serve, expected_origin);
    lan_params.client_ip_policy_override = Some(ClientIpPolicy::DirectPeerOnly);
    let lan_addr = lan_server.start(lan_params).await?;

    for i in 0..5 {
        let spoofed = format!("198.51.100.{}", i + 50);
        let resp = send_http_get(lan_addr, "/healthz", &[("X-Forwarded-For", &spoofed)]).await?;
        assert_eq!(resp.status, 200);
    }
    // 6th request with a brand-new X-Forwarded-For still hits the peer IP's exhausted bucket -> 429
    let lan_denied = send_http_get(
        lan_addr,
        "/healthz",
        &[("X-Forwarded-For", "198.51.100.99")],
    )
    .await?;
    assert_eq!(lan_denied.status, 429);
    assert!(lan_denied.headers.contains_key("retry-after"));

    lan_server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn heartbeat_ping_pong_keepalive_dead_peer_timeout_and_64kib_boundary() -> TestResult {
    let expected_origin = "https://room.tail1234.ts.net";
    let mut params = StartRoomParams::loopback(5, IngressMode::Serve, expected_origin);
    params.heartbeat = HeartbeatConfig {
        ping_interval: Duration::from_millis(45),
        pong_timeout: Duration::from_millis(90),
        max_message_bytes: MAX_WS_MESSAGE_BYTES,
    };
    params.rate_limit = RateLimitConfig {
        requests_per_window: 100,
        window: Duration::from_secs(60),
        burst: 100,
        max_tracked_ips: 4096,
    };

    let mut server = RoomServer::new();
    let addr = server.start(params).await?;

    // 1. Live client answering Pings stays connected across multiple cycles
    let mut live_ws = connect_ws(addr, Some(expected_origin), Some("203.0.113.1")).await?;
    let mut pongs_sent = 0usize;
    let deadline = Instant::now() + Duration::from_millis(220);
    while Instant::now() < deadline && pongs_sent < 2 {
        if let Ok(Some(Ok(ClientMsg::Ping(payload)))) =
            tokio::time::timeout(Duration::from_millis(120), live_ws.next()).await
        {
            live_ws.send(ClientMsg::Pong(payload)).await?;
            pongs_sent += 1;
        }
    }
    assert!(
        pongs_sent >= 2,
        "expected at least 2 server Pings, got {pongs_sent}"
    );

    // 2. Unresponsive client (does not poll/send Pong during ping_interval + pong_timeout)
    let mut dead_ws = connect_ws(addr, Some(expected_origin), Some("203.0.113.2")).await?;
    // Leave socket unread past ping_interval (45ms) + pong_timeout (90ms) so no Pong is sent.
    tokio::time::sleep(Duration::from_millis(220)).await;
    let mut saw_close = false;
    let dead_deadline = Instant::now() + Duration::from_millis(250);
    while Instant::now() < dead_deadline {
        match tokio::time::timeout(Duration::from_millis(100), dead_ws.next()).await {
            Ok(Some(Ok(ClientMsg::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => {
                saw_close = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    assert!(saw_close, "expected unresponsive peer to be disconnected");

    // 3. 64 KiB boundary: 64 KiB - 1 and 64 KiB allowed; 64 KiB + 1 closes with 1009
    let mut frame_ws = connect_ws(addr, Some(expected_origin), Some("203.0.113.3")).await?;
    frame_ws
        .send(ClientMsg::Binary(
            vec![0x41u8; MAX_WS_MESSAGE_BYTES - 1].into(),
        ))
        .await?;
    frame_ws
        .send(ClientMsg::Binary(vec![0x42u8; MAX_WS_MESSAGE_BYTES].into()))
        .await?;
    // Verify connection is still alive by sending a Ping and receiving Pong
    frame_ws
        .send(ClientMsg::Ping(b"alive".to_vec().into()))
        .await?;
    let mut got_pong = false;
    let pong_deadline = Instant::now() + Duration::from_millis(200);
    while Instant::now() < pong_deadline {
        if let Ok(Some(Ok(msg))) =
            tokio::time::timeout(Duration::from_millis(100), frame_ws.next()).await
        {
            if matches!(msg, ClientMsg::Pong(_)) {
                got_pong = true;
                break;
            }
            if let ClientMsg::Ping(p) = msg {
                frame_ws.send(ClientMsg::Pong(p)).await?;
            }
        }
    }
    assert!(got_pong, "64 KiB message should keep connection alive");

    // Send 64 KiB + 1 -> server must close with 1009 (Message Too Big)
    let _ = frame_ws
        .send(ClientMsg::Binary(
            vec![0x43u8; MAX_WS_MESSAGE_BYTES + 1].into(),
        ))
        .await;
    let mut got_1009 = false;
    let close_deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < close_deadline {
        match tokio::time::timeout(Duration::from_millis(100), frame_ws.next()).await {
            Ok(Some(Ok(ClientMsg::Close(Some(cf))))) => {
                if u16::from(cf.code) == WS_CLOSE_MESSAGE_TOO_BIG {
                    got_1009 = true;
                    break;
                }
            }
            Ok(None) | Ok(Some(Err(_))) => break,
            _ => {}
        }
    }
    assert!(got_1009, "expected Close 1009 for 64 KiB + 1 frame");

    drop(live_ws);
    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn sim_rapid_start_stop_churn_under_concurrent_and_stalled_clients() -> TestResult {
    let expected_origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();

    for cycle in 0..8usize {
        let mut params = StartRoomParams::loopback(5, IngressMode::Serve, expected_origin);
        params.rate_limit = RateLimitConfig {
            requests_per_window: 100,
            window: Duration::from_secs(60),
            burst: 100,
            max_tracked_ips: 4096,
        };
        let addr = server.start(params).await?;
        assert_eq!(server.state(), RoomState::Active);

        // Spawn 4 live WS clients + 2 stalled raw TCP sockets (partial HTTP request)
        let mut ws_clients = Vec::new();
        for i in 0..4usize {
            let ip = format!("203.0.113.{}", cycle * 10 + i + 1);
            if let Ok(ws) = connect_ws(addr, Some(expected_origin), Some(&ip)).await {
                ws_clients.push(ws);
            }
        }
        let mut stalled = Vec::new();
        for _ in 0..2 {
            if let Ok(mut raw) = TcpStream::connect(addr).await {
                let _ = raw.write_all(b"GET /healthz HTTP/1.1\r\n").await;
                stalled.push(raw);
            }
        }

        let stop_start = Instant::now();
        server.stop().await?;
        let elapsed = stop_start.elapsed();
        assert!(
            elapsed < Duration::from_millis(250),
            "cycle {cycle}: teardown took {elapsed:?} (>= 250ms)"
        );
        assert_eq!(server.state(), RoomState::Idle);
        assert!(server.local_addr().is_none());
        assert_eq!(server.active_sockets(), 0);
        assert!(TcpStream::connect(addr).await.is_err());

        drop(ws_clients);
        drop(stalled);
    }

    Ok(())
}
