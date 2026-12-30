//! Automated Cross-Codebase Cantina MVP Proof.
//!
//! Boots ONE live Rust `Shared Core` (compiled classic Tatooine cantina `.sgcol`), ONE SWG
//! Restoration (`4.1.0.0`) Origin Adapter on its own UDP IP/port, and ONE SWG Source
//! (`20100225-17:43`) Origin Adapter on its own UDP IP/port simultaneously, and verifies full
//! bidirectional play between Restoration and SWG Source wire clients.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_common::content_catalog::{classic_base_catalog, TemplateKind};
use sg_adapter_common::entry::{
    CharacterLifecycleState, EntryMode, ExitReason, InWorldGuardState, ReturnAction,
    ReturnCheckpoint,
};
use sg_adapter_common::installed::InstalledFiles;
use sg_adapter_common::soe_udp::swg_crc32_normalized;
use sg_adapter_restoration::dialect::{ClientDialect, ClientPermissions, Restoration};
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeError, EdgeEvent, RejectedMoves};
use sg_adapter_restoration::link::{EntryAdmission, LinkError};
use sg_adapter_restoration::presentation::Presenter;
use sg_adapter_restoration::sui_page::OpenPage;
use sg_adapter_restoration::test_client::{
    ClientLogin, ClientWorld, InstalledClient, Place, RestorationTestClient, SimulatedClient,
    WornItem,
};
use sg_adapter_restoration::wire::encode_customization;
use sg_adapter_swg_source::{SwgSourceDialect, SwgSourceEdgeAdapter, SwgSourceTestClient};
use sg_collision::{classic_cantina_collision, CollisionWorld};
use sg_gateway::{GatewayConfig, GatewayServer, SpaceGatewayHandler};
use sg_modules::{
    AssetPackRequirement, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_SCENE_V1, SYS_SPATIAL_V1,
    SYS_WORLD_V1,
};
use sg_proto::{
    CharacterShell, ErrorResponse, EventKind, EventKinds, ModerationAction, ModuleFrame, Posture,
    SuiButton, WearableSlot,
};
use sg_space::scene::fixture::{self, HALL, HUT, SPEEDER, STALL};
use sg_space::scene::{build, check_installed_world, installed_world_pack};
use sg_space::{
    AdapterTokenClaims, AdapterTokenIssuer, AdapterTokenVerifier, CharacterRef, ModuleContext,
    ModuleFrameOutcome, ModuleHandler, PackContents, SpaceConfig, SpaceManager, StubTokenIssuer,
    VisitTokenClaims, VisitTokenVerifier,
};

const CANTINA: &str = "classic-cantina";
const RESTO_GALAXY: &str = "restoration";
const SOURCE_GALAXY: &str = "swg-source";
const RESTO_EXCLUSIVE_ROBE: &str = "object/tangible/wearables/robe/shared_robe_mandalorian_s99.iff";
const RESTO_EXCLUSIVE_PACK: &str = "resto.shared.assets.mandalorian.v1";
const FOYER: u32 = 1;
const CANTINA_HALL: u32 = 2;
const STEP: Duration = Duration::from_millis(80);
const WALK_SPEED: f32 = 5.5;
/// Tighter range than the 22m cantina depth so out-of-range spatial chat filtering is testable.
const CANTINA_CHAT_RANGE_METERS: f32 = 10.0;

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([77; 32])
}

fn adapter_issuer() -> AdapterTokenIssuer {
    AdapterTokenIssuer::from_seed([78; 32])
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn start_cantina_core(moderators: &[(&str, &str)]) -> GatewayServer {
    start_cantina_core_with(moderators, |_| {}).await
}

async fn start_cantina_core_with(
    moderators: &[(&str, &str)],
    adjust: impl FnOnce(&mut SpaceManager),
) -> GatewayServer {
    let compiled_sgcol = classic_cantina_collision().to_bytes().unwrap();
    let collision = CollisionWorld::from_bytes(&compiled_sgcol).unwrap();
    let cantina = SpaceConfig {
        space_id: CANTINA.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: collision.into(),
        max_visitors: 64,
        spatial_chat_range: CANTINA_CHAT_RANGE_METERS,
        requirements: SpaceRequirements::new(
            [SYS_SPATIAL_V1],
            [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
        ),
        moderators: moderators
            .iter()
            .map(|(galaxy, character)| CharacterRef::new(*galaxy, *character))
            .collect(),
    };
    host_with(cantina, adjust).await
}

async fn host_with(space: SpaceConfig, adjust: impl FnOnce(&mut SpaceManager)) -> GatewayServer {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(space).unwrap();
    adjust(&mut manager);
    let verifier = AdapterTokenVerifier::new([adapter_issuer().verifying_key()]);
    let handler = SpaceGatewayHandler::authenticated(manager, verifier);
    GatewayServer::bind("127.0.0.1:0", GatewayConfig::new(handler))
        .await
        .unwrap()
}

fn core_client_config(core: &GatewayServer, galaxy: &str, name: &str) -> AdapterClientConfig {
    let token = adapter_issuer().issue(&AdapterTokenClaims {
        origin_galaxy_id: galaxy.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    });
    let mut event_kinds = EventKinds::default();
    event_kinds.declare(SYS_SPATIAL_V1, [farewell()]).unwrap();
    AdapterClientConfig::new(format!("ws://{}", core.local_addr()), galaxy, name, token)
        .with_event_kinds(event_kinds)
}

/// Restoration's clients have the exclusive robe installed, but the cantina does not admit it.
async fn start_restoration_adapter(core: &GatewayServer) -> EdgeAdapter {
    let mut catalog = classic_base_catalog();
    catalog.register(
        RESTO_EXCLUSIVE_PACK,
        RESTO_EXCLUSIVE_ROBE,
        TemplateKind::Wearable,
    );
    let installed = catalog.pack_ids();
    let mut config = EdgeConfig::classic(
        "127.0.0.1:0".parse().unwrap(),
        core_client_config(core, RESTO_GALAXY, "restoration-edge-mvp"),
        CANTINA,
    );
    config.presenter = Presenter::new(catalog, installed, SPECIES_HUMAN_MALE).unwrap();
    EdgeAdapter::start(config).await.unwrap()
}

async fn start_swg_source_adapter(core: &GatewayServer) -> SwgSourceEdgeAdapter {
    SwgSourceEdgeAdapter::start_classic(
        "127.0.0.1:0".parse().unwrap(),
        core_client_config(core, SOURCE_GALAXY, "swg-source-edge-mvp"),
        CANTINA,
    )
    .await
    .unwrap()
}

fn home_oid(galaxy: &str, character: &str) -> u64 {
    format!("{galaxy}:{character}")
        .bytes()
        .fold(55_000_000_000_u64, |acc, byte| {
            acc.wrapping_mul(131) % 90_000_000_007 + u64::from(byte)
        })
}

fn login_token(galaxy: &str, character: &str) -> Vec<u8> {
    format!("login-{galaxy}-{character}").into_bytes()
}

fn worn(pack: &str, path: &str, color: i32) -> WearableSlot {
    WearableSlot {
        asset_pack_id: pack.into(),
        template_path: path.into(),
        customization_vars: [("/private/index_color_1".into(), color)].into(),
    }
}

/// An item as a client of fork `D` finds it in its own installation.
fn expected_worn<D: InstalledClient>(path: &str, color: i32) -> WornItem {
    WornItem {
        template_crc: D::template(path),
        appearance: encode_customization(&[("/private/index_color_1".into(), color)].into()),
    }
}

fn restoration_shell(character: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: RESTO_GALAXY.into(),
        display_name: character.to_uppercase(),
        species_template: SPECIES_TWILEK_FEMALE.into(),
        scale: 0.93,
        customization_vars: [
            ("/shared_owner/index_color_skin".into(), 7),
            ("/shared_owner/blend_fat".into(), 200),
        ]
        .into(),
        wearables: vec![
            worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_SHIRT, 2),
            // Restoration-exclusive wearable in the middle of the outfit: SWG Source must filter
            // this out before CREO6 encoding so boots after it are NOT stripped!
            worn(RESTO_EXCLUSIVE_PACK, RESTO_EXCLUSIVE_ROBE, 5),
            worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_BOOTS, 12),
        ],
        title: "Restoration Ranger".into(),
        biography: "Visiting from SWG Restoration".into(),
    }
}

