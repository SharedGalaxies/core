use std::collections::BTreeSet;

use ed25519_dalek::SigningKey;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sg_modules::MissingSupport;
use sg_platform_api::client::{ListingQuery, PlatformClient};
use sg_platform_api::{
    signed, Access, ClientError, ConsentedCharacter, DefaultPolicy, EntryVerdict, GalaxyPolicy,
    ListingDetail, NodeHeartbeat, OwnerPassport, PresenceKey, Provenance, PublicPassport, Rule,
    RuleChoice, SpaceStatus, Target, VisitGrant, VisitRequest,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

fn wire<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: T, json: Value) {
    assert_eq!(serde_json::to_value(&value).unwrap(), json);
    assert_eq!(serde_json::from_value::<T>(json).unwrap(), value);
}

#[test]
fn enums_are_tagged_as_the_contract_says() {
    wire(
        Provenance::Origin {
            galaxy_id: "lowlight".into(),
        },
        json!({"kind": "origin", "galaxy_id": "lowlight"}),
    );
    wire(Provenance::SharedSpaces, json!({"kind": "shared_spaces"}));
    wire(Provenance::SelfAuthored, json!({"kind": "self_authored"}));
    wire(
        Target::Tag("lowlight/harbor-days".into()),
        json!({"kind": "tag", "id": "lowlight/harbor-days"}),
    );
    wire(
        Access::Guild {
            slug: "the-long-table".into(),
        },
        json!({"kind": "guild", "slug": "the-long-table"}),
    );
    wire(
        SpaceStatus::Open {
            visitors: 18,
            max_visitors: 64,
            galaxies: BTreeSet::from(["tidewater".to_owned(), "lowlight".to_owned()]),
        },
        json!({"kind": "open", "visitors": 18, "max_visitors": 64,
               "galaxies": ["lowlight", "tidewater"]}),
    );
    wire(EntryVerdict::NotApproved, json!({"kind": "not_approved"}));
    let watches = EntryVerdict::SpectatorOnly {
        galaxy: MissingSupport::default(),
        client: MissingSupport::default(),
    };
    let nothing = json!({"requirements": [], "asset_packs": []});
    let json = json!({"kind": "spectator_only", "galaxy": nothing, "client": nothing});
    wire(watches, json);
    wire(EntryVerdict::Unknown, json!({"kind": "unknown"}));
    wire(
        EntryVerdict::Unsupported {
            galaxy: MissingSupport {
                requirements: vec!["sg.server.script.dance.v1".into()],
                asset_packs: vec!["sg.shared.assets.stage.v1".into()],
            },
            client: MissingSupport::default(),
        },
        json!({"kind": "unsupported",
               "galaxy": {"requirements": ["sg.server.script.dance.v1"], "asset_packs": ["sg.shared.assets.stage.v1"]},
               "client": {"requirements": [], "asset_packs": []}}),
    );
    wire(
        GalaxyPolicy {
            entry: DefaultPolicy::DefaultAllow,
            terminal: DefaultPolicy::DefaultDeny,
        },
        json!({"entry": "default_allow", "terminal": "default_deny"}),
    );
    wire(RuleChoice { rule: Rule::Block }, json!({"rule": "block"}));
    wire(
        ListingDetail::LookingFor {
            galaxies: vec![],
            expires_at_unix: 9,
        },
        json!({"kind": "looking_for", "galaxies": [], "expires_at_unix": 9}),
    );
}

#[test]
fn a_public_passport_has_no_field_that_hints_at_something_left_out() {
    let passport = PublicPassport {
        handle: "mirren".into(),
        display_name: "Mirren".into(),
        role: String::new(),
        tagline: String::new(),
        plays_as: vec![],
        around: String::new(),
        communities: vec![],
        characters: vec![],
        interests: vec![],
        history: vec![],
    };
    let json = serde_json::to_value(passport).unwrap();
    let fields: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let expected = [
        "around",
        "characters",
        "communities",
        "display_name",
        "handle",
        "history",
        "interests",
        "plays_as",
        "role",
        "tagline",
    ];
    assert_eq!(fields, expected);
}

/// What was stored or exported before these fields existed can still be read.
#[test]
fn a_passport_and_a_listing_from_before_interests_are_still_read() {
    let public = json!({
        "handle": "mirren", "display_name": "Mirren", "role": "", "tagline": "", "plays_as": [],
        "around": "", "communities": [], "characters": [], "history": [],
    });
    let owner = json!({
        "as_others_see_it": public, "published": true, "show_hosted": false, "characters": [],
        "links": [],
    });
    let owner: OwnerPassport = serde_json::from_value(owner).unwrap();
    assert!(!owner.discoverable);
    assert!(owner.interests.is_empty() && owner.as_others_see_it.interests.is_empty());

    let discord = json!({
        "kind": "discord", "invite_url": "https://discord.gg/abc", "members": null,
        "confirmed_by": ["lowlight"],
    });
    let discord: ListingDetail = serde_json::from_value(discord).unwrap();
    assert!(matches!(discord, ListingDetail::Discord { galaxies, .. } if galaxies.is_empty()));
}

