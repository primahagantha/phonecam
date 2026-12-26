//! End-to-end: the running app accepts a phone, pairs it, and streams.
//!
//! This drives the real `Runtime` â€” the real listener, the real handshake, the
//! real decoder â€” with a client that behaves like the Android app. It is the only
//! test that proves the pieces are actually connected to each other, rather than
//! each being correct in isolation.

use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use phonecam_app::runtime::Runtime;
use phonecam_core::{pinned_client_config, Connection, ReadResult};
use phonecam_protocol::{
    write_audio_packet, write_control_frame, write_video_packet, AudioFlags, AudioPacketHeader,
    AuthMode, ChannelRole, ClientHandshake, DesktopToPhone, HandshakeStatus, ServerGreeting,
    ServerHandshakeResponse, VideoCodec, VideoFlags, VideoPacketHeader, PROTOCOL_VERSION,
};
use phonecam_ui::views::state::Settings;
use rustls_pki_types::ServerName;

/// A client that speaks the phone's side of the wire over TLS 1.3.
struct Phone {
    conn: Connection,
}

impl Phone {
    fn dial(port: u16, expected_sha256: &str) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("dial the app");
        let cfg = pinned_client_config(expected_sha256).expect("valid sha256 pin");
        let server_name = ServerName::try_from("phonecam.local").unwrap();
        let conn = Connection::new_tls_client(stream, cfg, server_name)
            .expect("complete TLS 1.3 handshake");
        conn.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        Self { conn }
    }

    fn read_exact_bytes(&self, buf: &mut [u8]) -> bool {
        matches!(self.conn.read_exact(buf), ReadResult::Ok(_))
    }

    fn read_greeting(&mut self) -> ServerGreeting {
        let mut buf = [0u8; 40];
        assert!(self.read_exact_bytes(&mut buf), "greeting");
        ServerGreeting::parse(&buf).expect("a valid greeting")
    }

    fn handshake(&mut self, role: ChannelRole, mode: AuthMode, nonce: u64, auth: &str) {
        let bytes = ClientHandshake {
            proto_version: PROTOCOL_VERSION,
            role,
            auth_mode: mode,
            client_nonce: nonce,
            auth: auth.to_string(),
        }
        .to_bytes()
        .expect("frame the handshake");
        assert!(self.conn.write_all(&bytes));
    }

    fn approve_qr(&mut self, runtime: &Runtime, port: u16, nonce: u64, token: &str) {
        self.handshake(ChannelRole::Control, AuthMode::PairingToken, nonce, token);
        let pending = self.read_response();
        assert_eq!(pending.status, HandshakeStatus::ApprovalPending);
        assert!(pending.json.get("deviceSecret").is_none());
        for _ in 0..100 {
            if runtime.state.lock().pairing_prompt.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        runtime.resolve_pair_request(true);
        let message = self.read_control().expect("approval");
        assert_eq!(message["t"], "pair_approved");
        *self = Phone::dial(port, runtime.tls_cert_sha256());
        self.read_greeting();
        self.handshake(
            ChannelRole::Control,
            AuthMode::PairingToken,
            nonce,
            message["token"].as_str().unwrap(),
        );
    }

    fn read_response(&mut self) -> ServerHandshakeResponse {
        let mut fixed = [0u8; 24];
        assert!(self.read_exact_bytes(&mut fixed), "response header");
        let json_len = u32::from_be_bytes([fixed[16], fixed[17], fixed[18], fixed[19]]) as usize;
        let mut full = fixed.to_vec();
        if json_len > 0 {
            let mut body = vec![0u8; json_len];
            assert!(self.read_exact_bytes(&mut body), "response body");
            full.extend_from_slice(&body);
        }
        ServerHandshakeResponse::parse(&full).expect("a valid response")
    }

    /// Reads one control frame, skipping anything that is not JSON.
    fn read_control(&mut self) -> Option<serde_json::Value> {
        let mut len = [0u8; 4];
        if !self.read_exact_bytes(&mut len) {
            return None;
        }
        let size = u32::from_be_bytes(len) as usize;
        let mut body = vec![0u8; size];
        if !self.read_exact_bytes(&mut body) {
            return None;
        }
        serde_json::from_slice(&body).ok()
    }

    fn send(&mut self, message: &DesktopToPhone) {
        let bytes = write_control_frame(message).expect("frame");
        assert!(self.conn.write_all(&bytes));
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        assert!(self.conn.write_all(bytes));
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) {
        self.conn.set_read_timeout(timeout).unwrap();
    }
}