fn swg_source_shell(character: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: SOURCE_GALAXY.into(),
        display_name: character.to_uppercase(),
        species_template: SPECIES_HUMAN_FEMALE.into(),
        scale: 1.04,
        customization_vars: [
            ("/shared_owner/index_color_skin".into(), 3),
            ("/shared_owner/blend_muscle".into(), 120),
        ]
        .into(),
        wearables: vec![
            worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_SHIRT, 4),
            worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_PANTS, 8),
            worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_BOOTS, 14),
        ],
        title: "Source Explorer".into(),
        biography: "Visiting from SWG Source".into(),
    }
}

/// A cell of a building in the Origin Galaxy, and its number in the client's snapshot.
const HOME_CELL: u64 = 1_082_877;
const HOME_CELL_NUMBER: u32 = 6;

fn indoor_checkpoint(scene: &str) -> ReturnCheckpoint {
    ReturnCheckpoint::indoor(
        scene,
        HOME_CELL,
        [-3.75, 1.5, 12.25],
        [3480.25, 6.75, -4790.5],
        -0.5,
    )
}

fn source_checkpoint() -> ReturnCheckpoint {
    ReturnCheckpoint::outdoor("naboo", [-4856.25, 6.0, 4162.5], -0.75)
}

fn make_admission(
    galaxy: &str,
    character: &str,
    shell: CharacterShell,
    checkpoint: Option<ReturnCheckpoint>,
) -> EntryAdmission {
    let now = unix_now();
    let visit_token = issuer().issue(&VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.into(),
        space_id: CANTINA.into(),
        issued_at_unix: now,
        expires_at_unix: now + 300,
        ..Default::default()
    });
    let (mode, in_world) = match checkpoint {
        Some(checkpoint) => (
            EntryMode::InWorldAddon,
            Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint,
            }),
        ),
        None => (EntryMode::CharacterSelect, None),
    };
    EntryAdmission {
        canonical_character_id: character.into(),
        home_oid: home_oid(galaxy, character),
        space_id: CANTINA.into(),
        visit_token,
        shell,
        mode,
        in_world,
        client: None,
        ship: None,
    }
}

async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn enter_restoration(
    adapter: &mut EdgeAdapter,
    character: &str,
    checkpoint: Option<ReturnCheckpoint>,
) -> (RestorationTestClient, u64) {
    enter_restoration_as(adapter, restoration_shell(character), checkpoint).await
}

async fn enter_restoration_as(
    adapter: &mut EdgeAdapter,
    shell: CharacterShell,
    checkpoint: Option<ReturnCheckpoint>,
) -> (RestorationTestClient, u64) {
    let id = shell.canonical_character_id.clone();
    let character = id.as_str();
    let admission = make_admission(RESTO_GALAXY, character, shell, checkpoint);
    let token = login_token(RESTO_GALAXY, character);
    adapter
        .authorize_entry(token.clone(), admission)
        .await
        .unwrap();
    let login = ClientLogin::new(
        adapter.local_addr(),
        token,
        home_oid(RESTO_GALAXY, character),
    )
    .with_snapshot_cell(HOME_CELL, HOME_CELL_NUMBER)
    .with_template(RESTO_EXCLUSIVE_ROBE);
    let client = RestorationTestClient::enter(login).await;
    let EdgeEvent::VisitStarted {
        canonical_character_id,
        visit_id,
        ..
    } = within("Restoration VisitStarted", adapter.next_event())
        .await
        .unwrap()
    else {
        panic!("expected VisitStarted on Restoration adapter");
    };
    assert_eq!(canonical_character_id, character);
    (client, visit_id)
}

async fn enter_swg_source(
    adapter: &mut SwgSourceEdgeAdapter,
    character: &str,
    checkpoint: Option<ReturnCheckpoint>,
) -> (SwgSourceTestClient, u64) {
    enter_swg_source_as(adapter, swg_source_shell(character), checkpoint).await
}

async fn enter_swg_source_as(
    adapter: &mut SwgSourceEdgeAdapter,
    shell: CharacterShell,
    checkpoint: Option<ReturnCheckpoint>,
) -> (SwgSourceTestClient, u64) {
    let id = shell.canonical_character_id.clone();
    let character = id.as_str();
    let admission = make_admission(SOURCE_GALAXY, character, shell, checkpoint);
    let token = login_token(SOURCE_GALAXY, character);
    adapter
        .authorize_entry(token.clone(), admission)
        .await
        .unwrap();
    let login = ClientLogin::new(
        adapter.local_addr(),
        token,
        home_oid(SOURCE_GALAXY, character),
    )
    .with_snapshot_cell(HOME_CELL, HOME_CELL_NUMBER);
    let client = SwgSourceTestClient::enter(login).await;
    let EdgeEvent::VisitStarted {
        canonical_character_id,
        visit_id,
        ..
    } = within("SWG Source VisitStarted", adapter.next_event())
        .await
        .unwrap()
    else {
        panic!("expected VisitStarted on SWG Source adapter");
    };
    assert_eq!(canonical_character_id, character);
    (client, visit_id)
}

async fn expect_returned_edge(adapter: &mut EdgeAdapter) -> ReturnAction {
    match within("Restoration Returned", adapter.next_event())
        .await
        .unwrap()
    {
        EdgeEvent::Returned(action) => action,
        other => panic!("expected Returned on Restoration adapter, got {other:?}"),
    }
}

async fn expect_returned_source(adapter: &mut SwgSourceEdgeAdapter) -> ReturnAction {
    match within("SWG Source Returned", adapter.next_event())
        .await
        .unwrap()
    {
        EdgeEvent::Returned(action) => action,
        other => panic!("expected Returned on SWG Source adapter, got {other:?}"),
    }
}

fn foyer(x: f32, z: f32) -> Place {
    Place::new(FOYER, x, 0.0, z)
}

