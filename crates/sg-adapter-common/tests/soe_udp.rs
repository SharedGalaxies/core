use sg_adapter_common::soe_udp::{
    fragment_payload, soe_crc16_trailer, soe_crc32, soe_op, swg_crc32, swg_crc32_normalized,
    swg_crc32_str, swg_op, xor_decrypt, xor_encrypt, CompressionMode, FragmentReassembler,
    GameMessage, SoeError, SoePacket, SoeSessionCodec, DEFAULT_CRC_BYTES, DEFAULT_MAX_PACKET_SIZE,
    ENCRYPT_XOR, ENCRYPT_ZLIB, MAX_REASSEMBLED_BYTES, SOE_PROTOCOL_VERSION,
};

#[test]
fn handshake_connect_and_confirm_exact_wire_bytes() {
    let conn_id = 0x1122_3344u32;
    let crc_seed = 0xCAFE_BABEu32;

    let connect = SoePacket::connect(conn_id);
    let codec = SoeSessionCodec::new(conn_id, crc_seed);
    let connect_bytes = codec.encode_datagram(&connect).unwrap();
    assert_eq!(
        connect_bytes,
        vec![
            0x00, 0x01, // Connect opcode
            0x00, 0x00, 0x00, 0x02, // protocol_version = 2
            0x11, 0x22, 0x33, 0x44, // conn_id
            0x00, 0x00, 0x01, 0xF0, // max_packet_size = 496
        ]
    );
    assert_eq!(codec.decode_datagram(&connect_bytes).unwrap(), connect);

    let confirm = SoePacket::confirm(conn_id, crc_seed);
    let confirm_bytes = codec.encode_datagram(&confirm).unwrap();
    assert_eq!(
        confirm_bytes,
        vec![
            0x00, 0x02, // Confirm opcode
            0x11, 0x22, 0x33, 0x44, // conn_id
            0xCA, 0xFE, 0xBA, 0xBE, // crc_seed (BE)
            DEFAULT_CRC_BYTES, // crc_bytes = 2
            ENCRYPT_ZLIB,      // enc0 = 1 (zlib)
            ENCRYPT_XOR,       // enc1 = 4 (XOR)
            0x00, 0x00, 0x01, 0xF0, // max_packet_size = 496
        ]
    );
    let decoded_confirm = codec.decode_datagram(&confirm_bytes).unwrap();
    assert_eq!(decoded_confirm, confirm);

    let negotiated = SoeSessionCodec::from_confirm(&decoded_confirm).unwrap();
    assert_eq!(negotiated.conn_id, conn_id);
    assert_eq!(negotiated.crc_seed, crc_seed);
    assert_eq!(negotiated.crc_bytes, 2);
    assert_eq!(negotiated.encrypt_method, [ENCRYPT_ZLIB, ENCRYPT_XOR]);
    assert_eq!(negotiated.max_packet_size, DEFAULT_MAX_PACKET_SIZE);
    assert_eq!(SOE_PROTOCOL_VERSION, 2);
}

#[test]
fn swg_ieee_802_3_msb_first_opcode_crcs_and_envelope() {
    // Exact known SWG opcode CRCs verified across Core3, SWG Source, and SWG Restoration.
    assert_eq!(swg_crc32(b"LoginClientId"), 0x4113_1F96);
    assert_eq!(swg_crc32_str("BaselinesMessage"), 0x68A7_5F0C);
    assert_eq!(swg_crc32_str("DeltasMessage"), 0x1286_2153);
    assert_eq!(swg_crc32_str("ObjControllerMessage"), 0x80CE_5E46);
    assert_eq!(swg_crc32_str("CmdStartScene"), 0x3AE6_DFAE);
    assert_eq!(swg_crc32_str("SceneCreateObjectByCrc"), 0xFE89_DDEA);

    assert_eq!(swg_op::LOGIN_CLIENT_ID, 0x4113_1F96);
    assert_eq!(swg_op::BASELINES_MESSAGE, 0x68A7_5F0C);
    assert_eq!(swg_op::DELTAS_MESSAGE, 0x1286_2153);
    assert_eq!(swg_op::OBJ_CONTROLLER_MESSAGE, 0x80CE_5E46);
    assert_eq!(swg_op::CMD_START_SCENE, 0x3AE6_DFAE);
    assert_eq!(swg_op::SCENE_CREATE_OBJECT_BY_CRC, 0xFE89_DDEA);

    // Normalized CRC lowercases ASCII and converts backslashes to forward slashes.
    assert_eq!(
        swg_crc32_normalized(r"Object\Creature\Player\Shared_Human_Male.IFF"),
        swg_crc32_normalized("object/creature/player/shared_human_male.iff")
    );

    // GameMessage envelope: u16_le operand_count + u32_le cmd_crc + body.
    let msg = GameMessage::from_name(8, "CmdStartScene", vec![0x01, 0x02, 0x03, 0x04]);
    let encoded = msg.encode();
    assert_eq!(&encoded[0..2], &8u16.to_le_bytes());
    assert_eq!(&encoded[2..6], &0x3AE6_DFAEu32.to_le_bytes());
    assert_eq!(&encoded[6..], &[0x01, 0x02, 0x03, 0x04]);
    assert_eq!(GameMessage::decode(&encoded).unwrap(), msg);
}

