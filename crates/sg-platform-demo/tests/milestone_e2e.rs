//! The whole milestone over real sockets: a player's Passport, a room that opens because its node
//! says so, a visit from a terminal in game, and what goes on when a part of the network is gone.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use reqwest::StatusCode;
use serde_json::Value;
use sg_adapter_common::content_catalog::classic_templates::{
    SPECIES_HUMAN_FEMALE, WEARABLE_BOOTS, WEARABLE_SHIRT,
};
use sg_adapter_common::entry::{EntryMode, ExitReason, InWorldGuardState, ReturnCheckpoint};
use sg_adapter_restoration::edge::EdgeEvent;
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::test_adapter::{
    Action, RunningAdapter, TestAdapter, TestAdapterConfig,
};
use sg_adapter_restoration::test_client::{ClientLogin, Place};
use sg_adapter_swg_source::{SwgSourceEdgeAdapter, SwgSourceTestClient};
use sg_modules::ASSETS_CLASSIC_BASE_V1;
use sg_platform::history::verify_export;
use sg_platform_api::client::PlatformClient;
use sg_platform_api::terminal::{fetch, Step, Surface, Terminal};
use sg_platform_api::{AttestationProof, PublicPassport, SpaceStatus, VisitRequest};
use sg_platform_demo::network::{
    trust_file, CANTINA, CODE_ONLY, GUEST, GUILD_ID, MIRREN_ON_DISCORD, MIRREN_ON_LOWLIGHT, SHADE,
    SORREL, VOS,
};
use sg_platform_demo::{Network, Person};
use sg_proto::{CharacterShell, SuiButton, SuiOpen, SuiResponse, WearableSlot};
use tokio::io::{AsyncBufReadExt, BufReader};

const FOYER: u32 = 1;
const BAR: u32 = 2;
const WALK_SPEED: f32 = 5.5;
const STEP: Duration = Duration::from_millis(80);
const SOON: Duration = Duration::from_secs(20);

