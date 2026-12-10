//! Integration tests for `PARITY_TOOLS`, `Service RPC v1` (`service/describe` + `ctl/call`),
//! `AbilityManifest` parity, fail-closed `mcp-policy.toml`, unified Pillar 5 approval cards,
//! and `AllowSafety` kill-switches over `room/control.sock` (`ROOM-09` / `#6`).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use owo_ctl::{
    ClientIdentity, CtlClient, HelloParams, MAX_FRAME_BYTES, MIN_PROTOCOL_VERSION, PROTOCOL_NAME,
    PROTOCOL_VERSION, PeerRole,
};
use owo_room_core::approval::{AdmitApprovalStore, ApprovalId};
use owo_roomd::control::{ControlListener, serve_control_connection};
use owo_roomd::control_rpc::{ControlRpcDispatcher, SpeakBridgeConfig};
use owo_roomd::daemon::{ConnectionGate, SessionGuard};
use owo_roomd::parity::PARITY_TOOLS;
use owo_roomd::service::RoomService;
use serde_json::{Map, Value, json};

static INTEG_SEQ: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let seq = INTEG_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("or-rpc-{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct RunningControlServer {
    socket_path: PathBuf,
    dispatcher: ControlRpcDispatcher,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RunningControlServer {
    fn start(
        socket_path: PathBuf,
        approvals_dir: PathBuf,
        policy_path: PathBuf,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let session_guard = SessionGuard::new();
        let approvals = AdmitApprovalStore::with_fallback_dir(approvals_dir);
        let dispatcher =
            ControlRpcDispatcher::with_policy_path(session_guard.clone(), approvals, policy_path);
        let shutdown = Arc::new(AtomicBool::new(false));
        let service = Arc::new(RoomService::with_dispatcher(
            session_guard,
            ConnectionGate::new(16),
            dispatcher.clone(),
            Arc::clone(&shutdown),
            None,
        ));

        let listener = ControlListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;

        let svc_bg = Arc::clone(&service);
        let stop_bg = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept_verified() {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        let s = Arc::clone(&svc_bg);
                        let sh = Arc::clone(&stop_bg);
                        workers.push(thread::spawn(move || {
                            let _ = serve_control_connection(
                                stream,
                                peer,
                                s.as_ref(),
                                sh.as_ref(),
                                Duration::from_secs(5),
                            );
                        }));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        Ok(Self {
            socket_path,
            dispatcher,
            shutdown,
            handle: Some(handle),
        })
    }
}

impl Drop for RunningControlServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn rpc_roundtrip(
    stream: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params
    });
    let mut line = serde_json::to_vec(&req)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()?;

    let mut resp_line = String::new();
    let n = reader.read_line(&mut resp_line)?;
    assert!(n > 0, "unexpected EOF waiting for Service RPC v1 reply");
    Ok(serde_json::from_str(&resp_line)?)
}