#[test]
fn full_session_pipeline_zlib_xor_and_seeded_crc32_round_trips() {
    let codec_auto = SoeSessionCodec::new(0x0102_0304, 0x89AB_CDEF);
    let codec_always = codec_auto.clone().with_compression_mode(CompressionMode::Always);
    let codec_disabled = codec_auto.clone().with_compression_mode(CompressionMode::Disabled);

    // Repetitive game payload triggers zlib compression (flag = 0x01) in Auto & Always modes.
    let baseline_msg = GameMessage::new(5, swg_op::BASELINES_MESSAGE, vec![0x42; 260]).encode();
    let reliable = SoePacket::Reliable1 {
        seq: 42,
        payload: baseline_msg,
    };

    for (mode_name, sender) in [
        ("auto", &codec_auto),
        ("always", &codec_always),
        ("disabled", &codec_disabled),
    ] {
        let datagram = sender.encode_datagram(&reliable).unwrap();
        // SOE header stays unencrypted on the wire.
        assert_eq!(&datagram[0..2], &[0x00, soe_op::RELIABLE1], "{mode_name}");
        // Verify trailing 2-byte big-endian seeded CRC32.
        let body_end = datagram.len() - 2;
        assert_eq!(
            &datagram[body_end..],
            &soe_crc16_trailer(&datagram[..body_end], codec_auto.crc_seed),
            "{mode_name}"
        );

        // Verify the compression flag inside the XOR-decrypted payload.
        let mut decrypted = datagram[2..body_end].to_vec();
        xor_decrypt(&mut decrypted, codec_auto.crc_seed);
        let expected_flag = if mode_name == "disabled" { 0x00 } else { 0x01 };
        assert_eq!(*decrypted.last().unwrap(), expected_flag, "{mode_name}");

        // Receiver decodes back to the exact original Reliable1 packet.
        let decoded = codec_auto.decode_datagram(&datagram).unwrap();
        assert_eq!(decoded, reliable, "{mode_name}");
    }

    // Compressed datagram must be significantly smaller than uncompressed datagram.
    let compressed_len = codec_auto.encode_datagram(&reliable).unwrap().len();
    let raw_len = codec_disabled.encode_datagram(&reliable).unwrap().len();
    assert!(compressed_len < raw_len / 2);
}

#[test]
fn tampered_bytes_or_wrong_seed_rejected_by_crc32() {
    let codec = SoeSessionCodec::new(7, 0x55AA_1234);
    let pkt = SoePacket::AckAll1 { seq: 19 };
    let datagram = codec.encode_datagram(&pkt).unwrap();

    // Flipping any byte in the datagram must fail CRC verification.
    for idx in 0..datagram.len() {
        let mut tampered = datagram.clone();
        tampered[idx] ^= 0x01;
        let err = codec.decode_datagram(&tampered).unwrap_err();
        assert!(
            matches!(err, SoeError::CrcMismatch { .. }),
            "expected CrcMismatch when flipping byte {idx}, got {err:?}"
        );
    }

    // Different crc_seed must also fail.
    let wrong_seed = SoeSessionCodec::new(7, 0x55AA_1235);
    assert!(matches!(
        wrong_seed.decode_datagram(&datagram),
        Err(SoeError::CrcMismatch { .. })
    ));
}