const MIRRENS_CREATURE: u64 = 55_000_000_123;
const SORRELS_CREATURE: u64 = 55_000_000_456;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_network_works_from_consent_to_conversation() {
    let mut network = Network::start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    // 1. Mirren links her characters at Lowlight's own page. Nobody hears of any of them until she
    //    shows one, and then of that one only.
    let mut mirren = Person::new(&network.url).unwrap();
    mirren
        .sign_up(&network.mail, "mirren", "Mirren")
        .await
        .unwrap();
    mirren
        .edit(serde_json::json!({ "published": true }))
        .await
        .unwrap();
    let nothing_linked = public_answers(&network).await;
    let landed = mirren
        .link("lowlight", MIRREN_ON_LOWLIGHT, &[VOS, SHADE])
        .await
        .unwrap();
    assert_eq!(landed, "/passport");
    let own = mirren.passport().await.unwrap();
    let hidden: Vec<(&str, bool)> = own
        .characters
        .iter()
        .map(|owned| (owned.character.name.as_str(), owned.public))
        .collect();
    assert_eq!(hidden, [("Mirren Vos", false), ("Shade", false)]);
    assert_eq!(public_answers(&network).await, nothing_linked);

    mirren.show("Mirren Vos", true).await.unwrap();
    let shown = public_answers(&network).await;
    let passport: PublicPassport = serde_json::from_str(&shown[0]).unwrap();
    assert_eq!(passport.characters.len(), 1);
    assert_eq!(passport.characters[0].name, "Mirren Vos");
    assert_eq!(passport.history.len(), 1);
    assert_eq!(passport.history[0].title, "Master Musician");
    for secret in [VOS, SHADE, "Shade", "Outran", MIRREN_ON_LOWLIGHT] {
        let told = shown.iter().any(|answer| answer.contains(secret));
        assert!(!told, "`{secret}` is public");
    }

    // 2. Lowlight closes. What it signed is still in Mirren's hands, and proves itself to anyone
    //    who has the galaxy's public key, without a word from Lowlight or the Platform.
    let lowlight = network.galaxies["lowlight"].endpoint("/");
    network.stop_galaxy("lowlight").await;
    assert!(reqwest::get(lowlight).await.is_err(), "Lowlight still runs");
    let export = mirren.get("/api/v1/me/export").await.unwrap().ok().unwrap();
    let verified = verify_export(&export.body, &trust_file(&network.trusted_keys)).unwrap();
    let mut titles: Vec<&str> = verified.iter().map(|v| v.record.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(titles, ["Master Musician", "Outran a customs patrol"]);
    let proof = format!("/api/v1/attestations/{}", passport.history[0].entry_id);
    let mut stranger = Person::new(&network.url).unwrap();
    let proof: AttestationProof = stranger.get(&proof).await.unwrap().json().unwrap();
    assert_eq!(proof.claims.canonical_character_id, VOS);
    assert_eq!(proof.claims.origin_galaxy_id, "lowlight");
    assert!(export.body.contains(&proof.signed));
    // Neither another galaxy's key nor another text will do.
    let mut mixed_up = network.trusted_keys.clone();
    let other = mixed_up[1].history_public_keys.clone();
    mixed_up[0].history_public_keys = other;
    assert!(verify_export(&export.body, &trust_file(&mixed_up)).is_err());
    let embellished = export.body.replace("Master Musician", "Grand Musician");
    assert!(verify_export(&embellished, &trust_file(&network.trusted_keys)).is_err());

    // 3. The cantina is open because its Shared Core reports, and nobody is in it.
    let empty = SpaceStatus::Open {
        visitors: 0,
        max_visitors: 64,
        galaxies: BTreeSet::new(),
    };
    network
        .cantina_until("open and empty", |status| *status == empty)
        .await
        .unwrap();

    // 4. In game, Mirren uses the terminal, picks the cantina and is given a visit token.
    let mut lowlight = GameServer::start(&network).await;
    let token = lowlight.pick_the_cantina("[0 here]").await;
    assert!(token.starts_with("sgvt2."));

    // 5. She enters with it, and the web counts her.
    lowlight.enter(&token).await;
    lowlight.arrive().await;
    let status = network
        .cantina_until("occupied", |status| *status != empty)
        .await
        .unwrap();
    let one_visitor = SpaceStatus::Open {
        visitors: 1,
        max_visitors: 64,
        galaxies: ["lowlight".to_owned()].into(),
    };
    assert_eq!(status, one_visitor);
    let mut web = Person::new(&network.url).unwrap();
    let listing: Value = web.get("/api/v1/spaces").await.unwrap().json().unwrap();
    assert_eq!(listing[0]["space_id"], CANTINA);
    assert_eq!(listing[0]["status"]["visitors"], 1);
    let page = web.get("/spaces").await.unwrap();
    assert_eq!(page.status, StatusCode::OK);

    // 6. Once she has left, the token she came with is worth nothing. The terminal has a new one.
    lowlight.leave().await;
    network
        .cantina_until("empty again", |status| *status == empty)
        .await
        .unwrap();
    lowlight.enter(&token).await;
    let why = lowlight.sent_home().await;
    assert_eq!(
        why,
        ExitReason::EntryRejected {
            reason: "the single-use visit token has already been redeemed".into()
        }
    );
    let fresh = lowlight.pick_the_cantina("[0 here]").await;
    assert_ne!(fresh, token);
    lowlight.enter(&fresh).await;
    lowlight.arrive().await;

    // Sorrel comes from Tidewater, whose game speaks another dialect, and sees her.
    let (_tidewater, sorrel) = enter_from_tidewater(&network).await;
    sorrel
        .wait_until("Sorrel sees Mirren", |w| w.other("MIRREN VOS").is_some())
        .await;

    // Mirren unlinks the character they are playing. It leaves the web, and nothing changes in the
    // room: no one is sent home, and they walk and talk with the connection they came with.
    let unlink = "/api/v1/me/links/lowlight";
    let unlinked = mirren.send(reqwest::Method::DELETE, unlink, Value::Null);
    unlinked.await.unwrap().ok().unwrap();
    let public = web.get("/api/v1/passports/mirren").await.unwrap();
    let public: PublicPassport = public.json().unwrap();
    assert!(public.characters.is_empty() && public.history.is_empty());
    lowlight.walk(&[place(FOYER, 0.0, -1.0)]).await;
    lowlight.say("Still here.").await;
    sorrel
        .wait_until("Sorrel hears Mirren after the unlink", |w| {
            w.chat.iter().any(|line| line.text == "Still here.")
        })
        .await;
    network
        .cantina_until("as full as before", |status| {
            matches!(status, SpaceStatus::Open { visitors: 2, .. })
        })
        .await
        .unwrap();

    // 7. The Platform goes away. Those who are in the cantina walk and talk on.
    network.stop_platform().await.unwrap();
    assert!(web.get("/api/v1/spaces").await.is_err(), "it still answers");
    lowlight
        .walk(&[
            place(FOYER, 0.0, -0.2),
            place(BAR, 0.0, 0.2),
            place(BAR, 0.0, 2.5),
        ])
        .await;
    sorrel
        .wait_until("Sorrel sees Mirren walk into the bar", |w| {
            let oid = w.other("MIRREN VOS").map(|(oid, _)| oid);
            let stands = oid.and_then(|oid| w.place_of(oid));
            stands.is_some_and(|at| at.cell == BAR && at.distance(&place(BAR, 0.0, 2.5)) < 0.15)
        })
        .await;
    lowlight.say("The band plays on.").await;
    sorrel
        .wait_until("Sorrel hears Mirren", |w| {
            w.chat.iter().any(|line| line.text == "The band plays on.")
        })
        .await;
    sorrel.say("So it does.");
    lowlight
        .peer
        .until("Sorrel's answer", |peer| {
            let chat = peer.view(VOS).chat;
            chat.iter()
                .any(|(_, text)| text == "So it does.")
                .then_some(())
        })
        .await;
    network.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cantina_is_open_only_while_its_node_says_so() {
    let mut network = Network::start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let open = |status: &SpaceStatus| matches!(status, SpaceStatus::Open { .. });
    network.cantina_until("open", open).await.unwrap();
    network.stop_core().await;
    network
        .cantina_until("closed", |status| *status == SpaceStatus::Offline)
        .await
        .unwrap();
    network.stop().await.unwrap();
}

/// The command itself: it says where the web app is and how to sign in, every page says that its
/// content is invented, and it leaves nothing behind.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_demo_starts_with_one_command_and_cleans_up() {
    let temp = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("one-command");
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).unwrap();
    let mut demo = tokio::process::Command::new(env!("CARGO_BIN_EXE_platform-demo"))
        .env("TMPDIR", &temp)
        .env_remove("RUST_LOG")
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(demo.stdout.take().unwrap()).lines();
    let mut said = BTreeMap::new();
    while !said.contains_key("Terminals") {
        let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line());
        let line = line.await.unwrap().unwrap().expect("the demo ended early");
        for label in ["Web app", "Terminals"] {
            if let Some(value) = line.trim().strip_prefix(label) {
                said.insert(label, value.trim().to_owned());
            }
        }
    }
    assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 1);

    let url = &said["Web app"];
    let mut visitor = Person::new(url).unwrap();
    for path in ["/spaces", "/holonet", "/communities", "/passport/mirren"] {
        let page = visitor.get(path).await.unwrap().ok().unwrap();
        assert!(page.body.contains(">Demo data<"), "{path}");
    }
    let discord = serde_json::json!({ "method": "external", "provider_id": "discord" });
    let landed = visitor
        .go_through(
            "/api/v1/sign-in",
            discord,
            &[("account", MIRREN_ON_DISCORD)],
        )
        .await
        .unwrap();
    assert_eq!(landed, "/passport");
    assert!(said["Terminals"].ends_with("(Lowlight)"));
    let passport = visitor.passport().await.unwrap();
    let shown: Vec<(&str, bool)> = passport
        .characters
        .iter()
        .map(|owned| (owned.character.name.as_str(), owned.public))
        .collect();
    assert_eq!(
        shown,
        [("Mirren Vos", true), ("Shade", false), ("Mirren", true)]
    );
    let client = PlatformClient::new(url).unwrap();
    let deadline = Instant::now() + SOON;
    loop {
        let status = client.space(CANTINA).await.unwrap().status;
        if matches!(status, SpaceStatus::Open { visitors, .. } if visitors > 0) {
            break;
        }
        assert!(Instant::now() < deadline, "nobody comes: {status:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let table = visitor.get("/api/v1/communities/the-long-table").await;
    assert!(table.unwrap().ok().unwrap().body.contains("The Long Table"));

    let id = demo.id().unwrap().to_string();
    let interrupted = std::process::Command::new("kill")
        .args(["-INT", &id])
        .status()
        .unwrap();
    assert!(interrupted.success());
    let ended = tokio::time::timeout(SOON, demo.wait()).await.unwrap();
    assert!(ended.unwrap().success());
    assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0);
    std::fs::remove_dir(&temp).unwrap();
}