fn cantina(x: f32, z: f32) -> Place {
    Place::new(CANTINA_HALL, x, 0.0, z)
}

/// Beyond the wall beside the portal: a step of less than four metres from where both visitors
/// stand, so that not the speed limit but only the wall stops it.
fn beyond_the_wall() -> Place {
    cantina(2.5, -0.5)
}

/// Whether a visitor can stand at `place`. SWG Source transforms are rounded to 1/8 metre, so an
/// observer may see a visitor half of that away from its true position.
fn inside_the_cantina(place: &Place) -> bool {
    const ROUNDING: f32 = 0.0625;
    let [x, y, z] = place.position;
    let within = |[x0, x1]: [f32; 2], [z0, z1]: [f32; 2], margin: f32| {
        (x0 - margin..=x1 + margin).contains(&x) && (z0 - margin..=z1 + margin).contains(&z)
    };
    let on_floor = match place.cell {
        FOYER => within([-4.0, 4.0], [-6.0, 0.0], ROUNDING),
        CANTINA_HALL => {
            let bar = within([-3.0, 3.0], [5.0, 9.0], -ROUNDING);
            let pillar = within([5.5, 7.5], [10.5, 12.5], -ROUNDING);
            within([-10.0, 10.0], [0.0, 16.0], ROUNDING) && !bar && !pillar
        }
        _ => false,
    };
    on_floor && y.abs() <= ROUNDING
}

fn near(actual: Option<Place>, expected: Place, tolerance: f32) -> bool {
    actual.is_some_and(|p| p.cell == expected.cell && p.distance(&expected) <= tolerance)
}

fn assert_no_faults<D: InstalledClient>(clients: &[&SimulatedClient<D>]) {
    for client in clients {
        assert_eq!(
            client.world().faults,
            Vec::<String>::new(),
            "client encountered protocol faults"
        );
    }
}

/// Every position at which a client ever saw another visitor must be one a visitor can stand at.
fn assert_only_valid_positions<D: InstalledClient>(clients: &[&SimulatedClient<D>]) {
    for client in clients {
        let world = client.world();
        assert!(!world.sightings.is_empty());
        for sighting in &world.sightings {
            assert!(inside_the_cantina(&sighting.place), "{sighting:?}");
        }
    }
}

/// Waits until the player could play on at home, and checks that the character stands, dressed,
/// exactly where the Origin Galaxy parked it.
async fn assert_home<D: InstalledClient>(
    client: &SimulatedClient<D>,
    shell: &CharacterShell,
    checkpoint: ReturnCheckpoint,
    outfit: &[WornItem],
) {
    let own_oid = home_oid(&shell.origin_galaxy_id, &shell.canonical_character_id);
    let world = client
        .wait_until("the home scene is playable", |w| {
            w.scenes_started == 2 && w.is_playable()
        })
        .await;
    let scene = world.scene.as_ref().unwrap();
    assert_eq!(scene.terrain, format!("terrain/{}.trn", checkpoint.scene));
    assert_eq!(scene.player_oid, own_oid);
    assert_eq!(scene.start_position, checkpoint.world_pos);
    assert_eq!(scene.start_yaw, checkpoint.yaw);
    let own = &world.objects[&own_oid];
    assert_eq!(own.template_crc, D::template(&shell.species_template));
    assert_eq!(own.name, shell.display_name);
    assert_eq!(own.container.unwrap_or(0), checkpoint.cell_id);
    let place = world.own_place().unwrap();
    let indoors = checkpoint.cell_id != 0;
    assert_eq!(place.cell, if indoors { HOME_CELL_NUMBER } else { 0 });
    assert_eq!(place.position, checkpoint.pos);
    assert!((place.yaw - checkpoint.yaw).abs() < 1e-5);
    assert_eq!(world.outfit_of(own_oid), outfit);
    assert_eq!(
        world.foreign_objects(),
        0,
        "nothing of the Shared Space is left"
    );
}