#[test]
fn channel1_control_packets_multi_and_group_round_trip() {
    let codec = SoeSessionCodec::new(99, 0xDEAD_C0DE);

    // Disconnect, KeepAlive, AckAll1
    for pkt in [
        SoePacket::Disconnect {
            conn_id: 99,
            reason: 6,
        },
        SoePacket::KeepAlive,
        SoePacket::AckAll1 { seq: 0x0102 },
    ] {
        let wire = codec.encode_datagram(&pkt).unwrap();
        assert_eq!(codec.decode_datagram(&wire).unwrap(), pkt);
    }

    // Group (0x19) inside Reliable1 (0x09), including a message >= 255 bytes to exercise 0xFF + u16_be.
    let msg1 = GameMessage::new(2, swg_op::CMD_SCENE_READY, vec![]).encode();
    let msg2 = GameMessage::new(6, swg_op::SCENE_CREATE_OBJECT_BY_CRC, vec![0x77; 280]).encode();
    let grouped = SoePacket::reliable_group(12, vec![msg1.clone(), msg2.clone()]).unwrap();
    let wire = codec.encode_datagram(&grouped).unwrap();
    assert!(wire.len() <= DEFAULT_MAX_PACKET_SIZE as usize);
    let decoded = codec.decode_datagram(&wire).unwrap();
    assert_eq!(decoded, grouped);

    let SoePacket::Reliable1 { seq, payload } = decoded else {
        panic!("expected Reliable1");
    };
    assert_eq!(seq, 12);
    let unpacked = SoePacket::unpack_reliable_payload(&payload).unwrap();
    assert_eq!(unpacked, vec![msg1.clone(), msg2]);

    // Multi (0x03) bundling an AckAll1 and two Reliable1 packets in a single UDP datagram.
    let multi = SoePacket::Multi {
        packets: vec![
            SoePacket::AckAll1 { seq: 11 },
            SoePacket::Reliable1 {
                seq: 13,
                payload: msg1,
            },
            SoePacket::Reliable1 {
                seq: 14,
                payload: GameMessage::new(1, swg_op::SCENE_END_BASELINES, vec![0; 8]).encode(),
            },
        ],
    };
    let multi_wire = codec.encode_datagram(&multi).unwrap();
    assert_eq!(codec.decode_datagram(&multi_wire).unwrap(), multi);
}

#[test]
fn fragmentation_and_out_of_order_reassembly_with_seq_wrap() {
    let codec = SoeSessionCodec::new(42, 0x1357_2468);
    let large_body: Vec<u8> = (0..1800)
        .map(|i| ((i * 73 + 19) & 0xFF) as u8)
        .collect();
    let large_msg = GameMessage::new(40, swg_op::BASELINES_MESSAGE, large_body).encode();

    // Start right near u16::MAX to test sequence wrap-around.
    let chunk_limit = codec.max_fragment_chunk_len();
    let (fragments, next_seq) = fragment_payload(0xFFFE, &large_msg, chunk_limit).unwrap();
    assert!(fragments.len() >= 4);
    assert_eq!(next_seq, 0xFFFEu16.wrapping_add(fragments.len() as u16));

    // Verify first fragment begins with u32_be total length and every fragment fits in 496B MTU.
    let mut wire_datagrams = Vec::new();
    for (idx, frag) in fragments.iter().enumerate() {
        if idx == 0 {
            let SoePacket::Fragment1 { data, .. } = frag else {
                panic!("expected Fragment1");
            };
            let declared_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
            assert_eq!(declared_len, large_msg.len());
        }
        let datagram = codec.encode_datagram(frag).unwrap();
        assert!(datagram.len() <= DEFAULT_MAX_PACKET_SIZE as usize);
        wire_datagrams.push(datagram);
    }

    // Deliver fragment 0, then remaining fragments in reverse order to exercise buffering.
    let mut reassembler = FragmentReassembler::new();
    let mut delivery_order = vec![0];
    delivery_order.extend((1..wire_datagrams.len()).rev());

    let mut completed = None;
    for idx in delivery_order {
        let pkt = codec.decode_datagram(&wire_datagrams[idx]).unwrap();
        let SoePacket::Fragment1 { seq, data } = pkt else {
            panic!("expected Fragment1");
        };
        if let Some(payload) = reassembler.push(seq, &data).unwrap() {
            completed = Some(payload);
        }
    }

    let assembled = completed.expect("fragments should reassemble completely");
    assert_eq!(assembled, large_msg);
    let decoded_msg = GameMessage::decode(&assembled).unwrap();
    assert_eq!(decoded_msg.cmd_crc, swg_op::BASELINES_MESSAGE);
    assert_eq!(decoded_msg.operand_count, 40);
}

#[test]
fn chained_xor_is_deterministic_and_depends_on_previous_ciphertext_block() {
    let seed = 0x0102_0304u32;
    let mut buf = vec![0u8; 10];
    xor_encrypt(&mut buf, seed);

    // Block 0: 0 ^ seed = seed
    assert_eq!(&buf[0..4], &seed.to_le_bytes());
    // Block 1: 0 ^ block0_cipher = seed
    assert_eq!(&buf[4..8], &seed.to_le_bytes());
    // Tail bytes: 0 ^ (key & 0xFF) = 0x04
    assert_eq!(&buf[8..10], &[0x04, 0x04]);

    xor_decrypt(&mut buf, seed);
    assert_eq!(buf, vec![0u8; 10]);

    // Sanity check CRC determinism
    assert_ne!(soe_crc32(b"abc", 1), soe_crc32(b"abc", 2));
}