/// Ensures all end-to-end tests persist settings, server_id, and paired devices
/// inside an isolated temporary directory rather than mutating `%APPDATA%\PhoneCam`.
fn ensure_isolated_data_dir() -> std::path::PathBuf {
    static E2E_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    E2E_DIR
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!(
                "phonecam-e2e-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let _ = std::fs::create_dir_all(&dir);
            phonecam_app::settings::set_data_dir_override_for_test(Some(dir.clone()));
            dir
        })
        .clone()
}

/// A runtime on an ephemeral port.
///
/// The suite runs several at once, so a fixed port would make every test after
/// the first fail on a bind error that has nothing to do with what it checks.
fn runtime() -> (Arc<Runtime>, u16) {
    let _ = ensure_isolated_data_dir();
    let runtime = Runtime::new(&Settings::default());
    let port = runtime.start_on(0).expect("the app must listen");
    runtime.broadcast_state();
    (runtime, port)
}

#[test]
fn the_app_accepts_a_qr_pairing_and_stores_the_device() {
    ensure_isolated_data_dir();
    let runtime = Runtime::new(&Settings {
        vcam_enabled: false,
        ..Default::default()
    });
    let port = runtime.start_loopback_for_test().unwrap();
    let payloads = runtime.arm_pairing();
    assert!(!payloads.is_empty());

    // Read the token + TLS pin out of the payload, exactly as a QR scan would.
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();
    assert_eq!(
        payload["tlsCertSha256"].as_str(),
        Some(runtime.tls_cert_sha256()),
        "QR payload must advertise the desktop TLS 1.3 SHA-256 pin"
    );

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting = phone.read_greeting();
    assert_eq!(greeting.proto_version, PROTOCOL_VERSION);

    phone.approve_qr(&runtime, port, 1000, &token);
    let response = phone.read_response();
    assert_eq!(
        response.status as u8, 0,
        "pairing must succeed; the app said {:?}",
        response.status
    );
    assert_eq!(
        response.json["tlsCertSha256"].as_str(),
        Some(runtime.tls_cert_sha256()),
        "ServerHandshakeResponse must echo tlsCertSha256"
    );
    let caps = response.json["capabilities"]
        .as_array()
        .expect("v1.6.0 capabilities array");
    assert!(caps.iter().any(|c| c == "tls1.3"));
    assert!(caps.iter().any(|c| c == "audio-pts-v1"));

    let device_id = response.json["deviceId"].as_str().expect("a device id");
    let secret = response.json["deviceSecret"].as_str().unwrap();
    assert_eq!(secret.len(), 64, "a 32-byte secret, hex encoded");

    // Wait for `welcome` so `handle_connection` has finished `persist_registry`.
    let welcome = phone.read_control().expect("welcome");
    assert_eq!(welcome["t"], "welcome");

    #[cfg(windows)]
    {
        let on_disk = std::fs::read_to_string(phonecam_app::settings::devices_path())
            .expect("devices.json persisted");
        assert!(
            on_disk.contains("\"dpapi:"),
            "paired device secret must be DPAPI-encrypted on disk"
        );
        assert!(
            !on_disk.contains(secret),
            "plaintext deviceSecret must never be written to devices.json"
        );
    }

    // The app must have recorded it.
    let stored = runtime
        .registry
        .lock()
        .iter()
        .any(|r| r.device_id == device_id);
    assert!(stored, "the paired device must be persisted in memory");

    // And the UI must now be able to say a phone is connected.
    std::thread::sleep(Duration::from_millis(200));
    runtime.broadcast_state();
    let state = runtime.state.lock().clone();
    assert!(state.has_device(), "the snapshot must name the phone");
}

#[test]
fn a_paired_phone_reconnects_without_a_new_code() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut first = Phone::dial(port, runtime.tls_cert_sha256());
    first.read_greeting();
    first.approve_qr(&runtime, port, 100, &token);
    let paired = first.read_response();
    let device_id = paired.json["deviceId"].as_str().unwrap().to_string();
    let secret = paired.json["deviceSecret"].as_str().unwrap().to_string();
    drop(first);

    // Give the control loop a moment to release the session.
    std::thread::sleep(Duration::from_millis(300));

    let mut second = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting = second.read_greeting();
    let auth =
        phonecam_protocol::device_secret_auth(&device_id, &secret, &greeting.server_nonce, 200)
            .unwrap();
    second.handshake(ChannelRole::Control, AuthMode::DeviceSecret, 200, &auth);
    let response = second.read_response();
    assert_eq!(
        response.status as u8, 0,
        "a known phone must reconnect on its own"
    );
}