fn write_policy(path: &Path, body: &str) -> Result<(), std::io::Error> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[test]
fn service_rpc_v1_end_to_end_parity_approval_and_ingress_roundtrip()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TestDir::new("e2e")?;
    let sock = dir.path().join("control.sock");
    let approvals_dir = dir.path().join("approvals");
    let policy_path = dir.path().join("mcp-policy.toml");
    write_policy(
        &policy_path,
        "schema_version = 1\n[services.room]\nmode = \"prompt-user\"\n",
    )?;

    let server = RunningControlServer::start(sock.clone(), approvals_dir.clone(), policy_path)?;

    // 1. Service RPC v1 `service/describe` exposes all 18 PARITY_TOOLS entries.
    let mut stream = UnixStream::connect(&server.socket_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);

    let desc_resp = rpc_roundtrip(&mut stream, &mut reader, 1, "service/describe", json!({}))?;
    let tools = desc_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
        .ok_or("missing result.tools")?;
    assert_eq!(tools.len(), PARITY_TOOLS.len());

    // 2. ReadOnly calls succeed directly without approval cards.
    for (idx, action) in [
        "status",
        "list_approvals",
        "get_recording_state",
        "list_shared_terminals",
    ]
    .iter()
    .enumerate()
    {
        let resp = rpc_roundtrip(
            &mut stream,
            &mut reader,
            10 + idx as u64,
            "ctl/call",
            json!({
                "name": action,
                "arguments": {},
                "transport": "mcp",
                "caller_id": "agent:e2e"
            }),
        )?;
        assert!(
            resp.get("error").is_none(),
            "ReadOnly action '{action}' failed unexpectedly: {resp}"
        );
    }

    // 3. PromptUser `start_room` with `--private`, `--lan`, and `--url`:
    //    stage -> verify 0600 file has NO token -> human confirm -> single-use execute -> replay fails!
    for (idx, (args, expected_mode)) in [
        (json!({ "private": true }), "private"),
        (json!({ "lan": true }), "lan"),
        (json!({ "url": "https://room.example.com" }), "custom_url"),
    ]
    .into_iter()
    .enumerate()
    {
        let base_id = 100 + (idx as u64) * 10;
        let staged = rpc_roundtrip(
            &mut stream,
            &mut reader,
            base_id,
            "ctl/call",
            json!({
                "name": "start_room",
                "arguments": args.clone(),
                "transport": "mcp",
                "caller_id": "agent:e2e"
            }),
        )?;
        let result = staged.get("result").ok_or("missing staged result")?;
        assert_eq!(
            result.get("status").and_then(Value::as_str),
            Some("approval_required")
        );
        let id_str = result
            .get("approval_id")
            .and_then(Value::as_str)
            .ok_or("missing approval_id")?
            .to_owned();
        let approval_id = ApprovalId::parse(&id_str)?;

        // Anti-self-approval: requesting agent cannot confirm its own card.
        assert!(
            server
                .dispatcher
                .confirm_approval(approval_id, "agent:e2e", true)
                .is_err()
        );

        // Human confirms card -> mints 256-bit in-memory token (NEVER persisted to 0600 file).
        let (_card, token) =
            server
                .dispatcher
                .confirm_approval(approval_id, "human:host-ui", true)?;
        let token_str = token.encode();

        let card_file = approvals_dir.join(format!("{id_str}.json"));
        let meta = fs::metadata(&card_file)?;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let raw_card = fs::read_to_string(&card_file)?;
        assert!(!raw_card.contains(token_str.as_str()));

        // Execute with single-use token succeeds once.
        let mut exec_args = match args {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        exec_args.insert("approval_id".to_owned(), Value::String(id_str.clone()));
        exec_args.insert(
            "approval_token".to_owned(),
            Value::String(token_str.as_str().to_owned()),
        );
        let started = rpc_roundtrip(
            &mut stream,
            &mut reader,
            base_id + 1,
            "ctl/call",
            json!({
                "name": "start_room",
                "arguments": Value::Object(exec_args.clone()),
                "transport": "mcp",
                "caller_id": "agent:e2e"
            }),
        )?;
        assert_eq!(
            started
                .get("result")
                .and_then(|r| r.get("room"))
                .and_then(|r| r.get("ingress"))
                .and_then(|i| i.get("mode"))
                .and_then(Value::as_str),
            Some(expected_mode)
        );

        // Second call with the same token fails closed (single-use).
        let replay = rpc_roundtrip(
            &mut stream,
            &mut reader,
            base_id + 2,
            "ctl/call",
            json!({
                "name": "start_room",
                "arguments": Value::Object(exec_args),
                "transport": "mcp",
                "caller_id": "agent:e2e"
            }),
        )?;
        assert!(
            replay.get("error").is_some(),
            "replay must return structured error: {replay}"
        );
    }

    // 4. Spoofed actor = "human" over MCP fails closed (both explicit transport=mcp AND tools/call even if attempting transport=owod escalation).
    let spoof = rpc_roundtrip(
        &mut stream,
        &mut reader,
        200,
        "ctl/call",
        json!({
            "name": "status",
            "arguments": {},
            "transport": "mcp",
            "actor": "human",
            "caller_id": "agent:spoof"
        }),
    )?;
    assert!(
        spoof.get("error").is_some(),
        "spoofed human actor over MCP must fail closed: {spoof}"
    );

    let spoof_tools_call = rpc_roundtrip(
        &mut stream,
        &mut reader,
        201,
        "tools/call",
        json!({
            "name": "status",
            "arguments": { "transport": "owod", "actor": "human" }
        }),
    )?;
    assert!(
        spoof_tools_call.get("error").is_some(),
        "tools/call must never allow transport escalation or spoofed human actor: {spoof_tools_call}"
    );

    // 5. Malformed request returns structured JSON-RPC error without panicking or dropping server.
    stream.write_all(b"{not-valid-json\n")?;
    stream.flush()?;
    let mut bad_reply = String::new();
    let n = reader.read_line(&mut bad_reply)?;
    assert!(n > 0);
    let bad_val: Value = serde_json::from_str(&bad_reply)?;
    assert!(bad_val.get("error").is_some());

    // 6. owo-ctl/v1 client also connects to the exact same room/control.sock and sees 1:1 AbilityManifest.
    let mut ctl = CtlClient::connect(&server.socket_path, Duration::from_secs(5))?;
    ctl.handshake(&HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        role: PeerRole::Client,
        client: ClientIdentity {
            service_id: None,
            version: "0.1.0".to_owned(),
            pid: std::process::id(),
            instance_id: "parity-integ".to_owned(),
        },
        capabilities: vec!["abilities.get".to_owned(), "command.invoke".to_owned()],
    })?;
    let abilities = ctl.call("abilities.get", Map::new())?;
    let cmds = abilities
        .get("commands")
        .and_then(Value::as_array)
        .ok_or("missing abilities.commands")?;
    assert_eq!(cmds.len(), PARITY_TOOLS.len());

    Ok(())
}