#[test]
fn multi_members_have_a_single_length_byte() {
    let member = |len: usize| SoePacket::Raw(vec![0x41; len]);

    // 255 is an ordinary length, followed directly by the member.
    let multi = SoePacket::Multi {
        packets: vec![member(254), member(255), SoePacket::KeepAlive],
    };
    let wire = multi.encode_inner().unwrap();
    assert_eq!(wire[..3], [0x00, soe_op::MULTI, 254]);
    assert_eq!(wire[3 + 254..][..3], [0xFF, 0x41, 0x41]);
    assert_eq!(wire[3 + 254 + 1 + 255..], [2, 0x00, soe_op::KEEP_ALIVE]);
    assert_eq!(SoePacket::decode_inner(&wire).unwrap(), multi);

    let too_long = SoePacket::Multi {
        packets: vec![member(256)],
    };
    assert!(matches!(
        too_long.encode_inner(),
        Err(SoeError::MultiMemberTooLarge(256))
    ));
    assert!(matches!(
        SoePacket::decode_inner(&wire[..3 + 254 + 1 + 254]),
        Err(SoeError::Truncated { .. })
    ));

    // In a Group the same byte announces a 16-bit length.
    let group = SoePacket::Group {
        messages: vec![vec![0x41; 254], vec![0x42; 255]],
    };
    let wire = group.encode_inner().unwrap();
    assert_eq!(wire[2], 254);
    assert_eq!(wire[3 + 254..][..4], [0xFF, 0x00, 0xFF, 0x42]);
    assert_eq!(SoePacket::decode_inner(&wire).unwrap(), group);
}

/// The first fragment of a message of `total` bytes.
fn first_fragment(total: usize, content: &[u8]) -> Vec<u8> {
    [&(total as u32).to_be_bytes(), content].concat()
}

#[test]
fn an_unfragmented_packet_cannot_interrupt_a_fragmented_message() {
    let mut reassembler = FragmentReassembler::new();
    assert!(reassembler.accept_unfragmented(0).is_ok());

    assert!(reassembler.push(1, &first_fragment(6, b"abc")).unwrap().is_none());
    assert!(reassembler.push(3, b"f").unwrap().is_none());
    assert!(matches!(
        reassembler.accept_unfragmented(2),
        Err(SoeError::FragmentInterrupted { seq: 2 })
    ));

    // Nothing of the interrupted message leaks into the next one.
    assert!(!reassembler.in_progress());
    assert_eq!(reassembler.buffered_bytes(), 0);
    assert!(reassembler.push(2, &first_fragment(2, b"x")).unwrap().is_none());
    assert_eq!(reassembler.push(3, b"y").unwrap().unwrap(), b"xy");
    assert!(reassembler.accept_unfragmented(4).is_ok());
}

#[test]
fn everything_a_reassembler_buffers_is_capped_together() {
    let chunk = vec![7u8; 60_000];
    let mut reassembler = FragmentReassembler::new();
    let first = first_fragment(MAX_REASSEMBLED_BYTES, &chunk);
    assert!(reassembler.push(0, &first).unwrap().is_none());

    // Fragment 1 never comes, so none of these can join the message.
    let error = (2..=u16::MAX / 2)
        .find_map(|seq| {
            let result = reassembler.push(seq, &chunk);
            assert!(reassembler.buffered_bytes() <= MAX_REASSEMBLED_BYTES);
            result.err()
        })
        .expect("the buffer is bounded");
    assert!(matches!(error, SoeError::InvalidFragment(_)), "{error}");
    assert_eq!(reassembler.buffered_bytes(), 0);

    // A repeated fragment replaces itself, and one that was already used is dropped.
    assert!(reassembler.push(0, &first).unwrap().is_none());
    for _ in 0..200 {
        assert!(reassembler.push(5, &chunk).unwrap().is_none());
        assert!(reassembler.push(0, &chunk).unwrap().is_none());
    }
    assert_eq!(reassembler.buffered_bytes(), 2 * chunk.len());
}

#[test]
fn fragments_that_arrive_in_order_share_the_cap_with_the_waiting_ones() {
    let chunk = vec![7u8; 60_000];
    let mut reassembler = FragmentReassembler::new();
    let first = first_fragment(MAX_REASSEMBLED_BYTES, &chunk);
    assert!(reassembler.push(0, &first).unwrap().is_none());
    // Half of the budget waits far ahead, so the message itself cannot use all of it.
    let waiting = (MAX_REASSEMBLED_BYTES / 2 / chunk.len()) as u16;
    for seq in 1_000..1_000 + waiting {
        assert!(reassembler.push(seq, &chunk).unwrap().is_none());
    }
    let error = (1..1_000)
        .find_map(|seq| {
            let result = reassembler.push(seq, &chunk);
            assert!(reassembler.buffered_bytes() <= MAX_REASSEMBLED_BYTES);
            result.err()
        })
        .expect("the buffer is bounded");
    assert!(error.to_string().contains("exceeds limit"), "{error}");
    assert_eq!(reassembler.buffered_bytes(), 0);
}