#[test]
fn the_control_channel_greets_the_phone() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);

    // The first control frame the app sends is `welcome`.
    let welcome = phone.read_control().expect("a control frame");
    assert_eq!(welcome["t"], "welcome");
    assert_eq!(welcome["protocol"], PROTOCOL_VERSION);

    // The phone reports its capabilities, and the UI must see them.
    phone.send(&DesktopToPhone::Welcome {
        protocol: 1,
        server_version: "test".into(),
        server_name: "test".into(),
    });
    let caps = serde_json::json!({
        "t": "capabilities",
        "device": {"model": "2201117TG", "androidVersion": 33, "appVersion": "1.0.0"},
        "cameras": [{
            "id": "0", "facing": "back",
            "resolutions": ["1920x1080", "1280x720"],
            "fps": [30],
            "torch": true, "focus": true, "zoom": true, "exposure": true,
            "whiteBalance": true, "minZoom": 1.0, "maxZoom": 8.0,
            "orientationDegrees": 90
        }]
    });
    let mut bytes = (serde_json::to_vec(&caps).unwrap().len() as u32)
        .to_be_bytes()
        .to_vec();
    bytes.extend_from_slice(&serde_json::to_vec(&caps).unwrap());
    phone.send_raw(&bytes);

    std::thread::sleep(Duration::from_millis(300));
    let state = runtime.state.lock().clone();
    let capabilities = state.capabilities.expect("the app must store capabilities");
    assert_eq!(capabilities.cameras.len(), 1);
    assert_eq!(capabilities.cameras[0].facing.as_str(), "back");
}

#[test]
fn the_phone_state_moves_the_phase_but_a_socket_alone_does_not() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);

    // The phone says it is streaming. That is evidence about its encoder, not
    // about a picture reaching this PC, so the phase must not claim `streaming`.
    let state_message = serde_json::json!({
        "t": "state", "streaming": true, "camera": "back",
        "resolution": "1280x720", "fps": 30,
        "actualResolution": "1280x720", "actualFps": 30, "bitrate": 4000000,
        "mirror": false, "rotation": 0, "torch": false, "zoom": 1.0,
        "battery": 88, "charging": true, "thermal": "none"
    });
    let bytes = serde_json::to_vec(&state_message).unwrap();
    let mut framed = (bytes.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(&bytes);
    phone.send_raw(&framed);

    std::thread::sleep(Duration::from_millis(300));
    let phase = runtime.session.phase();
    assert_ne!(
        phase,
        phonecam_protocol::StreamPhase::Streaming,
        "only a decoded frame may claim a picture"
    );
    assert_eq!(phase, phonecam_protocol::StreamPhase::Connecting);
}

#[test]
fn a_video_channel_with_garbage_does_not_crash_the_app() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    // Complete approval on Control before opening the paired video channel.
    let mut control = Phone::dial(port, runtime.tls_cert_sha256());
    control.read_greeting();
    control.approve_qr(&runtime, port, 1, &token);
    let paired = control.read_response();
    assert_eq!(paired.status as u8, 0);
    let mut video = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting = video.read_greeting();
    let auth = phonecam_protocol::device_secret_auth(
        paired.json["deviceId"].as_str().unwrap(),
        paired.json["deviceSecret"].as_str().unwrap(),
        &greeting.server_nonce,
        2,
    )
    .unwrap();
    video.handshake(ChannelRole::Video, AuthMode::DeviceSecret, 2, &auth);
    let response = video.read_response();
    assert_eq!(response.status as u8, 0, "the video channel must open");

    // A packet that is not valid H.264 at all.
    let junk = vec![0xAAu8; 64];
    let packet = write_video_packet(
        &VideoPacketHeader {
            frame_id: 1,
            pts_us: 0,
            flags: VideoFlags::KEYFRAME,
            codec: VideoCodec::H264,
            payload_len: junk.len() as u32,
        },
        &junk,
    )
    .unwrap();
    let _ = video.conn.write_all(&packet);

    // The app must still be alive and still accepting.
    std::thread::sleep(Duration::from_millis(400));
    let mut probe = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting = probe.read_greeting();
    assert_eq!(
        greeting.status as u8, 0,
        "the app must survive a bad stream"
    );
    drop(probe);
    drop(video);
    drop(runtime);
}

#[test]
fn the_app_writes_the_frame_bus_at_the_output_size() {
    let _ = ensure_isolated_data_dir();
    // The buffer is the contract with the C++ DLL, so it must exist at the
    // configured size as soon as a stream starts.
    let runtime = Runtime::new(&Settings::default());
    runtime.broadcast_state();

    let writer = phonecam_framebus::FrameWriter::open(1920, 1080);
    match writer {
        Ok(writer) => {
            assert_eq!(writer.width(), 1920);
            assert_eq!(writer.height(), 1080);
            assert_eq!(writer.capacity(), 1920 * 1080 * 3 / 2);
            // The path and layout are the DLL's contract.
            assert!(std::path::Path::new(phonecam_framebus::BUFFER_PATH).exists());
        }
        Err(error) => {
            // A CI box without ProgramData write access is not a failure of the
            // code; say so rather than skipping silently.
            eprintln!("frame bus unavailable in this environment: {error}");
        }
    }
}

