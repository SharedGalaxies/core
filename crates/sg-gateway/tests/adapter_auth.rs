//! Origin Adapters prove which Origin Galaxy they speak for before its id is reserved for them.

mod support;

use std::time::{SystemTime, UNIX_EPOCH};

use sg_gateway::{GatewayConfig, GatewayServer, SpaceGatewayHandler};
use sg_proto::{AdapterHello, ErrorCode, WireFormat};
use sg_space::{
    AdapterTokenClaims, AdapterTokenIssuer, AdapterTokenVerifier, SpaceManager, StubTokenIssuer,
    VisitTokenClaims, VisitTokenVerifier,
};
use support::{hello, start, TestAdapter, BOTH_FORMATS};

const SEED: [u8; 32] = [42; 32];
const RESTO: &str = "restoration";

fn unix_now() -> u64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since_epoch.as_secs()
}

fn token(seed: [u8; 32], galaxy: &str, expires_at_unix: u64) -> String {
    AdapterTokenIssuer::from_seed(seed).issue(&AdapterTokenClaims {
        origin_galaxy_id: galaxy.into(),
        issued_at_unix: 0,
        expires_at_unix,
        ..Default::default()
    })
}

fn hello_with(auth_token: String) -> AdapterHello {
    AdapterHello {
        auth_token,
        ..hello(RESTO)
    }
}

async fn authenticated_core() -> GatewayServer {
    let key = AdapterTokenIssuer::from_seed(SEED).verifying_key();
    let manager = SpaceManager::new(VisitTokenVerifier::new([key]));
    let handler = SpaceGatewayHandler::authenticated(manager, AdapterTokenVerifier::new([key]));
    start(GatewayConfig::new(handler)).await
}

#[tokio::test]
async fn only_a_token_for_the_named_origin_galaxy_opens_a_connection() {
    let gateway = authenticated_core().await;
    let later = unix_now() + 300;
    let visit_token = StubTokenIssuer::from_seed(SEED).issue(&VisitTokenClaims {
        origin_galaxy_id: RESTO.into(),
        canonical_character_id: "han".into(),
        space_id: "cantina".into(),
        issued_at_unix: 0,
        expires_at_unix: later,
        ..Default::default()
    });

    for format in BOTH_FORMATS {
        for (case, refused) in [
            ("missing", String::new()),
            ("untrusted issuer", token([1; 32], RESTO, later)),
            ("another galaxy", token(SEED, "swg-source", later)),
            ("expired", token(SEED, RESTO, unix_now())),
            ("a visit token", visit_token.clone()),
        ] {
            let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;
            let seq = adapter.send(0, hello_with(refused)).await;
            let error = adapter
                .expect_rejection(ErrorCode::InvalidAdapterToken)
                .await;
            assert_eq!(error.request_seq, seq, "{case}");
        }
    }

    let mut adapter = TestAdapter::open(gateway.local_addr(), WireFormat::Json).await;
    adapter
        .say_hello(hello_with(token(SEED, RESTO, later)))
        .await;
    adapter.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn an_unauthenticated_peer_never_holds_an_origin_galaxy_id() {
    let gateway = authenticated_core().await;
    let genuine = || hello_with(token(SEED, RESTO, unix_now() + 300));

    // The squatter has its refusal but keeps its socket open, so its connection still lingers.
    let mut squatter = TestAdapter::open(gateway.local_addr(), WireFormat::Protobuf).await;
    squatter.send(0, hello_with(String::new())).await;
    let refusal = squatter.receive_error().await;
    assert_eq!(refusal.code(), ErrorCode::InvalidAdapterToken);

    let mut origin = TestAdapter::open(gateway.local_addr(), WireFormat::Protobuf).await;
    origin.say_hello(genuine()).await;

    // While the id is held, a peer without a token does not even learn that it is in use.
    let mut prober = TestAdapter::open(gateway.local_addr(), WireFormat::Protobuf).await;
    prober.send(0, hello_with(String::new())).await;
    prober
        .expect_rejection(ErrorCode::InvalidAdapterToken)
        .await;
    let mut twin = TestAdapter::open(gateway.local_addr(), WireFormat::Protobuf).await;
    twin.send(0, genuine()).await;
    twin.expect_rejection(ErrorCode::DuplicateOriginGalaxy)
        .await;

    origin.expect_heartbeat_echo().await;
}
