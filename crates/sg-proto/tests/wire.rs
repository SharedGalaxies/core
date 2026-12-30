//! Both wire formats, checked against fixed frames that any Protobuf implementation must agree on.

use sg_proto::{
    AdapterHello, EnterSpaceRequest, ErrorCode, ErrorResponse, Heartbeat, ModuleFrame, Payload,
    Posture, PostureChange, SgEnvelope, SuiResponse, WireFormat,
};

fn decode_json(json: &str) -> Result<SgEnvelope, sg_proto::WireError> {
    WireFormat::Json.decode(json.as_bytes())
}

fn heartbeat() -> SgEnvelope {
    SgEnvelope {
        protocol_version: 1,
        seq: 7,
        visit_id: 0,
        payload: Some(Payload::Heartbeat(Heartbeat {
            nonce: 300,
            sent_at_ms: 0,
        })),
    }
}

#[test]
fn protobuf_frames_use_the_documented_field_numbers() {
    // 1: varint 1 | 2: varint 7 | 12: 3 bytes { 1: varint 300 }
    let expected = [0x08, 0x01, 0x10, 0x07, 0x62, 0x03, 0x08, 0xac, 0x02];

    assert_eq!(WireFormat::Protobuf.encode(&heartbeat()).unwrap(), expected);
    assert_eq!(WireFormat::Protobuf.decode(&expected).unwrap(), heartbeat());
}

#[test]
fn json_frames_use_schema_field_names_and_string_64_bit_integers() {
    let expected = r#"{"protocol_version":1,"seq":"7","visit_id":"0","heartbeat":{"nonce":"300","sent_at_ms":"0"}}"#;

    let encoded = WireFormat::Json.encode(&heartbeat()).unwrap();

    assert_eq!(String::from_utf8(encoded).unwrap(), expected);
    assert_eq!(decode_json(expected).unwrap(), heartbeat());
}

#[test]
fn json_accepts_the_default_output_of_other_protobuf_libraries() {
    // lowerCamelCase names, default values omitted.
    let json = r#"{"protocolVersion":1,"seq":"9","adapterHello":{
        "originGalaxyId":"swg-source","assetPacks":["sg.shared.assets.classic_base.v1"]}}"#;

    assert_eq!(
        decode_json(json).unwrap(),
        SgEnvelope {
            protocol_version: 1,
            seq: 9,
            visit_id: 0,
            payload: Some(Payload::AdapterHello(AdapterHello {
                origin_galaxy_id: "swg-source".into(),
                asset_packs: vec!["sg.shared.assets.classic_base.v1".into()],
                ..Default::default()
            })),
        }
    );
}

#[test]
fn json_accepts_numeric_64_bit_integers() {
    let json = r#"{"protocol_version":1,"seq":7,"heartbeat":{"nonce":300}}"#;

    assert_eq!(decode_json(json).unwrap(), heartbeat());
}