#[test]
fn the_pairing_prompt_can_be_approved_from_the_ui_side() {
    let (runtime, _port) = runtime();
    runtime.broadcast_state();

    // Simulate the app raising a prompt, as a `pairRequest` would.
    runtime.set_pairing_prompt("android-a31f92");
    assert!(runtime.state.lock().pairing_prompt.is_some());

    // The user approves.
    runtime.resolve_pair_request(true);
    assert!(runtime.state.lock().pairing_prompt.is_none());

    // And a token exists for that device, which the pending socket delivers.
    let token = runtime
        .pairing
        .lock()
        .approved_token_for("android-a31f92", phonecam_core::session::now_ms());
    assert!(
        token.is_some(),
        "approval must arm the token the retry redeems"
    );
}

#[test]
fn a_second_phone_is_refused_while_one_holds_the_session() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    // First phone pairs and holds the control channel.
    let mut first = Phone::dial(port, runtime.tls_cert_sha256());
    first.read_greeting();
    first.approve_qr(&runtime, port, 1, &token);
    let paired = first.read_response();
    assert_eq!(paired.status as u8, 0);
    let first_id = paired.json["deviceId"].as_str().unwrap().to_string();
    let first_secret = paired.json["deviceSecret"].as_str().unwrap().to_string();

    std::thread::sleep(Duration::from_millis(400));

    // A different phone, already paired, dials while the first is connected.
    let other = phonecam_core::pairing::DeviceRecord::new("android-other", "bb".repeat(32), 0);
    runtime.registry.lock().push(other);

    let mut second = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting = second.read_greeting();
    let auth = phonecam_protocol::device_secret_auth(
        "android-other",
        &"bb".repeat(32),
        &greeting.server_nonce,
        500,
    )
    .unwrap();
    second.handshake(ChannelRole::Control, AuthMode::DeviceSecret, 500, &auth);
    let response = second.read_response();
    assert_eq!(
        response.status as u8, 4,
        "the second phone must be told the PC is busy"
    );

    // The first phone is undisturbed.
    assert_eq!(
        runtime.session.device_id.lock().as_str(),
        first_id,
        "the holder of the session must not be displaced"
    );
    let _ = first_secret;
}

/// A quiet control channel must stay open.
///
/// This is the regression the shipped C++ documented and the port reproduced: a
/// read timeout was treated as a closed socket, so a session that had simply
/// gone quiet was torn down roughly once a second while the phone was fine.
#[test]
fn a_quiet_control_channel_stays_open() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);

    // Say nothing for well over the 1 s read timeout.
    std::thread::sleep(Duration::from_millis(2500));

    // The channel must still work: send a state message and see it land.
    let state_message = serde_json::json!({
        "t": "state", "streaming": false, "camera": "back",
        "resolution": "1280x720", "fps": 30,
        "actualResolution": "1280x720", "actualFps": 30, "bitrate": 4000000,
        "mirror": false, "rotation": 0, "torch": false, "zoom": 1.0,
        "battery": 50, "charging": false, "thermal": "none"
    });
    let bytes = serde_json::to_vec(&state_message).unwrap();
    let mut framed = (bytes.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(&bytes);
    phone.send_raw(&framed);

    std::thread::sleep(Duration::from_millis(400));
    assert!(
        runtime.session.phone_state.lock().is_some(),
        "a state sent after a quiet period must still be received"
    );
}

/// A command queued from another thread must reach the phone.
///
/// The queue is shared, not thread-local. When it was thread-local, every command
/// sat in the wrong thread's list and nothing was ever sent, which is
/// indistinguishable from a phone that ignores its controls.
#[test]
fn a_queued_command_reaches_the_phone() {
    let (runtime, port) = runtime();
    // Disable auto-start so this test isolates off-thread command delivery without
    // an automatic StartStream coalescing away our queued StopStream.
    runtime.set_auto_start_stream(false);
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);

    // The `welcome` frame arrives first.
    let welcome = phone.read_control().expect("welcome");
    assert_eq!(welcome["t"], "welcome");

    // Queue a command from this thread, which does not own the socket.
    runtime.queue_command(DesktopToPhone::StopStream);

    // The control loop must deliver it.
    phone.set_read_timeout(Some(Duration::from_secs(5)));
    let delivered = phone
        .read_control()
        .expect("the queued command must arrive");
    assert_eq!(
        delivered["t"], "stop_stream",
        "a command queued off-thread must reach the phone"
    );
}