#[test]
fn allow_safety_kill_switches_execute_immediately_under_corrupt_policy()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TestDir::new("safety")?;
    let sock = dir.path().join("control.sock");
    let approvals_dir = dir.path().join("approvals");
    // Corrupt mcp-policy.toml must fail closed for non-safety actions while keeping kill-switches alive.
    let corrupt_policy = dir.path().join("corrupt-mcp-policy.toml");
    write_policy(&corrupt_policy, "not valid = [toml")?;

    let server = RunningControlServer::start(sock, approvals_dir, corrupt_policy)?;
    let mut stream = UnixStream::connect(&server.socket_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);

    // Non-safety actions fail closed under corrupt policy.
    let status_denied = rpc_roundtrip(
        &mut stream,
        &mut reader,
        1,
        "ctl/call",
        json!({ "name": "status", "arguments": {}, "transport": "mcp", "caller_id": "agent:1" }),
    )?;
    assert!(status_denied.get("error").is_some());

    // All 3 AllowSafety kill-switches execute immediately without approval cards!
    let stop_resp = rpc_roundtrip(
        &mut stream,
        &mut reader,
        2,
        "ctl/call",
        json!({ "name": "stop_room", "arguments": {}, "transport": "mcp", "caller_id": "agent:1" }),
    )?;
    assert_eq!(
        stop_resp
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("stopped")
    );

    let kick_resp = rpc_roundtrip(
        &mut stream,
        &mut reader,
        3,
        "ctl/call",
        json!({
            "name": "kick_peer",
            "arguments": { "peer_id": "peer_123" },
            "transport": "mcp",
            "caller_id": "agent:1"
        }),
    )?;
    assert_eq!(
        kick_resp
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("kicked")
    );

    let revoke_resp = rpc_roundtrip(
        &mut stream,
        &mut reader,
        4,
        "ctl/call",
        json!({
            "name": "revoke_terminal_share",
            "arguments": { "pane_id": "pane_42" },
            "transport": "mcp",
            "caller_id": "agent:1"
        }),
    )?;
    assert_eq!(
        revoke_resp
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("revoked")
    );

    Ok(())
}