#[test]
fn a_presence_mark_is_for_one_character_in_one_room_of_one_heartbeat() {
    let key = PresenceKey::from_bytes([1; 32]);
    let mark = key.mark("boot", 1, "cantina", "lowlight", "501");
    assert_eq!(mark, key.mark("boot", 1, "cantina", "lowlight", "501"));
    assert_eq!(mark.len(), 16);
    for other in [
        key.mark("boot", 2, "cantina", "lowlight", "501"),
        key.mark("boot-2", 1, "cantina", "lowlight", "501"),
        key.mark("boot", 1, "market", "lowlight", "501"),
        key.mark("boot", 1, "cantina", "tidewater", "501"),
        key.mark("boot", 1, "cantina", "lowlight", "502"),
        key.mark("boot", 1, "cantinal", "owlight", "501"),
        key.mark("boot", 1, "cantina", "lowlight5", "01"),
    ] {
        assert_ne!(mark, other);
    }
}

/// Everything but the key is in the heartbeat or in public.
#[test]
fn a_presence_mark_says_nothing_to_whoever_lacks_the_key() {
    let [key, other] = [[1; 32], [2; 32]].map(PresenceKey::from_bytes);
    let mark = |key: &PresenceKey| key.mark("boot", 1, "cantina", "lowlight", "501");
    assert_ne!(mark(&key), mark(&other));
    let candidates: BTreeSet<String> = (0..1000)
        .map(|id| other.mark("boot", 1, "cantina", "lowlight", &id.to_string()))
        .collect();
    assert_eq!(candidates.len(), 1000);
    assert!(!candidates.contains(&mark(&key)));
}

#[test]
fn a_galaxy_may_leave_out_guild_and_history() {
    let character: ConsentedCharacter =
        serde_json::from_value(json!({"shell": {"canonical_character_id": "501"}})).unwrap();
    assert_eq!(character.origin_guild_id, None);
    assert!(character.history.is_empty());
}

fn grant() -> VisitGrant {
    VisitGrant {
        space_id: "classic-cantina".into(),
        gateway_url: "wss://node-1.example.org".into(),
        node_audience: "node-1".into(),
        visit_token: "sgvt2.secret".into(),
        expires_at_unix: 120,
    }
}

#[test]
fn credentials_do_not_show_in_debug_output() {
    let shown = format!("{:?}", grant());
    assert!(shown.contains("classic-cantina"));
    assert!(!shown.contains("sgvt2"), "{shown}");
    let client = PlatformClient::new("http://127.0.0.1:1")
        .unwrap()
        .with_adapter_token("lowlight", "sg-adapter-v2:secret");
    let shown = format!("{client:?}");
    assert!(shown.contains("lowlight"));
    assert!(!shown.contains("sg-adapter"), "{shown}");
}

#[test]
fn a_refusal_says_what_the_platform_says_about_it() {
    let refused = |details: Option<Value>| {
        let error = sg_platform_api::ErrorDetail {
            code: "requirements_missing".into(),
            message: "The galaxy or client lacks something.".into(),
            details,
        };
        ClientError::Refused { status: 409, error }.to_string()
    };
    let plain = "the Platform refused with 409 `requirements_missing`: The galaxy or client lacks \
                 something.";
    for nothing in [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!([])),
        Some(json!("")),
    ] {
        assert_eq!(refused(nothing), plain);
    }
    let missing = json!({ "client": ["sg.shared.capability.scene.v1"] });
    assert_eq!(
        refused(Some(missing)),
        format!(r#"{plain} ({{"client":["sg.shared.capability.scene.v1"]}})"#)
    );
}

#[test]
fn the_client_speaks_plaintext_only_to_this_host() {
    for url in [
        "https://platform.example.org",
        "https://platform.example.org:8443/",
        "http://127.0.0.1:7800",
        "http://localhost:7800",
        "http://[::1]:7800",
    ] {
        assert!(PlatformClient::new(url).is_ok(), "{url}");
    }
    for url in [
        "http://platform.example.org",
        "http://localhost.example.org",
        "http://127.0.0.1.example.org",
        "http://192.168.0.7",
        "ftp://localhost",
        "https://user:pass@platform.example.org",
        "https://platform.example.org/elsewhere",
        "platform.example.org",
    ] {
        let refused = PlatformClient::new(url);
        assert!(matches!(refused, Err(ClientError::InvalidUrl)), "{url}");
    }
}