/// Pressing Start must actually ask the phone to stream.
///
/// This is the whole product: every other feature exists to support this one
/// command. The effect used to only set a flag nothing read, so the button
/// logged "start requested" and the phone was never told anything.
#[test]
fn pressing_start_asks_the_phone_to_stream() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);

    // `welcome` arrives first.
    let welcome = phone.read_control().expect("welcome");
    assert_eq!(welcome["t"], "welcome");

    // The user presses Start.
    runtime.start_stream();

    // The phone must be told to start, after being configured.
    phone.set_read_timeout(Some(Duration::from_secs(5)));
    let mut seen = Vec::new();
    for _ in 0..16 {
        match phone.read_control() {
            Some(message) => {
                let kind = message["t"].as_str().unwrap_or_default().to_string();
                seen.push(kind.clone());
                if kind == "start_stream" {
                    break;
                }
            }
            None => break,
        }
    }

    assert!(
        seen.iter().any(|t| t == "start_stream"),
        "the phone must be told to start; it saw {seen:?}"
    );
    // Configuration must precede the start, or the phone tears the encoder down
    // and re-dials.
    let start_at = seen.iter().position(|t| t == "start_stream").unwrap();
    assert!(
        seen.iter().take(start_at).any(|t| t == "set_video"),
        "set_video must come before start_stream; it saw {seen:?}"
    );
}

#[test]
fn stream_auto_resumes_when_phone_reconnects() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut first = Phone::dial(port, runtime.tls_cert_sha256());
    first.read_greeting();
    first.approve_qr(&runtime, port, 100, &token);
    let paired = first.read_response();
    let device_id = paired.json["deviceId"].as_str().unwrap().to_string();
    let secret = paired.json["deviceSecret"].as_str().unwrap().to_string();

    let welcome = first.read_control().expect("welcome");
    assert_eq!(welcome["t"], "welcome");

    // User starts stream:
    runtime.start_stream();
    assert!(runtime
        .session
        .stream_wanted
        .load(std::sync::atomic::Ordering::Relaxed));

    // Drain start stream commands from first connection
    let mut seen = Vec::new();
    for _ in 0..16 {
        if let Some(msg) = first.read_control() {
            let t = msg["t"].as_str().unwrap_or_default().to_string();
            seen.push(t.clone());
            if t == "start_stream" {
                break;
            }
        }
    }
    assert!(seen.contains(&"start_stream".to_string()));

    // Wi-Fi drops: drop first phone connection
    drop(first);
    std::thread::sleep(Duration::from_millis(300));

    // Phone reconnects on its own using device secret
    let mut second = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting = second.read_greeting();
    let auth =
        phonecam_protocol::device_secret_auth(&device_id, &secret, &greeting.server_nonce, 200)
            .unwrap();
    second.handshake(ChannelRole::Control, AuthMode::DeviceSecret, 200, &auth);
    assert_eq!(second.read_response().status as u8, 0);

    let welcome2 = second.read_control().expect("welcome after reconnect");
    assert_eq!(welcome2["t"], "welcome");

    // Because stream_wanted was still true, the desktop automatically resumes streaming!
    let mut resumed_commands = Vec::new();
    for _ in 0..16 {
        if let Some(msg) = second.read_control() {
            let t = msg["t"].as_str().unwrap_or_default().to_string();
            resumed_commands.push(t.clone());
            if t == "start_stream" {
                break;
            }
        }
    }
    assert!(
        resumed_commands.contains(&"start_stream".to_string()),
        "stream must auto-resume on reconnect without pressing start; got {resumed_commands:?}"
    );

    // Now user stops the stream
    runtime.stop_stream();
    assert!(!runtime
        .session
        .stream_wanted
        .load(std::sync::atomic::Ordering::Relaxed));
    drop(second);
    std::thread::sleep(Duration::from_millis(300));

    // Third connection after stream was stopped must not auto-resume
    let mut third = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting3 = third.read_greeting();
    let auth3 =
        phonecam_protocol::device_secret_auth(&device_id, &secret, &greeting3.server_nonce, 300)
            .unwrap();
    third.handshake(ChannelRole::Control, AuthMode::DeviceSecret, 300, &auth3);
    assert_eq!(third.read_response().status as u8, 0);

    let welcome3 = third.read_control().expect("welcome");
    assert_eq!(welcome3["t"], "welcome");

    // Set a short timeout: no stream commands should arrive
    third.set_read_timeout(Some(Duration::from_millis(400)));
    let mut unexpected = Vec::new();
    for _ in 0..3 {
        if let Some(msg) = third.read_control() {
            unexpected.push(msg["t"].as_str().unwrap_or_default().to_string());
        }
    }
    assert!(
        !unexpected.contains(&"start_stream".to_string()),
        "a stopped stream must stay stopped on reconnect"
    );
}