/// What anyone can read about Mirren, a galaxy included.
async fn public_answers(network: &Network) -> Vec<String> {
    let mut stranger = Person::new(&network.url).unwrap();
    let mut answers = Vec::new();
    for path in [
        "/api/v1/passports/mirren",
        "/api/v1/communities",
        "/api/v1/holonet",
        "/passport/mirren",
    ] {
        answers.push(stranger.get(path).await.unwrap().ok().unwrap().body);
    }
    answers
}

fn place(cell: u32, x: f32, z: f32) -> Place {
    Place::new(cell, x, 0.0, z)
}

fn shell(galaxy_id: &str, character: &str, name: &str) -> CharacterShell {
    let worn = |template: &str| WearableSlot {
        asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
        template_path: template.into(),
        ..Default::default()
    };
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy_id.into(),
        display_name: name.into(),
        species_template: SPECIES_HUMAN_FEMALE.into(),
        scale: 1.0,
        wearables: vec![worn(WEARABLE_SHIRT), worn(WEARABLE_BOOTS)],
        ..Default::default()
    }
}

/// Sorrel, with a token her galaxy asked the Platform for, through Tidewater's Origin Adapter.
async fn enter_from_tidewater(network: &Network) -> (SwgSourceEdgeAdapter, SwgSourceTestClient) {
    let request = VisitRequest {
        canonical_character_id: SORREL.into(),
        origin_guild_id: None,
        client: None,
    };
    let directory = network.directory("tidewater").unwrap();
    let grant = directory.visit_token(CANTINA, &request).await.unwrap();
    let mut adapter = SwgSourceEdgeAdapter::start_classic(
        "127.0.0.1:0".parse().unwrap(),
        network.shared_core("tidewater", "game").unwrap(),
        CANTINA,
    )
    .await
    .unwrap();
    let ticket = b"sorrel".to_vec();
    adapter
        .authorize_entry(
            ticket.clone(),
            EntryAdmission {
                canonical_character_id: SORREL.into(),
                home_oid: SORRELS_CREATURE,
                space_id: CANTINA.into(),
                visit_token: grant.visit_token,
                shell: shell("tidewater", SORREL, "Sorrel Tane"),
                mode: EntryMode::CharacterSelect,
                in_world: None,
                client: None,
                ship: None,
            },
        )
        .await
        .unwrap();
    let login = ClientLogin::new(adapter.local_addr(), ticket, SORRELS_CREATURE);
    let client = SwgSourceTestClient::enter(login).await;
    let event = tokio::time::timeout(SOON, adapter.next_event()).await;
    assert!(matches!(
        event.unwrap(),
        Some(EdgeEvent::VisitStarted { .. })
    ));
    (adapter, client)
}

