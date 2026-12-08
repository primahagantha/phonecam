//! Property and fuzz-style robustness tests for all `phonecam-protocol` parsers.
//!
//! Ensures arbitrary, truncated, oversized, corrupted, and pseudo-random inputs
//! never panic or overflow, and always fail cleanly with `ProtocolError` / `None`.

use phonecam_protocol::{
    from_hex, nal_unit_type, parse_resolution, redact, split_annex_b, write_audio_packet,
    write_control_frame, write_video_packet, AudioFlags, AudioPacketHeader, AuthMode, ChannelRole,
    ClientHandshake, HandshakeStatus, QrPayload, ServerGreeting, ServerHandshakeResponse,
    VideoCodec, VideoFlags, VideoPacketHeader, AUDIO_HEADER_SIZE, MAX_AUDIO_PAYLOAD,
    MAX_VIDEO_PAYLOAD, VIDEO_HEADER_SIZE,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let v = self.next_u64().to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&v[..n]);
        }
    }
}

#[test]
fn fuzz_binary_and_text_parsers_never_panic() {
    let mut rng = SplitMix64(0x1234_5678_9ABC_DEF0);
    let mut buf = Vec::with_capacity(512);

    for i in 0..2000 {
        let len = (rng.next_u64() as usize) % 256;
        buf.resize(len, 0);
        rng.fill_bytes(&mut buf);

        // Inject valid magic on ~25% of inputs to reach deeper parser branches.
        if i % 4 == 0 && buf.len() >= 4 {
            if i % 8 == 0 {
                buf[0..4].copy_from_slice(b"PCAM");
            } else {
                buf[0..4].copy_from_slice(b"PCMA");
            }
        }

        let _ = ServerGreeting::parse(&buf);
        let _ = ClientHandshake::parse(&buf);
        let _ = ServerHandshakeResponse::parse(&buf);
        let _ = VideoPacketHeader::parse(&buf);
        let _ = AudioPacketHeader::parse_header(&buf);
        let _ = AudioPacketHeader::parse(&buf);

        let nals = split_annex_b(&buf);
        for nal in nals {
            let _ = nal_unit_type(nal);
        }

        let lossy = String::from_utf8_lossy(&buf);
        let _ = redact(&lossy);
        let _ = from_hex(&lossy);
        let _ = parse_resolution(&lossy);
        let _ = serde_json::from_slice::<QrPayload>(&buf);
    }
}

#[test]
fn truncation_of_valid_packets_never_succeeds_partially() {
    let greeting =
        phonecam_protocol::write_server_greeting(HandshakeStatus::Ok, &[0x11u8; 32]).unwrap();
    for cut in 0..greeting.len() {
        assert!(ServerGreeting::parse(&greeting[..cut]).is_err());
    }

    let hs = ClientHandshake {
        proto_version: 1,
        role: ChannelRole::Control,
        auth_mode: AuthMode::DeviceSecret,
        client_nonce: 42,
        auth: "android-1234:abcdef".into(),
    }
    .to_bytes()
    .unwrap();
    for cut in 0..hs.len() {
        assert!(ClientHandshake::parse(&hs[..cut]).is_err());
    }

    let resp = phonecam_protocol::write_server_response(
        HandshakeStatus::Ok,
        ChannelRole::Control,
        &serde_json::json!({"deviceId": "android-1", "tlsCertSha256": "a".repeat(64)}),
    )
    .unwrap();
    for cut in 0..resp.len() {
        assert!(ServerHandshakeResponse::parse(&resp[..cut]).is_err());
    }

    let video = write_video_packet(
        &VideoPacketHeader {
            frame_id: 9,
            pts_us: 123_456,
            flags: VideoFlags::KEYFRAME,
            codec: VideoCodec::H264,
            payload_len: 16,
        },
        &[0x55u8; 16],
    )
    .unwrap();
    for cut in 0..video.len() {
        assert!(VideoPacketHeader::parse(&video[..cut]).is_err());
    }

    let audio = write_audio_packet(
        &AudioPacketHeader {
            pts_us: 987_654,
            flags: AudioFlags::NONE,
            channels: 1,
            payload_len: 32,
        },
        &[0xAAu8; 32],
    )
    .unwrap();
    for cut in 0..audio.len() {
        assert!(AudioPacketHeader::parse(&audio[..cut]).is_err());
    }
}

#[test]
fn oversized_length_headers_are_rejected_without_allocation() {
    // Video header claiming > MAX_VIDEO_PAYLOAD
    let mut bad_video = vec![0u8; 4 + VIDEO_HEADER_SIZE];
    let bad_total = (VIDEO_HEADER_SIZE + MAX_VIDEO_PAYLOAD + 1) as u32;
    bad_video[0..4].copy_from_slice(&bad_total.to_be_bytes());
    assert!(VideoPacketHeader::parse(&bad_video).is_err());

    // Audio header claiming > MAX_AUDIO_PAYLOAD
    let mut bad_audio = vec![0u8; AUDIO_HEADER_SIZE];
    bad_audio[0..4].copy_from_slice(b"PCMA");
    bad_audio[5] = 1;
    bad_audio[16..20].copy_from_slice(&((MAX_AUDIO_PAYLOAD as u32) + 1).to_be_bytes());
    assert!(AudioPacketHeader::parse(&bad_audio).is_err());

    // Control frame write rejects oversized JSON
    let huge = serde_json::json!({"k": "a".repeat(phonecam_protocol::MAX_CONTROL_JSON + 1)});
    assert!(write_control_frame(&huge).is_err());
}