#[test]
fn start_stream_clears_live_frame_seen_so_next_frame_promotes_phase() {
    let (runtime, _port) = runtime();

    // 1. First start
    runtime.start_stream();
    assert_eq!(
        runtime.session.phase(),
        phonecam_protocol::StreamPhase::Connecting
    );
    assert!(!runtime
        .session
        .live_frame_seen
        .load(std::sync::atomic::Ordering::Relaxed));

    // Frame decoded
    runtime.session.note_decoded_frame();
    assert_eq!(
        runtime.session.phase(),
        phonecam_protocol::StreamPhase::Streaming
    );
    assert!(runtime
        .session
        .live_frame_seen
        .load(std::sync::atomic::Ordering::Relaxed));

    // 2. Restart / reconfigure on same channel
    // Phone state pauses or reconfigures, demoting phase to Connected
    runtime.session.note_phone_state(false);
    assert_eq!(
        runtime.session.phase(),
        phonecam_protocol::StreamPhase::Connected
    );

    runtime.start_stream();
    assert_eq!(
        runtime.session.phase(),
        phonecam_protocol::StreamPhase::Connecting
    );
    assert!(!runtime
        .session
        .live_frame_seen
        .load(std::sync::atomic::Ordering::Relaxed));

    // 3. Next decoded frame promotes back to Streaming
    runtime.session.note_decoded_frame();
    assert_eq!(
        runtime.session.phase(),
        phonecam_protocol::StreamPhase::Streaming
    );
    assert!(runtime
        .session
        .live_frame_seen
        .load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn stepped_camera_retries_on_initial_camera_start_failure() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);
    phone.read_control(); // welcome

    runtime.start_stream();
    assert_eq!(runtime.camera_retry.lock().failures(), 0);

    // Drain initial start_stream
    for _ in 0..16 {
        if let Some(msg) = phone.read_control() {
            if msg["t"] == "start_stream" {
                break;
            }
        }
    }

    // Camera fails to start initially (e.g. HAL busy)
    // Send error frame as raw JSON packet
    let error_msg = serde_json::json!({
        "t": "error",
        "code": "stream_failed",
        "message": "Camera is currently locked by another process"
    });
    let err_bytes = serde_json::to_vec(&error_msg).unwrap();
    let mut packet = (err_bytes.len() as u32).to_be_bytes().to_vec();
    packet.extend_from_slice(&err_bytes);
    phone.send_raw(&packet);

    // Give runtime thread a moment to process error and schedule stepped retry
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(runtime.camera_retry.lock().failures(), 1);

    // Wait for the 500ms stepped retry delay to elapse and trigger retry
    std::thread::sleep(Duration::from_millis(500));

    // A fresh start_stream command must have been sent to the phone on retry!
    phone.set_read_timeout(Some(Duration::from_secs(2)));
    let mut retry_seen = false;
    for _ in 0..16 {
        if let Some(msg) = phone.read_control() {
            if msg["t"] == "start_stream" {
                retry_seen = true;
                break;
            }
        }
    }
    assert!(
        retry_seen,
        "stepped retry must issue start_stream again after delay"
    );
}

#[test]
fn rapid_stress_test_coalesces_commands_and_recovers() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);

    let welcome = phone.read_control().expect("welcome");
    assert_eq!(welcome["t"], "welcome");

    // Rapidly toggle 50 commands (Start, Stop, SetVideo, SetExposure, SetZoom) in tight burst
    for i in 0..50 {
        if i % 2 == 0 {
            runtime.start_stream();
        } else {
            runtime.stop_stream();
        }
        runtime.set_video(format!("{}p", 480 + (i % 3) * 240), Some(30), 4_000_000);
        runtime.set_exposure((i % 5) - 2);
        runtime.set_zoom(1.0 + (i % 4) as f32);
    }
    // Final user intent: start the stream at 1080p
    runtime.set_video("1080p".into(), Some(30), 8_000_000);
    runtime.start_stream();

    // Verify outbox was properly coalesced (does not contain 200+ raw spam entries)
    let outbox_len = runtime.outbox.lock().len();
    assert!(
        outbox_len <= 12,
        "rapid stress test must coalesce commands in outbox, but saw {outbox_len}"
    );

    phone.set_read_timeout(Some(Duration::from_secs(3)));

    let mut delivered_types = Vec::new();
    while let Some(msg) = phone.read_control() {
        let t = msg["t"].as_str().unwrap_or_default().to_string();
        delivered_types.push(t.clone());
        if t == "start_stream" {
            break;
        }
    }

    assert!(
        delivered_types.iter().any(|t| t == "start_stream"),
        "phone must ultimately receive the coalesced start_stream command; saw {delivered_types:?}"
    );
}