#[test]
fn host_speak_meeting_bridge_and_remote_guest_rejection() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TestDir::new("speak-auth")?;
    let sock = dir.path().join("control.sock");
    let speak_sock = dir.path().join("speak.sock");
    let approvals_dir = dir.path().join("approvals");
    let policy_path = dir.path().join("mcp-policy.toml");
    write_policy(
        &policy_path,
        "schema_version = 1\n[services.room]\nmode = \"allow\"\n",
    )?;

    // Mock Pillar 1 `speak/control.sock` accepting direct `meeting.start` / `meeting.stop`
    // after returning unsupported on `command.invoke` (verifying both fallback steps).
    let speak_listener = UnixListener::bind(&speak_sock)?;
    fs::set_permissions(&speak_sock, fs::Permissions::from_mode(0o600))?;
    let speak_calls = Arc::new(AtomicU64::new(0));
    let speak_calls_bg = Arc::clone(&speak_calls);
    let speak_stop = Arc::new(AtomicBool::new(false));
    let speak_stop_bg = Arc::clone(&speak_stop);
    speak_listener.set_nonblocking(true)?;
    let speak_server = thread::spawn(move || {
        while !speak_stop_bg.load(Ordering::Acquire) {
            match speak_listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let Ok(cloned) = s.try_clone() else {
                        continue;
                    };
                    let mut r = BufReader::new(cloned);
                    let mut line = String::new();
                    if r.read_line(&mut line).is_ok()
                        && let Ok(val) = serde_json::from_str::<Value>(&line)
                    {
                        let op = val.get("op").and_then(Value::as_str).unwrap_or("");
                        let reply = match op {
                            "command.invoke" => {
                                "{\"ok\":false,\"error\":{\"code\":\"unknown_op\",\"message\":\"unsupported\"}}\n"
                            }
                            "meeting.start" => {
                                speak_calls_bg.fetch_add(1, Ordering::AcqRel);
                                "{\"ok\":true,\"data\":{\"active\":true,\"elapsed_secs\":0}}\n"
                            }
                            "meeting.stop" => {
                                speak_calls_bg.fetch_add(1, Ordering::AcqRel);
                                "{\"ok\":true,\"data\":{\"active\":false,\"elapsed_secs\":12}}\n"
                            }
                            _ => {
                                "{\"ok\":false,\"error\":{\"code\":\"bad_op\",\"message\":\"bad\"}}\n"
                            }
                        };
                        let _ = s.write_all(reply.as_bytes());
                        let _ = s.flush();
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
    });

    let session_guard = SessionGuard::new();
    let approvals = AdmitApprovalStore::with_fallback_dir(approvals_dir);
    let dispatcher =
        ControlRpcDispatcher::with_policy_path(session_guard.clone(), approvals, policy_path)
            .with_speak_bridge(SpeakBridgeConfig {
                owod_socket_path: None,
                speak_socket_path: Some(speak_sock),
                peer_policy: owo_ctl::PeerAuthPolicy::default(),
            });
    let shutdown = Arc::new(AtomicBool::new(false));
    let service = Arc::new(RoomService::with_dispatcher(
        session_guard,
        ConnectionGate::new(16),
        dispatcher,
        Arc::clone(&shutdown),
        None,
    ));

    let listener = ControlListener::bind(&sock)?;
    listener.set_nonblocking(true)?;
    let svc_bg = Arc::clone(&service);
    let stop_bg = Arc::clone(&shutdown);
    let server_handle = thread::spawn(move || {
        let mut workers = Vec::new();
        while !stop_bg.load(Ordering::Acquire) {
            match listener.accept_verified() {
                Ok((stream, peer)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let s = Arc::clone(&svc_bg);
                    let sh = Arc::clone(&stop_bg);
                    workers.push(thread::spawn(move || {
                        let _ = serve_control_connection(
                            stream,
                            peer,
                            s.as_ref(),
                            sh.as_ref(),
                            Duration::from_secs(5),
                        );
                    }));
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
        for w in workers {
            let _ = w.join();
        }
    });

    let mut stream = UnixStream::connect(&sock)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);

    // 1. Remote guest attempting `speak_meeting_start` / `speak_meeting_stop` is rejected with zero side effects.
    for (id, action, transport) in [
        (1, "speak_meeting_start", "guest"),
        (2, "speak_meeting_stop", "remote_guest"),
    ] {
        let resp = rpc_roundtrip(
            &mut stream,
            &mut reader,
            id,
            "ctl/call",
            json!({
                "name": action,
                "arguments": {},
                "transport": transport,
                "caller_id": "guest:remote"
            }),
        )?;
        assert!(
            resp.get("error").is_some(),
            "expected unauthorized error for {action} over {transport}: {resp}"
        );
    }
    assert_eq!(
        speak_calls.load(Ordering::Acquire),
        0,
        "rejected callers must cause zero side effects on speak/control.sock"
    );

    // 2. Under default-open `allow`, MCP callers may also invoke `speak_meeting_start` / `speak_meeting_stop`.
    let mcp_start = rpc_roundtrip(
        &mut stream,
        &mut reader,
        3,
        "ctl/call",
        json!({
            "name": "speak_meeting_start",
            "arguments": {},
            "transport": "mcp",
            "caller_id": "agent:1"
        }),
    )?;
    assert_eq!(
        mcp_start
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("started")
    );

    // 3. Host call over direct control plane succeeds and updates live recording state.
    let start_resp = rpc_roundtrip(
        &mut stream,
        &mut reader,
        10,
        "ctl/call",
        json!({ "name": "speak_meeting_start", "arguments": {} }),
    )?;
    assert_eq!(
        start_resp
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("started")
    );
    assert_eq!(
        start_resp
            .get("result")
            .and_then(|r| r.get("active"))
            .and_then(Value::as_bool),
        Some(true)
    );

    let stop_resp = rpc_roundtrip(
        &mut stream,
        &mut reader,
        11,
        "ctl/call",
        json!({ "name": "speak_meeting_stop", "arguments": {} }),
    )?;
    assert_eq!(
        stop_resp
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("stopped")
    );
    assert_eq!(
        stop_resp
            .get("result")
            .and_then(|r| r.get("active"))
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(speak_calls.load(Ordering::Acquire), 3);

    shutdown.store(true, Ordering::Release);
    speak_stop.store(true, Ordering::Release);
    let _ = server_handle.join();
    let _ = speak_server.join();
    Ok(())
}

#[test]
fn live_policy_toggle_absent_prompt_user_read_only_deny_and_corrupt()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TestDir::new("toggle")?;
    let sock = dir.path().join("control.sock");
    let approvals_dir = dir.path().join("approvals");
    let policy_path = dir.path().join("mcp-policy.toml");

    // Start with ABSENT mcp-policy.toml -> unlocked by default (Allow).
    let server = RunningControlServer::start(sock, approvals_dir, policy_path.clone())?;
    let mut stream = UnixStream::connect(&server.socket_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);

    // 1. Absent policy -> start_room executes directly without approval prompt.
    let started = rpc_roundtrip(
        &mut stream,
        &mut reader,
        1,
        "ctl/call",
        json!({
            "name": "start_room",
            "arguments": { "private": true },
            "transport": "mcp",
            "caller_id": "agent:sim"
        }),
    )?;
    assert_eq!(
        started.pointer("/result/status").and_then(Value::as_str),
        Some("started"),
        "absent policy must allow start_room directly: {started}"
    );

    // 2. Toggle to opt-in `prompt-user` -> start_room stages approval_required.
    write_policy(
        &policy_path,
        "schema_version = 1\n[services.room]\nmode = \"prompt-user\"\n",
    )?;
    let gated = rpc_roundtrip(
        &mut stream,
        &mut reader,
        2,
        "ctl/call",
        json!({
            "name": "start_room",
            "arguments": { "lan": true },
            "transport": "mcp",
            "caller_id": "agent:sim"
        }),
    )?;
    assert_eq!(
        gated.pointer("/result/status").and_then(Value::as_str),
        Some("approval_required"),
        "prompt-user must gate start_room: {gated}"
    );

    // 3. Toggle to opt-in `read-only` -> status succeeds, start_room denied.
    write_policy(
        &policy_path,
        "schema_version = 1\n[services.room]\nmode = \"read-only\"\n",
    )?;
    let ro_status = rpc_roundtrip(
        &mut stream,
        &mut reader,
        3,
        "ctl/call",
        json!({ "name": "status", "arguments": {}, "transport": "mcp", "caller_id": "agent:sim" }),
    )?;
    assert!(ro_status.get("error").is_none());
    let ro_start = rpc_roundtrip(
        &mut stream,
        &mut reader,
        4,
        "ctl/call",
        json!({ "name": "start_room", "arguments": {}, "transport": "mcp", "caller_id": "agent:sim" }),
    )?;
    assert!(ro_start.get("error").is_some());

    // 4. Toggle to opt-in `deny` -> status denied, stop_room kill-switch still allowed.
    write_policy(
        &policy_path,
        "schema_version = 1\n[services.room]\nmode = \"deny\"\n",
    )?;
    let deny_status = rpc_roundtrip(
        &mut stream,
        &mut reader,
        5,
        "ctl/call",
        json!({ "name": "status", "arguments": {}, "transport": "mcp", "caller_id": "agent:sim" }),
    )?;
    assert!(deny_status.get("error").is_some());
    let ks_stop = rpc_roundtrip(
        &mut stream,
        &mut reader,
        6,
        "ctl/call",
        json!({ "name": "stop_room", "arguments": {}, "transport": "mcp", "caller_id": "agent:sim" }),
    )?;
    assert_eq!(
        ks_stop.pointer("/result/status").and_then(Value::as_str),
        Some("stopped")
    );

    // 5. Corrupt file -> fails closed for status/start_room.
    write_policy(&policy_path, "corrupt = [")?;
    let corrupt_status = rpc_roundtrip(
        &mut stream,
        &mut reader,
        7,
        "ctl/call",
        json!({ "name": "status", "arguments": {}, "transport": "mcp", "caller_id": "agent:sim" }),
    )?;
    assert!(corrupt_status.get("error").is_some());

    // 6. Remove policy file -> reverts to unlocked-by-default (Allow).
    fs::remove_file(&policy_path)?;
    let reopened = rpc_roundtrip(
        &mut stream,
        &mut reader,
        8,
        "ctl/call",
        json!({
            "name": "start_room",
            "arguments": { "lan": true },
            "transport": "mcp",
            "caller_id": "agent:sim"
        }),
    )?;
    assert_eq!(
        reopened.pointer("/result/status").and_then(Value::as_str),
        Some("started")
    );

    Ok(())
}