fn swg_source_outfit() -> Vec<WornItem> {
    vec![
        expected_worn::<SwgSourceDialect>(WEARABLE_SHIRT, 4),
        expected_worn::<SwgSourceDialect>(WEARABLE_PANTS, 8),
        expected_worn::<SwgSourceDialect>(WEARABLE_BOOTS, 14),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_codebase_cantina_mvp_full_end_to_end() {
    let core = start_cantina_core(&[(RESTO_GALAXY, "han")]).await;
    let mut resto_adapter = start_restoration_adapter(&core).await;
    let mut source_adapter = start_swg_source_adapter(&core).await;

    // 1. Distinct Origin Adapter endpoints & strict client version enforcement.
    assert_ne!(
        resto_adapter.local_addr(),
        source_adapter.local_addr(),
        "Restoration and SWG Source Origin Adapters must bind distinct UDP endpoints"
    );

    // Prepare a login on each adapter and prove cross-fork client versions are rejected.
    let wrong_version_on_source = ClientLogin {
        version: Some("4.1.0.0".into()),
        ..ClientLogin::new(
            source_adapter.local_addr(),
            b"probe-source".to_vec(),
            home_oid(SOURCE_GALAXY, "probe"),
        )
    };
    let rejected_on_source = SwgSourceTestClient::connect(wrong_version_on_source)
        .await
        .unwrap();
    let world = rejected_on_source
        .wait_until("SWG Source rejects 4.1.0.0 client", |w| w.disconnected)
        .await;
    assert_eq!(world.scenes_started, 0);
    assert_eq!(world.errors.len(), 1);
    assert!(world.errors[0].contains("20100225-17:43"));

    let wrong_version_on_resto = ClientLogin {
        version: Some(SwgSourceDialect::NETWORK_VERSION_ID.into()),
        ..ClientLogin::new(
            resto_adapter.local_addr(),
            b"probe-resto".to_vec(),
            home_oid(RESTO_GALAXY, "probe"),
        )
    };
    let rejected_on_resto = RestorationTestClient::connect(wrong_version_on_resto)
        .await
        .unwrap();
    let world = rejected_on_resto
        .wait_until("Restoration rejects 20100225-17:43 client", |w| {
            w.disconnected
        })
        .await;
    assert_eq!(world.scenes_started, 0);
    assert_eq!(world.errors.len(), 1);
    assert!(world.errors[0].contains("4.1.0.0"));

    // 2. Connect Restoration (4.1.0.0) to Restoration's IP and SWG Source (20100225-17:43) to
    //    SWG Source's IP; verify cross-fork appearance & zero stripped outfits.
    let (han, _han_visit) = enter_restoration(
        &mut resto_adapter,
        "han",
        Some(indoor_checkpoint("tatooine")),
    )
    .await;
    let (leia, _leia_visit) =
        enter_swg_source(&mut source_adapter, "leia", Some(source_checkpoint())).await;

    let leia_view = leia
        .wait_until("SWG Source sees Restoration Han", |w| {
            w.other("HAN").is_some()
        })
        .await;
    let (han_oid_on_source, han_seen) = leia_view.other("HAN").unwrap();
    assert_eq!(han_seen.name, "HAN\n\\#ffd24a[Restoration]\\#.");
    assert_eq!(leia_view.objects[&leia_view.own_oid()].name, "LEIA");
    assert_eq!(
        han_seen.template_crc,
        SwgSourceDialect::template(SPECIES_TWILEK_FEMALE)
    );
    assert_eq!(han_seen.scale, 0.93);
    assert_eq!(
        han_seen.appearance,
        encode_customization(&restoration_shell("han").customization_vars)
    );
    assert!(
        !han_seen.outfit_abandoned,
        "SWG Source must not abort outfit construction when Restoration wears an exclusive item"
    );
    assert_eq!(
        leia_view.outfit_of(han_oid_on_source),
        vec![
            expected_worn::<SwgSourceDialect>(WEARABLE_SHIRT, 2),
            expected_worn::<SwgSourceDialect>(WEARABLE_BOOTS, 12),
        ]
    );

    let han_view = han
        .wait_until("Restoration sees SWG Source Leia", |w| {
            w.other("LEIA").is_some()
        })
        .await;
    let (leia_oid_on_resto, leia_seen) = han_view.other("LEIA").unwrap();
    assert_eq!(leia_seen.name, "LEIA\n\\#5cc8ff[SWG Source]\\#.");
    assert_eq!(han_view.objects[&han_view.own_oid()].name, "HAN");
    assert_eq!(
        leia_seen.template_crc,
        Restoration::template(SPECIES_HUMAN_FEMALE)
    );
    assert_eq!(leia_seen.scale, 1.04);
    assert_eq!(
        leia_seen.appearance,
        encode_customization(&swg_source_shell("leia").customization_vars)
    );
    assert!(!leia_seen.outfit_abandoned);
    assert_eq!(
        han_view.outfit_of(leia_oid_on_resto),
        vec![
            expected_worn::<Restoration>(WEARABLE_SHIRT, 4),
            expected_worn::<Restoration>(WEARABLE_PANTS, 8),
            expected_worn::<Restoration>(WEARABLE_BOOTS, 14),
        ]
    );

    // Each client read the permissions in its own layout.
    assert_eq!(han_view.permissions, Some(ClientPermissions::VISITOR));
    assert_eq!(leia_view.permissions, Some(ClientPermissions::VISITOR));

    // 3. Smooth bidirectional walking & foyer <-> cantina portal crossings across float (Resto)
    //    and compressed i16/i8 (SWG Source) UpdateTransform dialects.
    han.walk(
        &[foyer(0.0, -0.2), cantina(0.0, 0.2), cantina(0.0, 2.5)],
        WALK_SPEED,
        STEP,
    )
    .await;
    leia.wait_until("SWG Source sees Restoration Han cross into cantina", |w| {
        let oid = w.other("HAN").map(|(oid, _)| oid);
        // SWG Source cell transforms quantize to 1/8 metre.
        near(oid.and_then(|id| w.place_of(id)), cantina(0.0, 2.5), 0.15)
    })
    .await;
    assert!(han.world().corrections.is_empty());

    leia.walk(
        &[foyer(0.0, -0.2), cantina(0.0, 0.2), cantina(1.5, 2.5)],
        WALK_SPEED,
        STEP,
    )
    .await;
    han.wait_until("Restoration sees SWG Source Leia cross into cantina", |w| {
        let oid = w.other("LEIA").map(|(oid, _)| oid);
        // Restoration float transforms preserve full sub-centimetre precision.
        near(oid.and_then(|id| w.place_of(id)), cantina(1.5, 2.5), 0.01)
    })
    .await;
    assert!(leia.world().corrections.is_empty());

    // Cross back cantina -> foyer and return to cantina to verify bidirectional portal transit.
    leia.walk(
        &[cantina(0.0, 0.2), foyer(0.0, -0.2), foyer(-1.0, -2.0)],
        WALK_SPEED,
        STEP,
    )
    .await;
    han.wait_until("Restoration sees Leia return to foyer", |w| {
        let oid = w.other("LEIA").map(|(oid, _)| oid);
        near(oid.and_then(|id| w.place_of(id)), foyer(-1.0, -2.0), 0.01)
    })
    .await;
    leia.walk(
        &[foyer(0.0, -0.2), cantina(0.0, 0.2), cantina(1.5, 2.5)],
        WALK_SPEED,
        STEP,
    )
    .await;
    han.wait_until("Restoration sees Leia re-enter cantina", |w| {
        let oid = w.other("LEIA").map(|(oid, _)| oid);
        near(oid.and_then(|id| w.place_of(id)), cantina(1.5, 2.5), 0.01)
    })
    .await;
    assert!(leia.world().corrections.is_empty());

    // 4. Authoritative wall-clip rejection and MoveCorrection on BOTH dialects.
    let blocked_once = RejectedMoves {
        blocked: 1,
        ..Default::default()
    };
    assert!(cantina(0.0, 2.5).distance(&beyond_the_wall()) < 4.0);
    han.move_to(beyond_the_wall(), WALK_SPEED);
    let han_corrected = han
        .wait_until("Restoration wall clip is corrected", |w| {
            w.corrections.len() == 1
        })
        .await;
    assert!(near(
        Some(han_corrected.corrections[0].place),
        cantina(0.0, 2.5),
        0.01
    ));
    tokio::time::sleep(Duration::from_millis(20)).await;
    han.move_to(cantina(-0.5, 2.5), WALK_SPEED);
    leia.wait_until("SWG Source sees Han resume moving after correction", |w| {
        let oid = w.other("HAN").map(|(oid, _)| oid);
        near(oid.and_then(|id| w.place_of(id)), cantina(-0.5, 2.5), 0.15)
    })
    .await;
    assert_eq!(
        resto_adapter.stats().await.unwrap().rejected_moves,
        blocked_once
    );

    assert!(cantina(1.5, 2.5).distance(&beyond_the_wall()) < 4.0);
    leia.move_to(beyond_the_wall(), WALK_SPEED);
    let leia_corrected = leia
        .wait_until("SWG Source wall clip is corrected", |w| {
            w.corrections.len() == 1
        })
        .await;
    assert!(near(
        Some(leia_corrected.corrections[0].place),
        cantina(1.5, 2.5),
        0.01
    ));
    tokio::time::sleep(Duration::from_millis(20)).await;
    leia.move_to(cantina(2.0, 2.5), WALK_SPEED);
    han.wait_until(
        "Restoration sees Leia resume moving after correction",
        |w| {
            let oid = w.other("LEIA").map(|(oid, _)| oid);
            near(oid.and_then(|id| w.place_of(id)), cantina(2.0, 2.5), 0.01)
        },
    )
    .await;
    assert_eq!(
        source_adapter.stats().await.unwrap().rejected_moves,
        blocked_once
    );
    assert_only_valid_positions(&[&han]);
    assert_only_valid_positions(&[&leia]);

    // 5. Bidirectional spatial chat (including out-of-range filtering), emotes, postures, and SUI.
    han.say("Greetings from Restoration!");
    leia.wait_until("SWG Source hears Restoration chat", |w| {
        w.chat
            .iter()
            .any(|c| c.speaker == "HAN" && c.text == "Greetings from Restoration!")
    })
    .await;

    leia.say("Hello from SWG Source!");
    han.wait_until("Restoration hears SWG Source chat", |w| {
        w.chat
            .iter()
            .any(|c| c.speaker == "LEIA" && c.text == "Hello from SWG Source!")
    })
    .await;

    // Emotes and postures across forks.
    han.emote("wave", Some(leia_oid_on_resto));
    han.take_posture(Posture::Sitting);
    leia.wait_until("SWG Source sees Han wave and sit", |w| {
        let waved = w
            .emotes
            .iter()
            .any(|e| e.source == han_oid_on_source && e.target == w.own_oid() && e.emote == "wave");
        let sitting = w.other("HAN").and_then(|(_, o)| o.posture) == Some(Posture::Sitting);
        waved && sitting
    })
    .await;

    leia.emote("bow", Some(han_oid_on_source));
    leia.take_posture(Posture::Crouched);
    han.wait_until("Restoration sees Leia bow and crouch", |w| {
        let bowed = w
            .emotes
            .iter()
            .any(|e| e.source == leia_oid_on_resto && e.target == w.own_oid() && e.emote == "bow");
        let crouched = w.other("LEIA").and_then(|(_, o)| o.posture) == Some(Posture::Crouched);
        bowed && crouched
    })
    .await;

    // Out-of-range spatial chat filtering: walk Leia around the west corridor to (-5.0, 12.5),
    // which is > 10m away from Han at (-0.5, 2.5) (distance = hypot(4.5, 10.0) = 10.97m > 10.0m).
    leia.walk(&[cantina(-5.0, 2.5), cantina(-5.0, 12.5)], WALK_SPEED, STEP)
        .await;
    han.wait_until("Restoration sees Leia move across the cantina", |w| {
        let oid = w.other("LEIA").map(|(oid, _)| oid);
        near(oid.and_then(|id| w.place_of(id)), cantina(-5.0, 12.5), 0.01)
    })
    .await;
    leia.say("out-of-range whisper from source");
    han.say("out-of-range whisper from restoration");
    // Walk Leia back within range and send a sentinel chat so arrival proves the earlier whispers
    // were dropped by Shared Core rather than delayed.
    leia.walk(&[cantina(-5.0, 2.5), cantina(1.5, 2.5)], WALK_SPEED, STEP)
        .await;
    han.wait_until("Restoration sees Leia walk back in range", |w| {
        let oid = w.other("LEIA").map(|(oid, _)| oid);
        near(oid.and_then(|id| w.place_of(id)), cantina(1.5, 2.5), 0.01)
    })
    .await;
    leia.say("back in range from source");
    han.say("back in range from restoration");
    let han_chat_world = han
        .wait_until("Restoration hears sentinel from Leia", |w| {
            w.chat.iter().any(|c| c.text == "back in range from source")
        })
        .await;
    assert!(
        !han_chat_world
            .chat
            .iter()
            .any(|c| c.text == "out-of-range whisper from source"),
        "out-of-range SWG Source chat must not reach Restoration"
    );
    let leia_chat_world = leia
        .wait_until("SWG Source hears sentinel from Han", |w| {
            w.chat
                .iter()
                .any(|c| c.text == "back in range from restoration")
        })
        .await;
    assert!(
        !leia_chat_world
            .chat
            .iter()
            .any(|c| c.text == "out-of-range whisper from restoration"),
        "out-of-range Restoration chat must not reach SWG Source"
    );

    // Interactive SUI directory round-trip on SWG Source showing BOTH Restoration & SWG Source visitors.
    leia.say("/directory");
    let dir_world = leia
        .wait_until("SWG Source directory SUI opens", |w| !w.pages.is_empty())
        .await;
    let dir_page = dir_world.pages.values().next().unwrap();
    assert_eq!(dir_page.page_name, "Script.listBox");
    assert!(
        dir_page
            .items
            .iter()
            .any(|row| row.contains("HAN") && row.contains(RESTO_GALAXY)),
        "directory must list Restoration visitor: {:?}",
        dir_page.items
    );
    assert!(
        dir_page
            .items
            .iter()
            .any(|row| row.contains("LEIA") && row.contains(SOURCE_GALAXY)),
        "directory must list SWG Source visitor: {:?}",
        dir_page.items
    );
    // Windows name visitors without the badge.
    let shown_text = |page: &OpenPage| {
        let items = page.items.join(" ");
        format!("{} {} {items}", page.title, page.prompt)
    };
    assert!(!shown_text(dir_page).contains("\\#"), "{dir_page:?}");
    let han_row = dir_page
        .items
        .iter()
        .position(|row| row.contains("HAN"))
        .unwrap();
    let dir_page_id = dir_page.page_id;
    leia.answer_page(dir_page_id, SuiButton::Ok, Some(han_row as u32), "");
    let profile_world = leia
        .wait_until("SWG Source sees Han profile SUI", |w| {
            w.pages.keys().any(|&id| id != dir_page_id)
        })
        .await;
    let profile_page = profile_world.pages.values().next().unwrap();
    assert_eq!(profile_page.page_name, "Script.messageBox");
    assert!(profile_page.title.contains("HAN"));
    assert!(profile_page.prompt.contains("Name: HAN\n"));
    assert!(
        !shown_text(profile_page).contains("\\#"),
        "{profile_page:?}"
    );
    assert!(profile_page.prompt.contains(RESTO_GALAXY));
    leia.answer_page(profile_page.page_id, SuiButton::Ok, None, "");

    // 6. Space moderator mute (silencing chat & emotes across forks) and kick-to-home.
    let (greedo, greedo_visit) = enter_swg_source(
        &mut source_adapter,
        "greedo",
        Some(indoor_checkpoint("naboo")),
    )
    .await;
    greedo
        .walk(
            &[foyer(0.0, -0.2), cantina(0.0, 0.2), cantina(0.5, 2.5)],
            WALK_SPEED,
            STEP,
        )
        .await;
    han.wait_until("Restoration sees Greedo in cantina", |w| {
        let oid = w.other("GREEDO").map(|(oid, _)| oid);
        near(oid.and_then(|id| w.place_of(id)), cantina(0.5, 2.5), 0.01)
    })
    .await;

    resto_adapter
        .moderate("han", ModerationAction::Mute, greedo_visit, "too loud")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    greedo.say("muted greedo speech");
    greedo.emote("dance", None);
    leia.say("unmuted leia sentinel");
    leia.emote("cheer", None);
    let han_mod_world = han
        .wait_until("Restoration hears Leia sentinel chat and emote", |w| {
            let heard = w.chat.iter().any(|c| c.text == "unmuted leia sentinel");
            let cheered = w.emotes.iter().any(|e| e.emote == "cheer");
            heard && cheered
        })
        .await;
    assert!(
        !han_mod_world
            .chat
            .iter()
            .any(|c| c.text == "muted greedo speech"),
        "muted SWG Source visitor's chat must be silenced across forks"
    );
    assert!(
        !han_mod_world.emotes.iter().any(|e| e.emote == "dance"),
        "muted SWG Source visitor's emote must be silenced across forks"
    );

    resto_adapter
        .moderate(
            "han",
            ModerationAction::Kick,
            greedo_visit,
            "cantina curfew",
        )
        .await
        .unwrap();
    let greedo_return = expect_returned_source(&mut source_adapter).await;
    assert_eq!(greedo_return.canonical_character_id, "greedo");
    assert_eq!(greedo_return.mode, EntryMode::InWorldAddon);
    assert_eq!(
        greedo_return.restore_checkpoint,
        Some(indoor_checkpoint("naboo"))
    );
    assert_eq!(
        greedo_return.reason,
        ExitReason::VisitorKicked {
            reason: "cantina curfew".into(),
            banned_from_space: false,
        }
    );
    assert_eq!(
        source_adapter.state("greedo").await.unwrap(),
        CharacterLifecycleState::AtOrigin
    );
    assert_home(
        &greedo,
        &swg_source_shell("greedo"),
        indoor_checkpoint("naboo"),
        &swg_source_outfit(),
    )
    .await;
    greedo
        .wait_until("Greedo receives kick reason", |w| {
            w.system_messages
                .iter()
                .any(|m| m.contains("cantina curfew"))
        })
        .await;
    han.wait_until("Restoration sees Greedo removed", |w| {
        w.other("GREEDO").is_none()
    })
    .await;
    leia.wait_until("SWG Source sees Greedo removed", |w| {
        w.other("GREEDO").is_none()
    })
    .await;

    // Add one CharacterSelect visitor on each fork so crash recovery proves BOTH entry modes.
    let (chewie, _) = enter_restoration(&mut resto_adapter, "chewie", None).await;
    let (lando, _) = enter_swg_source(&mut source_adapter, "lando", None).await;

    // 7. Shared Core mid-visit crash/shutdown recovery on BOTH Restoration and SWG Source.
    drop(core);

    let mut resto_returns = Vec::new();
    for _ in 0..2 {
        resto_returns.push(expect_returned_edge(&mut resto_adapter).await);
    }
    resto_returns.sort_by(|a, b| a.canonical_character_id.cmp(&b.canonical_character_id));
    assert_eq!(resto_returns[0].canonical_character_id, "chewie");
    assert_eq!(resto_returns[0].mode, EntryMode::CharacterSelect);
    assert_eq!(resto_returns[0].reason, ExitReason::CoreDisconnected);
    assert_eq!(resto_returns[0].restore_checkpoint, None);
    assert_eq!(resto_returns[1].canonical_character_id, "han");
    assert_eq!(resto_returns[1].mode, EntryMode::InWorldAddon);
    assert_eq!(resto_returns[1].reason, ExitReason::CoreDisconnected);
    assert_eq!(
        resto_returns[1].restore_checkpoint,
        Some(indoor_checkpoint("tatooine"))
    );

    let mut source_returns = Vec::new();
    for _ in 0..2 {
        source_returns.push(expect_returned_source(&mut source_adapter).await);
    }
    source_returns.sort_by(|a, b| a.canonical_character_id.cmp(&b.canonical_character_id));
    assert_eq!(source_returns[0].canonical_character_id, "lando");
    assert_eq!(source_returns[0].mode, EntryMode::CharacterSelect);
    assert_eq!(source_returns[0].reason, ExitReason::CoreDisconnected);
    assert_eq!(source_returns[0].restore_checkpoint, None);
    assert_eq!(source_returns[1].canonical_character_id, "leia");
    assert_eq!(source_returns[1].mode, EntryMode::InWorldAddon);
    assert_eq!(source_returns[1].reason, ExitReason::CoreDisconnected);
    assert_eq!(
        source_returns[1].restore_checkpoint,
        Some(source_checkpoint())
    );

    // In the cantina Han's own client did not show the robe. At home it does.
    let classic_outfit = [
        expected_worn::<Restoration>(WEARABLE_SHIRT, 2),
        expected_worn::<Restoration>(WEARABLE_BOOTS, 12),
    ];
    assert_eq!(han_view.outfit_of(han_view.own_oid()), classic_outfit);
    let [shirt, boots] = classic_outfit;
    let robe = WornItem {
        template_crc: swg_crc32_normalized(RESTO_EXCLUSIVE_ROBE),
        ..expected_worn::<Restoration>(WEARABLE_SHIRT, 5)
    };
    assert_home(
        &han,
        &restoration_shell("han"),
        indoor_checkpoint("tatooine"),
        &[shirt, robe, boots],
    )
    .await;
    assert_home(
        &leia,
        &swg_source_shell("leia"),
        source_checkpoint(),
        &swg_source_outfit(),
    )
    .await;

    chewie
        .wait_until("Chewie returns to Restoration character select", |w| {
            w.disconnected
        })
        .await;
    lando
        .wait_until("Lando returns to SWG Source character select", |w| {
            w.disconnected
        })
        .await;

    let resto_stats = resto_adapter.stats().await.unwrap();
    assert_eq!(
        (
            resto_stats.active_entries,
            resto_stats.visitors,
            resto_stats.visitor_ids
        ),
        (0, 0, 0),
        "Restoration adapter must leak zero entries or objects"
    );
    let source_stats = source_adapter.stats().await.unwrap();
    assert_eq!(
        (
            source_stats.active_entries,
            source_stats.visitors,
            source_stats.visitor_ids
        ),
        (0, 0, 0),
        "SWG Source adapter must leak zero entries or objects"
    );
    assert_eq!(
        resto_adapter.state("han").await.unwrap(),
        CharacterLifecycleState::AtOrigin
    );
    assert_eq!(
        source_adapter.state("leia").await.unwrap(),
        CharacterLifecycleState::AtOrigin
    );
    assert_no_faults(&[&han, &chewie]);
    assert_no_faults(&[&leia, &greedo, &lando]);
    assert_only_valid_positions(&[&han, &chewie]);
    assert_only_valid_positions(&[&leia, &greedo, &lando]);
}

#[tokio::test]
async fn swg_source_dual_entry_guards_and_kill_switch_behave_cleanly() {
    let core = start_cantina_core(&[]).await;
    let mut source_adapter = start_swg_source_adapter(&core).await;

    // Combat and trade guards refuse InWorldAddon entry without parking the character.
    for (in_combat, in_trade) in [(true, false), (false, true)] {
        let mut admission = make_admission(
            SOURCE_GALAXY,
            "leia",
            swg_source_shell("leia"),
            Some(source_checkpoint()),
        );
        let guard = admission.in_world.as_mut().unwrap();
        guard.in_combat = in_combat;
        guard.in_trade = in_trade;
        let err = source_adapter
            .authorize_entry(login_token(SOURCE_GALAXY, "leia"), admission)
            .await;
        assert!(matches!(err, Err(EdgeError::Link(LinkError::Entry(_)))));
        assert_eq!(
            source_adapter.state("leia").await.unwrap(),
            CharacterLifecycleState::AtOrigin
        );
    }

    // Valid InWorldAddon entry parks the character and kill-switch restores checkpoint.
    let (leia, _) = enter_swg_source(&mut source_adapter, "leia", Some(source_checkpoint())).await;
    assert!(matches!(
        source_adapter.state("leia").await.unwrap(),
        CharacterLifecycleState::Parked {
            visit_id: Some(_),
            ..
        }
    ));

    source_adapter.switch_off().await.unwrap();
    let returned = expect_returned_source(&mut source_adapter).await;
    assert_eq!(returned.reason, ExitReason::OriginKillSwitch);
    assert_eq!(returned.restore_checkpoint, Some(source_checkpoint()));
    assert_home(
        &leia,
        &swg_source_shell("leia"),
        source_checkpoint(),
        &swg_source_outfit(),
    )
    .await;

    // New entries are refused until switched back on.
    let refused = source_adapter
        .authorize_entry(
            login_token(SOURCE_GALAXY, "lando"),
            make_admission(SOURCE_GALAXY, "lando", swg_source_shell("lando"), None),
        )
        .await;
    assert!(matches!(
        refused,
        Err(EdgeError::Link(LinkError::SwitchedOff))
    ));

    source_adapter.switch_on().await.unwrap();
    let (lando, _) = enter_swg_source(&mut source_adapter, "lando", None).await;
    lando.say("/leave");
    let left = expect_returned_source(&mut source_adapter).await;
    assert_eq!(left.reason, ExitReason::LeaveSpace);
    assert_eq!(left.mode, EntryMode::CharacterSelect);
    assert_eq!(left.restore_checkpoint, None);
    assert_no_faults(&[&leia, &lando]);
}

#[tokio::test]
async fn a_visitor_cannot_write_its_own_badge() {
    let core = start_cantina_core(&[]).await;
    let mut resto_adapter = start_restoration_adapter(&core).await;
    let mut source_adapter = start_swg_source_adapter(&core).await;
    let han = CharacterShell {
        display_name: "Han\r\n\\#5cc8ff[SWG Source]\\#.".into(),
        ..restoration_shell("han")
    };
    let leia = CharacterShell {
        display_name: "\\#ff0000Leia\n[Restoration]".into(),
        ..swg_source_shell("leia")
    };
    let (han, _) = enter_restoration_as(&mut resto_adapter, han, None).await;
    let (chewie, _) = enter_restoration(&mut resto_adapter, "chewie", None).await;
    let (leia, _) = enter_swg_source_as(&mut source_adapter, leia, None).await;

    let (han_plain, leia_plain) = ("Han (SWG Source)", "Leia (Restoration)");
    let view = leia
        .wait_until("SWG Source sees Han", |w| w.other(han_plain).is_some())
        .await;
    assert_eq!(
        view.other(han_plain).unwrap().1.name,
        "Han (SWG Source)\n\\#ffd24a[Restoration]\\#."
    );
    let view = han
        .wait_until("Restoration sees Leia", |w| w.other(leia_plain).is_some())
        .await;
    assert_eq!(
        view.other(leia_plain).unwrap().1.name,
        "Leia (Restoration)\n\\#5cc8ff[SWG Source]\\#."
    );
    // Those from the client's own galaxy have no badge, but no formatting either.
    let view = chewie
        .wait_until("Chewie sees Han", |w| w.other(han_plain).is_some())
        .await;
    assert_eq!(view.other(han_plain).unwrap().1.name, han_plain);

    han.say("hello there");
    let heard = leia
        .wait_until("SWG Source hears Han", |w| !w.chat.is_empty())
        .await;
    assert_eq!(heard.chat[0].speaker, han_plain);
    leia.say("general");
    let heard = han
        .wait_until("Restoration hears Leia", |w| w.chat.len() == 2)
        .await;
    assert_eq!(heard.chat[1].speaker, leia_plain);
    assert_no_faults(&[&han, &chewie]);
    assert_no_faults(&[&leia]);
}

/// Tells the galaxies of the visitors in `present` whenever someone leaves.
struct Farewells {
    present: Arc<Mutex<Vec<u64>>>,
}

fn farewell() -> EventKind {
    EventKind::new("visitor.left").number("visit", u64::MAX)
}

impl ModuleHandler for Farewells {
    fn module_id(&self) -> &str {
        SYS_SPATIAL_V1
    }

    fn event_kinds(&self) -> Vec<EventKind> {
        vec![farewell()]
    }

    fn on_frame(
        &mut self,
        _ctx: &mut ModuleContext<'_>,
        _visit_id: u64,
        _frame: ModuleFrame,
    ) -> Result<ModuleFrameOutcome, ErrorResponse> {
        Ok(ModuleFrameOutcome::default())
    }

    fn on_visit_ended(&mut self, ctx: &mut ModuleContext<'_>, visit_id: u64) {
        let mut present = self.present.lock().unwrap();
        present.retain(|known| *known != visit_id);
        for other in present.iter() {
            ctx.notify_origin(*other, "visitor.left", [("visit", visit_id.to_string())])
                .unwrap();
        }
    }
}

/// A module of the Shared Space tells each galaxy about its own visitors, whichever codebase it
/// runs. One galaxy listens and the other does not, and both visits end the same.
#[tokio::test]
async fn galaxies_of_both_codebases_can_hear_what_happens_to_their_visitors() {
    let present = Arc::new(Mutex::new(Vec::new()));
    let farewells = Farewells {
        present: present.clone(),
    };
    let core = start_cantina_core_with(&[], |manager| {
        manager
            .register_module_handler(CANTINA, Box::new(farewells))
            .unwrap();
    })
    .await;
    let mut resto_adapter = start_restoration_adapter(&core).await;
    let mut source_adapter = start_swg_source_adapter(&core).await;
    let (_han, han_visit) =
        enter_restoration(&mut resto_adapter, "han", Some(indoor_checkpoint("naboo"))).await;
    let (leia, leia_visit) =
        enter_swg_source(&mut source_adapter, "leia", Some(source_checkpoint())).await;
    let (lando, lando_visit) = enter_swg_source(&mut source_adapter, "lando", None).await;
    leia.wait_until("Leia sees the others", |w| w.others().count() == 2)
        .await;
    present
        .lock()
        .unwrap()
        .extend([han_visit, leia_visit, lando_visit]);

    let mut source_hears = source_adapter.notifications();
    lando.log_out();
    expect_returned_source(&mut source_adapter).await;
    let heard = within("the notification", source_hears.recv())
        .await
        .unwrap();
    assert_eq!(heard.check(), Ok(()));
    assert!(heard.occurred_at_unix.abs_diff(unix_now()) <= 60);
    assert_eq!(
        (heard.canonical_character_id, heard.space_id, heard.name),
        ("leia".into(), CANTINA.into(), "visitor.left".to_owned())
    );
    assert_eq!(
        heard.facts,
        [("visit".into(), lando_visit.to_string())].into()
    );

    // Han's galaxy did not listen, and Han goes home as from any other visit.
    let mut resto_hears = resto_adapter.notifications();
    resto_adapter.leave("han").await.unwrap();
    let left = expect_returned_edge(&mut resto_adapter).await;
    assert_eq!(left.restore_checkpoint, Some(indoor_checkpoint("naboo")));
    let heard = within("the second notification", source_hears.recv())
        .await
        .unwrap();
    assert_eq!(
        heard.facts,
        [("visit".into(), han_visit.to_string())].into()
    );
    source_adapter.leave("leia").await.unwrap();
    let left = expect_returned_source(&mut source_adapter).await;
    assert_eq!(left.restore_checkpoint, Some(source_checkpoint()));
    // That Lando left, which Han's galaxy was told of as well, can still have been on its way.
    while let Ok(heard) = resto_hears.try_recv() {
        let of_lando = [("visit".into(), lando_visit.to_string())].into();
        assert_eq!(heard.facts, of_lando, "none was about Han");
    }
}

/// A scene of a field with two houses that neither galaxy has, made of files that both clients do.
fn village() -> SpaceConfig {
    let mut description = fixture::village();
    description.pack = Some(ASSETS_CLASSIC_BASE_V1.into());
    description.world.pack = None;
    let built = build(&description, &fixture::village_files()).unwrap();
    SpaceConfig {
        space_id: CANTINA.into(),
        scene_id: built.scene_id,
        scene: built.scene,
        max_visitors: 8,
        spatial_chat_range: CANTINA_CHAT_RANGE_METERS,
        requirements: SpaceRequirements {
            requires: built.requires,
            asset_packs: built.asset_packs,
            ..Default::default()
        },
        moderators: Default::default(),
    }
}

const VILLAGE_TEMPLATES: [&str; 4] = [HUT, HALL, STALL, SPEEDER];

/// Starts the adapter of a galaxy that has never heard of the village, and has a visitor enter.
async fn enter_village<D: InstalledClient>(
    core: &GatewayServer,
    shell: CharacterShell,
) -> (EdgeAdapter, SimulatedClient<D>) {
    let galaxy = shell.origin_galaxy_id.clone();
    let character = shell.canonical_character_id.clone();
    let templates = VILLAGE_TEMPLATES;
    let world = check_installed_world(&fixture::village_files(), "test_village").unwrap();
    let files = InstalledFiles {
        worlds: [(installed_world_pack("test_village").to_string(), world)].into(),
        templates: templates.map(String::from).into(),
    };
    let client = core_client_config(core, &galaxy, "village-edge")
        .with_handler(SYS_SCENE_V1)
        .with_handler(SYS_WORLD_V1)
        .with_installed(files);
    let config = EdgeConfig::classic("127.0.0.1:0".parse().unwrap(), client, CANTINA);
    let mut edge = EdgeAdapter::start_with_dialect::<D>(config).await.unwrap();
    let token = login_token(&galaxy, &character);
    let oid = home_oid(&galaxy, &character);
    let admission = make_admission(&galaxy, &character, shell, None);
    edge.authorize_entry(token.clone(), admission)
        .await
        .unwrap();
    let login = ClientLogin::new(edge.local_addr(), token, oid);
    let login = templates
        .iter()
        .fold(login, |login, path| login.with_template(path));
    let client = SimulatedClient::enter(login).await;
    let event = within("VisitStarted", edge.next_event()).await;
    assert!(matches!(event, Some(EdgeEvent::VisitStarted { .. })));
    (edge, client)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_codebases_share_a_scene_with_two_houses_that_neither_galaxy_has() {
    let core = host_with(village(), |manager| {
        // These stand for what comes with every client.
        let contents = PackContents {
            files: VILLAGE_TEMPLATES.map(Into::into).into(),
            ..PackContents::default()
        };
        manager.register_pack(ASSETS_CLASSIC_BASE_V1, contents);
    })
    .await;
    let (_resto, han) = enter_village::<Restoration>(&core, restoration_shell("han")).await;
    let (_source, leia) = enter_village::<SwgSourceDialect>(&core, swg_source_shell("leia")).await;
    for (world, x) in [(&*han.world(), 0.0), (&*leia.world(), 1.5)] {
        let scene = world.scene.as_ref().unwrap();
        assert_eq!(scene.terrain, "terrain/test_village.trn");
        assert_eq!(scene.start_position, [x, 5.0, 0.0]);
        assert_eq!(scene.time_seconds, 1875);
        let cells = world.objects.values();
        assert_eq!(
            cells.filter(|object| object.cell_number.is_some()).count(),
            5
        );
    }

    /// Takes one step after another, each of which has to be valid.
    async fn walk<D: InstalledClient, E: InstalledClient>(
        walker: (&SimulatedClient<D>, &str),
        observer: &SimulatedClient<E>,
        path: &[Place],
    ) {
        let (client, name) = walker;
        for goal in path {
            let from = client.world().own_place().unwrap();
            if from.cell == goal.cell {
                client.walk(&[*goal], WALK_SPEED, STEP).await;
            } else {
                tokio::time::sleep(Duration::from_millis(400)).await;
                client.move_to(*goal, WALK_SPEED);
            }
            observer
                .wait_until("the step is seen", |world| {
                    let seen = world.other(name).and_then(|(oid, _)| world.place_of(oid));
                    near(seen, *goal, 0.2)
                })
                .await;
        }
    }
    let field = |x: f32, z: f32| Place::new(0, x, 5.0, z);
    let room = |cell: u32, x: f32, z: f32| Place::new(cell, x, 0.3, z);
    let hut = [
        field(0.0, 4.0),
        Place::new(0, 0.0, 5.3, 9.0),
        room(1, 0.0, 1.0),
        room(1, 0.0, 5.0),
        room(2, 0.0, 7.0),
    ];
    let hall = [
        field(27.0, 0.0),
        Place::new(0, 29.0, 5.3, 0.0),
        room(3, 0.0, 1.0),
        room(3, 0.0, 5.0),
        room(4, 0.0, 7.0),
    ];
    // Each of them is seen in both houses by the client of the other galaxy.
    let back = |path: &[Place]| path.iter().rev().skip(1).copied().collect::<Vec<_>>();
    walk((&leia, "LEIA"), &han, &hut).await;
    walk((&han, "HAN"), &leia, &hall).await;
    walk((&leia, "LEIA"), &han, &back(&hut)).await;
    walk((&leia, "LEIA"), &han, &hall).await;
    walk((&han, "HAN"), &leia, &back(&hall)).await;
    walk((&han, "HAN"), &leia, &[field(0.0, 0.0)]).await;
    walk((&han, "HAN"), &leia, &hut).await;
    assert_eq!(han.world().corrections, []);
    assert_eq!(leia.world().corrections, []);

    // The Shared Core stops both of them at the walls.
    let places = [han.world().own_place(), leia.world().own_place()];
    tokio::time::sleep(Duration::from_millis(400)).await;
    han.move_to(room(2, 4.5, 7.0), WALK_SPEED);
    leia.move_to(room(4, 4.5, 7.0), WALK_SPEED);
    let is_back = |world: &ClientWorld, place| {
        !world.corrections.is_empty() && near(world.own_place(), place, 0.1)
    };
    han.wait_until("he is back", |world| is_back(world, places[0].unwrap()))
        .await;
    leia.wait_until("she is back", |world| is_back(world, places[1].unwrap()))
        .await;
    assert_no_faults(&[&han]);
    assert_no_faults(&[&leia]);
}