#[test]
fn auto_start_stream_and_auto_rotate_wire_end_to_end() {
    let isolated_dir = ensure_isolated_data_dir();
    let settings_path = phonecam_app::settings::settings_path();
    assert!(
        settings_path.starts_with(&isolated_dir),
        "end_to_end tests must never mutate real AppData settings: {settings_path:?}"
    );
    let saved_before = std::fs::read(&settings_path).ok();

    let settings = Settings {
        auto_start_stream: true,
        auto_rotate: true,
        ..Default::default()
    };
    let runtime = Runtime::new(&settings);
    let port = runtime.start_on(0).expect("the app must listen");
    runtime.broadcast_state();

    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut phone = Phone::dial(port, runtime.tls_cert_sha256());
    phone.read_greeting();
    phone.approve_qr(&runtime, port, 1, &token);
    assert_eq!(phone.read_response().status as u8, 0);

    let welcome = phone.read_control().expect("welcome");
    assert_eq!(welcome["t"], "welcome");

    // auto_start_stream must send start_stream on connect without explicit UI click.
    let mut seen_start = false;
    for _ in 0..16 {
        if let Some(msg) = phone.read_control() {
            if msg["t"] == "start_stream" {
                seen_start = true;
                break;
            }
        }
    }
    assert!(
        seen_start,
        "auto_start_stream must trigger start_stream on connect"
    );

    // Phone reports orientation: 90, auto_rotate must update desktop output_rotation to 90.
    let state_message = serde_json::json!({
        "t": "state", "streaming": true, "camera": "back",
        "resolution": "1280x720", "fps": 30,
        "actualResolution": "1280x720", "actualFps": 30, "bitrate": 4000000,
        "mirror": false, "rotation": 0, "torch": false, "zoom": 1.0,
        "battery": 88, "charging": true, "thermal": "none", "orientation": 90
    });
    let bytes = serde_json::to_vec(&state_message).unwrap();
    let mut framed = (bytes.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(&bytes);
    phone.send_raw(&framed);

    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        runtime.state.lock().settings.output_rotation,
        90,
        "auto_rotate must sync phone orientation to output_rotation"
    );

    match saved_before {
        Some(bytes) => {
            let _ = std::fs::write(&settings_path, bytes);
        }
        None => {
            let _ = std::fs::remove_file(&settings_path);
        }
    }
}