/// Answers one request with `response` and hands over what was asked.
async fn answer_once(response: String) -> (String, oneshot::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let read = stream.read(&mut buffer).await.unwrap();
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request).into_owned();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map_or(0, |length| length.parse().unwrap());
            if body.len() >= length {
                break;
            }
        }
        let _ = sender.send(String::from_utf8(request).unwrap());
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    (url, receiver)
}

fn http(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn a_visit_token_is_asked_for_in_the_galaxys_name() {
    let body = serde_json::to_string(&grant()).unwrap();
    let (url, asked) = answer_once(http("201 Created", "", &body)).await;
    let client = PlatformClient::new(&url)
        .unwrap()
        .with_adapter_token("lowlight", "sg-adapter-v2:abc");
    let request = VisitRequest {
        canonical_character_id: "501".into(),
        origin_guild_id: None,
        client: None,
    };
    // A space ID stays one path segment, whatever is in it.
    let answer = client.visit_token("a/../b?c", &request).await;
    assert_eq!(answer, Ok(grant()));
    let asked = asked.await.unwrap();
    assert!(
        asked.starts_with("POST /api/v1/spaces/a%2F..%2Fb%3Fc/visit-token HTTP/1.1"),
        "{asked}"
    );
    assert!(asked.contains("authorization: Bearer sg-adapter-v2:abc"));
    assert!(asked.contains("sg-origin-galaxy: lowlight"));
}

#[tokio::test]
async fn a_heartbeat_is_sealed_with_the_nodes_key() {
    let (url, asked) = answer_once(http("204 No Content", "", "")).await;
    let key = SigningKey::from_bytes(&[3; 32]);
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: "platform.example.org".into(),
        boot_id: "b1".into(),
        seq: 4,
        sent_at_unix: 1_000,
        spaces: Vec::new(),
    };
    let client = PlatformClient::new(&url).unwrap();
    assert_eq!(client.heartbeat(&key, &heartbeat).await, Ok(()));
    let asked = asked.await.unwrap();
    assert!(
        asked.starts_with("POST /api/v1/nodes/node-1/heartbeat "),
        "{asked}"
    );
    let body: Value = serde_json::from_str(asked.split_once("\r\n\r\n").unwrap().1).unwrap();
    let sealed = body["heartbeat"].as_str().unwrap();
    let opened = signed::open::<NodeHeartbeat>(sealed, &[key.verifying_key()]).unwrap();
    assert_eq!(opened.record, heartbeat);
}

#[tokio::test]
async fn lists_say_how_to_go_on() {
    let (url, asked) = answer_once(http("200 OK", "sg-next-before: c2\r\n", "[]")).await;
    let query = ListingQuery {
        tag: Some("entertainers".into()),
        limit: Some(20),
        ..Default::default()
    };
    let page = PlatformClient::new(&url)
        .unwrap()
        .communities(&query)
        .await
        .unwrap();
    assert_eq!(page.next.as_deref(), Some("c2"));
    let asked = asked.await.unwrap();
    assert!(
        asked.starts_with("GET /api/v1/communities?tag=entertainers&limit=20 "),
        "{asked}"
    );
}

#[tokio::test]
async fn refusals_redirects_and_nonsense_are_told_apart() {
    let refusal = r#"{"error":{"code":"guild_members_only","message":"Guild members only."}}"#;
    let (url, _) = answer_once(http("403 Forbidden", "", refusal)).await;
    let answer = PlatformClient::new(&url)
        .unwrap()
        .spaces(Some("lowlight"))
        .await;
    assert!(
        matches!(&answer, Err(ClientError::Refused { status: 403, error }) if error.code == "guild_members_only"),
        "{answer:?}"
    );

    // Followed, this would lead to a port where nobody listens.
    let elsewhere = "location: http://127.0.0.1:1/\r\n";
    let (url, _) = answer_once(http("307 Temporary Redirect", elsewhere, "")).await;
    let answer = PlatformClient::new(&url).unwrap().tags().await;
    assert!(
        matches!(answer, Err(ClientError::Refused { status: 307, .. })),
        "{answer:?}"
    );

    let (url, _) = answer_once(http("200 OK", "", "<html>")).await;
    let answer = PlatformClient::new(&url).unwrap().tags().await;
    assert_eq!(answer, Err(ClientError::Unreadable));

    let answer = PlatformClient::new("http://127.0.0.1:1")
        .unwrap()
        .tags()
        .await;
    assert_eq!(answer, Err(ClientError::Unreachable));
}