/// Lowlight's side with Mirren on it: its terminals, and its way to the Shared Core.
struct GameServer {
    directory: PlatformClient,
    terminal: Terminal,
    peer: RunningAdapter,
    /// Where Mirren stands.
    at: Place,
    /// How often Mirren has come home.
    returns: usize,
}

impl GameServer {
    async fn start(network: &Network) -> Self {
        let shared_core = network.shared_core("lowlight", "game").unwrap();
        let peer = TestAdapter::connect(TestAdapterConfig::classic(shared_core));
        Self {
            directory: network.directory("lowlight").unwrap(),
            terminal: Terminal::new(),
            peer: RunningAdapter::start(peer.await.unwrap()),
            at: place(FOYER, 0.0, 0.0),
            returns: 0,
        }
    }

    /// Uses the terminal, picks the cantina, which has `note` beside it, and returns the token.
    async fn pick_the_cantina(&mut self, note: &str) -> String {
        let step = self.terminal.open(Surface::Spaces);
        let window = self.window(step).await;
        assert_eq!(window.title, "Shared Spaces terminal");
        let cantina = format!("Mirren's Saturday Cantina  {note}");
        let row = window.items.iter().position(|item| *item == cantina);
        let row = row.unwrap_or_else(|| panic!("no `{cantina}` in {:?}", window.items));
        let answer = SuiResponse {
            sui_id: window.sui_id,
            button: SuiButton::Ok.into(),
            selected_index: Some(row as u32),
            input_text: String::new(),
        };
        let step = self.terminal.answer(&answer, unix_now());
        let Step::Enter { space_id } = step else {
            panic!("no way in: {step:?}");
        };
        assert_eq!(space_id, CANTINA);
        let request = VisitRequest {
            canonical_character_id: VOS.into(),
            origin_guild_id: Some(GUILD_ID.into()),
            client: None,
        };
        let grant = self.directory.visit_token(&space_id, &request).await;
        grant.unwrap().visit_token
    }