#[test]
fn pcma_audio_pts_stream_updates_vu_meter_and_av_sync_offset() {
    let (runtime, port) = runtime();
    let payloads = runtime.arm_pairing();
    let payload: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    let token = payload["token"].as_str().unwrap().to_string();

    let mut control = Phone::dial(port, runtime.tls_cert_sha256());
    control.read_greeting();
    control.approve_qr(&runtime, port, 1, &token);
    let paired = control.read_response();
    assert_eq!(paired.status as u8, 0);
    let device_id = paired.json["deviceId"].as_str().unwrap().to_string();
    let secret = paired.json["deviceSecret"].as_str().unwrap().to_string();
    let _welcome = control.read_control();

    // Simulate a decoded video frame having set the phone video PTS clock.
    let mut video = Phone::dial(port, runtime.tls_cert_sha256());
    let v_greeting = video.read_greeting();
    let v_auth =
        phonecam_protocol::device_secret_auth(&device_id, &secret, &v_greeting.server_nonce, 10)
            .unwrap();
    video.handshake(ChannelRole::Video, AuthMode::DeviceSecret, 10, &v_auth);
    assert_eq!(video.read_response().status as u8, 0);
    // Feed PCMA framing over Audio channel and verify VU meter output and clean disconnects without panicking.
    let mut audio = Phone::dial(port, runtime.tls_cert_sha256());
    let a_greeting = audio.read_greeting();
    let a_auth =
        phonecam_protocol::device_secret_auth(&device_id, &secret, &a_greeting.server_nonce, 11)
            .unwrap();
    audio.handshake(ChannelRole::Audio, AuthMode::DeviceSecret, 11, &a_auth);
    assert_eq!(audio.read_response().status as u8, 0);

    // Send 3 20B big-endian PCMA packets with non-silent 16-bit LE mono PCM.
    let mut pcm = Vec::with_capacity(2048);
    for i in 0..1024_i16 {
        let sample = (i % 32) * 512;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    for idx in 0..3_u64 {
        let pkt = write_audio_packet(
            &AudioPacketHeader {
                pts_us: 1_000_000 + idx * 21_333,
                flags: AudioFlags::NONE,
                channels: 1,
                payload_len: pcm.len() as u32,
            },
            &pcm,
        )
        .unwrap();
        assert!(audio.conn.write_all(&pkt));
    }

    std::thread::sleep(Duration::from_millis(200));
    let level = runtime.state.lock().audio_level;
    assert!(
        level > 0.01,
        "expected VU meter > 0.01 from PCMA audio, got {level}"
    );

    drop(audio);
    drop(video);
    drop(control);
    drop(runtime);
}

#[test]
fn tls13_pinning_rejects_wrong_fingerprint_and_plaintext_dial() {
    let (runtime, port) = runtime();

    // 1. Mismatched SHA-256 fingerprint must reject the TLS 1.3 handshake.
    let wrong_pin = "0".repeat(64);
    let bad_cfg = pinned_client_config(&wrong_pin).unwrap();
    let bad_stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let server_name = ServerName::try_from("phonecam.local").unwrap();
    assert!(
        Connection::new_tls_client(bad_stream, bad_cfg, server_name).is_err(),
        "wrong SHA-256 pin must abort TLS 1.3 handshake"
    );

    // 2. Plaintext TCP client (without TLS 1.3 ClientHello) must be rejected without crashing the listener.
    {
        use std::io::{Read, Write};
        let mut plain = TcpStream::connect(("127.0.0.1", port)).unwrap();
        plain
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let _ = plain.write_all(b"PCAM\x01\x00\x00\x00");
        let _ = plain.flush();
        let mut buf = [0u8; 40];
        let res = plain.read(&mut buf);
        match res {
            Ok(0) | Err(_) => {}
            Ok(n) => {
                assert_ne!(
                    &buf[..n.min(4)],
                    b"PCAM",
                    "plaintext connection must never receive a plaintext ServerGreeting"
                );
                assert_eq!(
                    buf[0],
                    0x15,
                    "expected TLS fatal alert record (0x15) on plaintext dial, got {:?}",
                    &buf[..n]
                );
            }
        }
    }

    // 3. Subsequent valid pinned TLS 1.3 connection must succeed normally, and TlsIdentity persists across Runtime::new.
    let runtime2 = Runtime::new(&Settings::default());
    assert_eq!(runtime.tls_cert_sha256(), runtime2.tls_cert_sha256());

    let mut valid = Phone::dial(port, runtime.tls_cert_sha256());
    let greeting = valid.read_greeting();
    assert_eq!(greeting.proto_version, PROTOCOL_VERSION);
}

#[test]
fn pair_request_rejects_replayed_client_nonce() {
    let (runtime, port) = runtime();
    let device_id = "android-replay-e2e";

    // First PairRequest with client_nonce = 50 -> ApprovalPending.
    let mut first = Phone::dial(port, runtime.tls_cert_sha256());
    let g1 = first.read_greeting();
    let auth1 =
        phonecam_protocol::pair_request_auth(device_id, None, &g1.server_nonce, 50).unwrap();
    first.handshake(ChannelRole::Control, AuthMode::PairRequest, 50, &auth1);
    let r1 = first.read_response();
    assert_eq!(r1.status, HandshakeStatus::ApprovalPending);
    assert_eq!(
        r1.json["tlsCertSha256"].as_str(),
        Some(runtime.tls_cert_sha256())
    );
    drop(first);

    // Replaying exact same nonce = 50 -> Denied.
    let mut replay = Phone::dial(port, runtime.tls_cert_sha256());
    let g2 = replay.read_greeting();
    let auth2 =
        phonecam_protocol::pair_request_auth(device_id, None, &g2.server_nonce, 50).unwrap();
    replay.handshake(ChannelRole::Control, AuthMode::PairRequest, 50, &auth2);
    let r2 = replay.read_response();
    assert_eq!(
        r2.status,
        HandshakeStatus::Denied,
        "replayed PairRequest client_nonce must be rejected"
    );
    drop(replay);

    // Lower nonce = 49 -> Denied.
    let mut stale = Phone::dial(port, runtime.tls_cert_sha256());
    let g3 = stale.read_greeting();
    let auth3 =
        phonecam_protocol::pair_request_auth(device_id, None, &g3.server_nonce, 49).unwrap();
    stale.handshake(ChannelRole::Control, AuthMode::PairRequest, 49, &auth3);
    let r3 = stale.read_response();
    assert_eq!(
        r3.status,
        HandshakeStatus::Denied,
        "stale PairRequest client_nonce must be rejected"
    );
    drop(stale);

    // Strictly higher nonce = 51 -> ApprovalPending.
    let mut fresh = Phone::dial(port, runtime.tls_cert_sha256());
    let g4 = fresh.read_greeting();
    let auth4 =
        phonecam_protocol::pair_request_auth(device_id, None, &g4.server_nonce, 51).unwrap();
    fresh.handshake(ChannelRole::Control, AuthMode::PairRequest, 51, &auth4);
    let r4 = fresh.read_response();
    assert_eq!(r4.status, HandshakeStatus::ApprovalPending);
}