#[test]
fn json_64_bit_integers_keep_full_precision() {
    let mut envelope = heartbeat();
    envelope.visit_id = u64::MAX;

    let encoded = WireFormat::Json.encode(&envelope).unwrap();

    assert!(String::from_utf8_lossy(&encoded).contains(r#""visit_id":"18446744073709551615""#));
    assert_eq!(WireFormat::Json.decode(&encoded).unwrap(), envelope);
}

#[test]
fn json_enums_are_written_by_name_and_read_by_name_or_number() {
    let sitting = SgEnvelope {
        payload: Some(Payload::PostureChange(PostureChange {
            posture: Posture::Sitting.into(),
            ..Default::default()
        })),
        ..heartbeat()
    };

    let encoded = WireFormat::Json.encode(&sitting).unwrap();

    assert!(String::from_utf8_lossy(&encoded)
        .contains(r#""posture_change":{"posture":"POSTURE_SITTING","recipient_visit_ids":[]}"#));
    for posture in [r#""POSTURE_SITTING""#, "4"] {
        let json = format!(
            r#"{{"protocol_version":1,"seq":"7","posture_change":{{"posture":{posture}}}}}"#
        );
        assert_eq!(decode_json(&json).unwrap(), sitting);
    }
}

#[test]
fn enum_values_from_a_newer_schema_survive_both_formats() {
    let envelope = SgEnvelope {
        payload: Some(Payload::PostureChange(PostureChange {
            posture: 77,
            ..Default::default()
        })),
        ..heartbeat()
    };

    for format in [WireFormat::Protobuf, WireFormat::Json] {
        let encoded = format.encode(&envelope).unwrap();
        assert_eq!(format.decode(&encoded).unwrap(), envelope, "{format:?}");
    }
}

#[test]
fn json_bytes_are_base64() {
    // RFC 4648 section 10 test vectors.
    for (bytes, base64) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        let json = format!(
            r#"{{"protocol_version":1,"seq":"1","visit_id":"0","module_frame":{{"module_id":"sg.shared.capability.entertain.v1","message_type":2,"payload":"{base64}"}}}}"#
        );
        let envelope = SgEnvelope {
            protocol_version: 1,
            seq: 1,
            visit_id: 0,
            payload: Some(Payload::ModuleFrame(ModuleFrame {
                module_id: "sg.shared.capability.entertain.v1".into(),
                message_type: 2,
                payload: bytes.into(),
            })),
        };

        assert_eq!(decode_json(&json).unwrap(), envelope);
        assert_eq!(
            String::from_utf8(WireFormat::Json.encode(&envelope).unwrap()).unwrap(),
            json
        );
    }
}

#[test]
fn json_base64_accepts_url_safe_and_unpadded_input_and_rejects_garbage() {
    let decode = |payload: &str| {
        decode_json(&format!(r#"{{"module_frame":{{"payload":"{payload}"}}}}"#)).map(|envelope| {
            match envelope.payload {
                Some(Payload::ModuleFrame(frame)) => frame.payload,
                other => panic!("unexpected payload {other:?}"),
            }
        })
    };

    assert_eq!(decode("+/8=").unwrap(), [0xfb, 0xff]);
    assert_eq!(decode("-_8").unwrap(), [0xfb, 0xff]);
    for garbage in ["Z", "Zg==Zg==", "Zm9v====", "Z*==", "é"] {
        assert!(decode(garbage).is_err(), "{garbage:?} should be rejected");
    }
}

#[test]
fn an_unselected_list_row_differs_from_the_first_row() {
    for selected_index in [None, Some(0)] {
        let envelope = SgEnvelope {
            payload: Some(Payload::SuiResponse(SuiResponse {
                selected_index,
                ..Default::default()
            })),
            ..heartbeat()
        };
        for format in [WireFormat::Protobuf, WireFormat::Json] {
            let encoded = format.encode(&envelope).unwrap();
            assert_eq!(format.decode(&encoded).unwrap(), envelope, "{format:?}");
        }
    }
}

#[test]
fn unknown_message_fields_are_ignored() {
    let json = r#"{"protocol_version":1,"seq":"7","heartbeat":{"nonce":"300","added_later":true}}"#;
    let protobuf = [
        0x08, 0x01, 0x10, 0x07, 0x62, 0x05, 0x08, 0xac, 0x02, 0x78, 0x01,
    ];

    assert_eq!(decode_json(json).unwrap(), heartbeat());
    assert_eq!(WireFormat::Protobuf.decode(&protobuf).unwrap(), heartbeat());
}

#[test]
fn unknown_envelope_fields_are_ignored() {
    let json = |fields: &str| format!(r#"{{"protocol_version":1,"seq":"7",{fields}}}"#);
    let known = r#""heartbeat":{"nonce":"300"}"#;

    for unknown in [
        r#""future_field":123"#,
        r#""futurePayload":{"nested":[1]},"another":null"#,
    ] {
        for fields in [format!("{known},{unknown}"), format!("{unknown},{known}")] {
            assert_eq!(decode_json(&json(&fields)).unwrap(), heartbeat());
        }
    }
}

#[test]
fn a_payload_from_a_newer_schema_decodes_as_absent_in_both_formats() {
    let absent = SgEnvelope {
        payload: None,
        ..heartbeat()
    };
    // Field 98, an empty message.
    let protobuf = [0x08, 0x01, 0x10, 0x07, 0x92, 0x06, 0x00];
    let json = r#"{"protocol_version":1,"seq":"7","future_payload":{}}"#;

    assert_eq!(WireFormat::Protobuf.decode(&protobuf).unwrap(), absent);
    assert_eq!(decode_json(json).unwrap(), absent);
}

#[test]
fn malformed_frames_are_errors() {
    assert!(WireFormat::Protobuf.decode(&[0xff, 0xff, 0xff]).is_err());
    for json in [
        "",
        "not json",
        "[]",
        r#"{"protocol_version":"one"}"#,
        r#"{"protocol_version":1,"heartbeat":{},"leave_space":{}}"#,
        r#"{"protocol_version":1,"heartbeat":{"nonce":-1}}"#,
        r#"{"protocol_version":1,"posture_change":{"posture":"POSTURE_LEVITATING"}}"#,
    ] {
        assert!(decode_json(json).is_err(), "{json:?} should be rejected");
    }
}

#[test]
fn a_json_payload_error_names_the_offending_field() {
    let error = decode_json(r#"{"protocol_version":1,"adapter_hello":{"origin_galaxy_id":5}}"#)
        .unwrap_err()
        .to_string();

    assert!(error.contains("expected a string"), "{error}");
}

#[test]
fn envelopes_can_be_built_from_payload_messages() {
    let envelope = SgEnvelope::new(
        3,
        42,
        EnterSpaceRequest {
            space_id: "cantina".into(),
            ..Default::default()
        },
    );

    assert_eq!(envelope.protocol_version, 1);
    assert_eq!((envelope.seq, envelope.visit_id), (3, 42));
    assert!(matches!(envelope.payload, Some(Payload::EnterSpace(_))));
}

#[test]
fn error_responses_expose_their_code() {
    let error = ErrorResponse::new(ErrorCode::UnknownSpace, "no such space").in_reply_to(12);

    assert_eq!(error.code(), ErrorCode::UnknownSpace);
    assert_eq!(error.request_seq, 12);
}