    /// The window that the terminal shows once it has what it asks for.
    async fn window(&mut self, mut step: Step) -> SuiOpen {
        loop {
            step = match step {
                Step::Show(window) => return window,
                Step::Fetch(query) => {
                    let loaded = fetch(&self.directory, &query).await;
                    self.terminal.loaded(loaded, unix_now())
                }
                other => panic!("no window: {other:?}"),
            };
        }
    }

    async fn enter(&mut self, token: &str) {
        let home = ReturnCheckpoint::indoor(
            "tatooine",
            1_082_877,
            [-3.75, 0.5, 12.25],
            [3480.25, 6.75, -4790.5],
            -0.5,
        );
        let admission = EntryAdmission {
            canonical_character_id: VOS.into(),
            home_oid: MIRRENS_CREATURE,
            space_id: CANTINA.into(),
            visit_token: token.into(),
            shell: shell("lowlight", VOS, "MIRREN VOS"),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: home,
            }),
            client: None,
            ship: None,
        };
        self.peer.lock().await.enter(&admission).await.unwrap();
    }

    /// Lets the client load the cantina and stands where the Shared Core says.
    async fn arrive(&mut self) {
        self.peer
            .until("a place", |peer| peer.is_there(VOS).then_some(()))
            .await;
        let mut peer = self.peer.lock().await;
        self.at = peer.view(VOS).place;
        assert!(peer.ready(VOS).await);
    }

    async fn leave(&mut self) {
        assert!(self.peer.lock().await.leave(VOS));
        assert_eq!(self.sent_home().await, ExitReason::LeaveSpace);
    }

    /// Waits until the player comes home once more, and says why.
    async fn sent_home(&mut self) -> ExitReason {
        let returns = self.returns;
        self.returns += 1;
        self.peer
            .until("the way home", |peer| {
                let home = peer.returned().get(returns).copied()?;
                Some(home.reason.clone())
            })
            .await
    }

    /// Walks through these places, as the player's client would report it.
    async fn walk(&mut self, path: &[Place]) {
        for next in path {
            let stride = WALK_SPEED * STEP.as_secs_f32();
            let start = self.at;
            let steps = (start.distance(next) / stride).ceil().max(1.0) as u32;
            for step in 1..=steps {
                let part = step as f32 / steps as f32;
                let from = start.position;
                let [x, y, z] =
                    [0, 1, 2].map(|axis| from[axis] + (next.position[axis] - from[axis]) * part);
                // Cells share their coordinates, and the threshold belongs to the next one.
                let cell = if step == steps { next.cell } else { start.cell };
                let moved = Action::Move {
                    place: Place::new(cell, x, y, z),
                    speed: WALK_SPEED,
                };
                self.peer.act(VOS, moved).await;
                tokio::time::sleep(STEP).await;
            }
            self.at = *next;
        }
    }

    async fn say(&mut self, text: &str) {
        self.peer.act(VOS, Action::Say(text.into())).await;
    }
}

fn unix_now() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap().as_secs()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn demo_consent_isolates_platform_session_cookie_from_mock_origin() {
    use reqwest::header::COOKIE;
    use reqwest::Url;

    let network = Network::start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let mut mirren = Person::new(&network.url).unwrap();
    mirren
        .sign_up(&network.mail, "mirren", "Mirren")
        .await
        .unwrap();

    // Confirm our RFC 6265 cookie jar DOES send the Platform cookie across ports on the same host,
    // so isolation depends on separate loopback hostnames (localhost vs 127.0.0.1).
    let platform_url = Url::parse(&network.url).unwrap();
    let same_host_other_port = format!(
        "http://{}:9999/oauth/authorize",
        platform_url.host_str().unwrap()
    );
    assert!(mirren.has_cookies_for(&same_host_other_port).unwrap());

    let oauth = network
        .app
        .config
        .galaxy("lowlight")
        .unwrap()
        .oauth
        .as_ref()
        .unwrap();
    let origin_url = Url::parse(&oauth.authorization_endpoint).unwrap();
    assert_ne!(
        platform_url.host_str(),
        origin_url.host_str(),
        "Platform ({platform_url}) and Mock Origin ({origin_url}) must use distinct hostnames"
    );
    assert!(
        !mirren
            .has_cookies_for(&oauth.authorization_endpoint)
            .unwrap(),
        "cookie jar must not match Platform session cookie to Mock Origin host"
    );

    let landed = mirren
        .link("lowlight", MIRREN_ON_LOWLIGHT, &[VOS])
        .await
        .unwrap();
    assert_eq!(landed, "/passport");

    let recorded = network.galaxies["lowlight"].requests();
    assert!(
        !recorded.is_empty(),
        "expected OAuth requests recorded by Mock Origin"
    );
    for req in &recorded {
        assert!(
            !req.headers.contains_key(COOKIE),
            "Platform session cookie leaked to Mock Origin on {}",
            req.uri
        );
    }

    network.stop().await.unwrap();
}

/// What the demo offers for a click-through: a new account from a galaxy's own sign-in, a code at the
/// terminal of a galaxy that has no website, and unlinking and linking again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_player_comes_in_with_a_galaxy_and_links_another_in_the_game() {
    let network = Network::start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let mut guest = Person::new(&network.url).unwrap();
    let start = serde_json::json!({ "method": "origin", "galaxy_id": "emberwake" });
    let fields = [
        ("player", GUEST),
        ("decision", "allow"),
        ("character", "emberwake-guest-1"),
    ];
    let landed = guest.go_through("/api/v1/sign-in", start, &fields);
    assert_eq!(landed.await.unwrap(), "/passport?sign_in=new");
    guest.create_account("tam-ember", "Tam").await.unwrap();

    let link_in_game = async |guest: &mut Person| {
        let scope = serde_json::json!({ "galaxy_id": CODE_ONLY });
        let made = guest.post("/api/v1/me/link-codes", scope).await.unwrap();
        let made: serde_json::Value = made.json().unwrap();
        let northstar = &network.galaxies[CODE_ONLY];
        let code = made["code"].as_str().unwrap();
        let claimed = northstar.enter_code("northstar-guest-1", code).await;
        claimed.unwrap();
    };
    let names = async |guest: &mut Person| -> Vec<String> {
        let passport = guest.passport().await.unwrap();
        let characters = passport.characters.into_iter();
        characters.map(|owned| owned.character.name).collect()
    };
    link_in_game(&mut guest).await;
    assert_eq!(names(&mut guest).await, ["Tam Ember", "Tamsin North"]);
    let path = format!("/api/v1/me/links/{CODE_ONLY}");
    let unlinked = guest.send(reqwest::Method::DELETE, &path, serde_json::Value::Null);
    unlinked.await.unwrap().ok().unwrap();
    assert_eq!(names(&mut guest).await, ["Tam Ember"]);
    link_in_game(&mut guest).await;
    assert_eq!(names(&mut guest).await, ["Tam Ember", "Tamsin North"]);
    network.stop().await.unwrap();
}
