//! The scorecard of ADR-0007: the Edge adapter runs a whole evening in a live Shared Space, and every
//! criterion is measured and asserted.
//!
//! ```text
//! cargo test -p sg-adapter-restoration --test scorecard -- --nocapture
//! ```
//!
//! prints it. Clients are simulated and everything runs on one machine, so latencies are the
//! adapter's own cost, not that of a real network.

#[path = "support/source_probe.rs"]
mod source_probe;
mod support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sg_adapter_common::client::{AdapterClientConfig, SgAdapterClient};
use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_common::content_catalog::{classic_base_catalog, TemplateKind};
use sg_adapter_common::entry::{EntryMode, ExitReason, ReturnAction};
use sg_adapter_restoration::dialect::Restoration;
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::link::{EntryAdmission, LinkEvent, SharedCoreLink};
use sg_adapter_restoration::presentation::Presenter;
use sg_adapter_restoration::test_client::{ClientLogin, InstalledClient, Place, SimulatedClient};
use sg_adapter_restoration::wire::{encode_customization, Package};
use sg_gateway::GatewayServer;
use sg_modules::{ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1};
use sg_proto::{
    EmoteAction, EnterSpaceRequest, ModerationAction, ModerationCommand, ModuleFrame, Payload,
    SpatialChat, SuiButton, Transform,
};
use source_probe::{SourceCreo1, SourceCreo4, SourceCreo6, SourceProbe};
use support::*;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const REFERENCE: &str = "reference-galaxy";
const EDGE: &str = "restoration-edge";
const SOURCE_EDGE: &str = "source-edge";

const SPEED: f32 = 5.5;
const STEP: Duration = Duration::from_millis(100);
const EXCHANGES: usize = 25;
const MAX_JITTER: Duration = Duration::from_millis(100);
const MAX_ROUND_TRIP: Duration = Duration::from_millis(500);

// The reference visitor

/// A visitor from a third galaxy that speaks `sg-proto` directly. It wears the custom robe, answers
/// speech and emotes, and records what the Shared Core sends.
struct Reference {
    received: Arc<Mutex<Vec<(Instant, u64, Payload)>>>,
    outgoing: mpsc::UnboundedSender<Payload>,
    task: JoinHandle<()>,
}

impl Reference {
    async fn join(core: &GatewayServer) -> Self {
        Self::join_with(core_client(core, REFERENCE)).await
    }

    async fn join_with(config: AdapterClientConfig) -> Self {
        let mut client = SgAdapterClient::connect(config).await.unwrap();
        let admission = admission(REFERENCE, "greedo");
        let request = EnterSpaceRequest {
            space_id: admission.space_id,
            visit_token: admission.visit_token,
            character_shell: Some(admission.shell),
            ..Default::default()
        };
        client.enter_space(request).await.unwrap();
        let envelope = client.recv().await.unwrap().unwrap();
        let Some(Payload::EnterSpaceResp(response)) = envelope.payload else {
            panic!("expected an answer to EnterSpace");
        };
        let visit_id = response.visit_id;
        assert_ne!(visit_id, 0);

        let received = Arc::new(Mutex::new(Vec::new()));
        let (outgoing, mut queue) = mpsc::unbounded_channel::<Payload>();
        let log = received.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    frame = client.recv() => {
                        let Ok(Some(envelope)) = frame else {
                            return;
                        };
                        let Some(payload) = envelope.payload else {
                            continue;
                        };
                        let reply: Option<Payload> = match &payload {
                            Payload::SpatialChat(chat) => chat
                                .text
                                .strip_prefix("ping ")
                                .map(|n| say(&format!("pong {n}"))),
                            Payload::EmoteAction(_) => {
                                let answer = EmoteAction {
                                    emote: "bow".into(),
                                    target_visit_id: envelope.visit_id,
                                    ..Default::default()
                                };
                                Some(answer.into())
                            }
                            _ => None,
                        };
                        if let Some(reply) = reply {
                            client.send_payload(visit_id, reply).await.unwrap();
                        }
                        log.lock().unwrap().push((Instant::now(), envelope.visit_id, payload));
                    }
                    Some(payload) = queue.recv() => {
                        client.send_payload(visit_id, payload).await.unwrap();
                    }
                }
            }
        });
        Self {
            received,
            outgoing,
            task,
        }
    }

    /// Arrival time and transform of every move of `visit_id`.
    fn moves_of(&self, visit_id: u64) -> Vec<(Instant, Transform)> {
        let received = self.received.lock().unwrap();
        received
            .iter()
            .filter_map(|(at, subject, payload)| match payload {
                Payload::VisitorTransform(moved) if *subject == visit_id => {
                    Some((*at, moved.transform?))
                }
                _ => None,
            })
            .collect()
    }

    fn heard(&self, text: &str) -> bool {
        let received = self.received.lock().unwrap();
        received
            .iter()
            .any(|(_, _, payload)| matches!(payload, Payload::SpatialChat(c) if c.text == text))
    }

    fn moderate(&self, action: ModerationAction, target_visit_id: u64, reason: &str) {
        let command = ModerationCommand {
            action: action.into(),
            target_visit_id,
            reason: reason.into(),
        };
        self.outgoing.send(command.into()).unwrap();
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn say(text: &str) -> Payload {
    SpatialChat {
        text: text.into(),
        ..Default::default()
    }
    .into()
}

// The galaxy under test

/// What a player sees of another character.
#[derive(Clone, Debug, PartialEq)]
struct Looks {
    template_crc: u32,
    scale: f32,
    appearance: String,
    /// Template and appearance of every item the client drew.
    outfit: Vec<(u32, String)>,
    /// Whether the client gave up on the outfit.
    abandoned: bool,
}

impl Looks {
    /// How the reference visitor must look: everything but the robe nobody else has.
    fn expected() -> Self {
        let shell = shell(REFERENCE, "greedo");
        let item = |path, color| {
            let vars = worn(path, color).customization_vars;
            (client_crc(path), encode_customization(&vars))
        };
        Self {
            template_crc: client_crc(&shell.species_template),
            scale: shell.scale,
            appearance: encode_customization(&shell.customization_vars),
            outfit: vec![item(WEARABLE_SHIRT, 0), item(WEARABLE_BOOTS, 12)],
            abandoned: false,
        }
    }
}

/// Lets time pass until `condition` holds, and returns how long that took.
async fn until<D: InstalledClient>(
    edge: &mut Edge<D>,
    what: &str,
    condition: impl Fn(&Edge<D>) -> bool,
) -> Duration {
    let start = Instant::now();
    while !condition(edge) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "waited in vain until {what}"
        );
        edge.run(Duration::from_millis(1)).await;
    }
    start.elapsed()
}

/// An Edge adapter with its players, through whose eyes and hands it is driven.
struct Edge<D> {
    adapter: EdgeAdapter,
    clients: Vec<(String, SimulatedClient<D>)>,
    returned: Vec<ReturnAction>,
}

impl<D: InstalledClient> Edge<D> {
    async fn start(core: &GatewayServer, galaxy: &str, presenter: Presenter) -> Self {
        Self::start_with(core_client(core, galaxy), presenter).await
    }

    async fn start_with(shared_core: AdapterClientConfig, presenter: Presenter) -> Self {
        let bind_addr = "127.0.0.1:0".parse().unwrap();
        let config = EdgeConfig {
            presenter,
            ..EdgeConfig::classic(bind_addr, shared_core, CANTINA)
        };
        Self {
            adapter: EdgeAdapter::start_with_dialect::<D>(config).await.unwrap(),
            clients: Vec::new(),
            returned: Vec::new(),
        }
    }

    fn client(&self, character: &str) -> &SimulatedClient<D> {
        let mut clients = self.clients.iter();
        &clients.find(|(name, _)| name == character).unwrap().1
    }

    /// Enters and waits until the player is in the Shared Space.
    async fn enter(&mut self, admission: EntryAdmission) -> u64 {
        let character = admission.canonical_character_id.clone();
        self.adapter
            .authorize_entry(token(&character), admission)
            .await
            .unwrap();
        let login = ClientLogin::new(
            self.adapter.local_addr(),
            token(&character),
            home_oid(&character),
        );
        let client = SimulatedClient::<D>::enter(login).await;
        self.clients.push((character, client));
        match within("the visit", self.adapter.next_event()).await {
            Some(EdgeEvent::VisitStarted { visit_id, .. }) => visit_id,
            other => panic!("expected a visit, got {other:?}"),
        }
    }

    /// Lets time pass.
    async fn run(&mut self, time: Duration) {
        let deadline = tokio::time::Instant::now() + time;
        while let Ok(event) = tokio::time::timeout_at(deadline, self.adapter.next_event()).await {
            if let Some(EdgeEvent::Returned(action)) = event {
                self.returned.push(action);
            }
        }
    }

    fn move_to(&mut self, character: &str, place: Place) {
        self.client(character).move_to(place, SPEED);
    }

    fn say(&mut self, character: &str, text: &str) {
        self.client(character).say(text);
    }

    fn emote(&mut self, character: &str, emote: &str) {
        self.client(character).emote(emote, None);
    }

    /// Confirms the only open window, with `row` selected if it is a list.
    fn confirm_window(&mut self, character: &str, row: Option<u32>) {
        let client = self.client(character);
        let page = *client.world().pages.keys().next().unwrap();
        client.answer_page(page, SuiButton::Ok, row, "");
    }

    fn heard(&self, character: &str) -> Vec<(Instant, String)> {
        let world = self.client(character).world();
        world.chat.iter().map(|c| (c.at, c.text.clone())).collect()
    }

    fn emotes_seen(&self, character: &str) -> Vec<(Instant, String)> {
        let world = self.client(character).world();
        world
            .emotes
            .iter()
            .map(|e| (e.at, e.emote.clone()))
            .collect()
    }

    fn corrections(&self, character: &str) -> Vec<(Instant, Place)> {
        let world = self.client(character).world();
        world.corrections.iter().map(|c| (c.at, c.place)).collect()
    }

    fn open_windows(&self, character: &str) -> Vec<u32> {
        let world = self.client(character).world();
        world.pages.keys().map(|&page| page as u32).collect()
    }

    fn looks(&self, character: &str, other: &str) -> Option<Looks> {
        let world = self.client(character).world();
        let (oid, object) = world.other(other)?;
        let outfit = world.outfit_of(oid).into_iter();
        Some(Looks {
            template_crc: object.template_crc,
            scale: object.scale,
            appearance: object.appearance.clone(),
            outfit: outfit.map(|i| (i.template_crc, i.appearance)).collect(),
            abandoned: object.outfit_abandoned,
        })
    }

    fn returned(&mut self) -> Vec<ReturnAction> {
        self.returned.clone()
    }

    async fn leftovers(&mut self) -> usize {
        let stats = self.adapter.stats().await.unwrap();
        let clients = self.clients.iter().map(|(_, client)| client.world());
        let on_clients: usize = clients.map(|w| w.foreign_objects() + w.faults.len()).sum();
        stats.active_entries + stats.visitors + stats.visitor_ids + on_clients
    }
}

// The scenario

#[derive(Clone, Copy, Debug, Default)]
struct Latency {
    median: Duration,
    max: Duration,
    min: Duration,
}

impl Latency {
    fn of(mut samples: Vec<Duration>) -> Self {
        samples.sort();
        Self {
            median: samples[samples.len() / 2],
            max: samples[samples.len() - 1],
            min: samples[0],
        }
    }

    fn jitter(&self) -> Duration {
        self.max - self.min
    }
}

impl std::fmt::Display for Latency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let millis = |duration: Duration| duration.as_secs_f64() * 1000.0;
        write!(f, "{:.2} / {:.2} ms", millis(self.median), millis(self.max))
    }
}

#[derive(Debug, Default)]
struct Scorecard {
    /// Items of the reference visitor's outfit that the player does not see.
    stripped: usize,
    moves: usize,
    move_delivery: Latency,
    correction: Latency,
    chat: Latency,
    emote: Latency,
    window: Latency,
    kick: Duration,
    crash: Duration,
}

/// Two loops that touch in front of the bar, in steps of one update each.
fn figure_eight() -> Vec<Place> {
    const RADIUS: f32 = 1.6;
    const PER_LOOP: usize = 20;
    let circle = |side: f32| {
        (1..=PER_LOOP).map(move |step| {
            let angle = step as f32 / PER_LOOP as f32 * std::f32::consts::TAU;
            let x = side * RADIUS * (1.0 - angle.cos());
            bar(x, 2.5 + RADIUS * angle.sin())
        })
    };
    circle(1.0).chain(circle(-1.0)).collect()
}

/// Runs the whole scenario except the crash. `han` stays, `lando` is kicked.
async fn run_scenario<D: InstalledClient>(
    edge: &mut Edge<D>,
    galaxy: &str,
    reference: &Reference,
) -> Scorecard {
    let mut score = Scorecard::default();
    let han = edge.enter(in_world_admission(galaxy, "han")).await;

    // Visual fidelity: the reference visitor wears an item this galaxy does not know.
    until(edge, "the reference visitor is visible", |edge| {
        edge.looks("han", "GREEDO").is_some()
    })
    .await;
    let (expected, looks) = (Looks::expected(), edge.looks("han", "GREEDO").unwrap());
    assert_eq!(looks, expected);
    score.stripped = expected.outfit.len() - looks.outfit.len();

    // Movement: through the portal and around a figure eight, at the pace of a running player.
    let mut path = vec![
        foyer(0.0, -2.5),
        foyer(0.0, -2.0),
        foyer(0.0, -1.5),
        foyer(0.0, -1.0),
    ];
    path.extend([
        foyer(0.0, -0.5),
        foyer(0.0, -0.2),
        bar(0.0, 0.2),
        bar(0.0, 0.7),
    ]);
    path.extend([1.2, 1.7, 2.2, 2.5].map(|z| bar(0.0, z)));
    path.extend(figure_eight());
    let mut sent = Vec::new();
    for &place in &path {
        sent.push(Instant::now());
        edge.move_to("han", place);
        edge.run(STEP).await;
    }
    until(edge, "every move is delivered", |_| {
        reference.moves_of(han).len() >= path.len()
    })
    .await;
    let moves = reference.moves_of(han);
    assert_eq!(moves.len(), path.len(), "every move arrives once");
    assert_eq!(
        edge.corrections("han"),
        [],
        "honest movement is not corrected"
    );
    for ((_, seen), place) in moves.iter().zip(&path) {
        let seen_at = Place::new(seen.cell_id, seen.x, seen.y, seen.z);
        assert_eq!(seen.cell_id, place.cell);
        assert!(seen_at.distance(place) < 0.01, "{seen:?} is not {place:?}");
    }
    let delays = moves.iter().zip(&sent).map(|((at, _), sent)| *at - *sent);
    score.moves = moves.len();
    score.move_delivery = Latency::of(delays.collect());
    assert!(score.move_delivery.jitter() < MAX_JITTER);

    // Collision: into the side wall, and back to where the Shared Core last saw the player.
    let before = *path.last().unwrap();
    let mut corrections = Vec::new();
    for attempt in 1..=5 {
        let start = Instant::now();
        edge.move_to("han", beyond_the_wall());
        until(edge, "the wall pushes back", |edge| {
            edge.corrections("han").len() == attempt
        })
        .await;
        let (at, place) = edge.corrections("han")[attempt - 1];
        assert_eq!(place.cell, BAR);
        assert!(place.distance(&before) < 0.01);
        corrections.push(at - start);
        // The next move must be accepted, or the correction would fight the player.
        let moves = reference.moves_of(han).len();
        edge.run(Duration::from_millis(20)).await;
        edge.move_to("han", before);
        until(edge, "movement goes on", |_| {
            reference.moves_of(han).len() == moves + 1
        })
        .await;
    }
    assert!(reference
        .moves_of(han)
        .iter()
        .all(|(_, seen)| seen.cell_id == FOYER || seen.z > 0.0));
    score.correction = Latency::of(corrections);
    assert!(score.correction.max < MAX_JITTER);

    // Chat, emotes and windows: there and back, every time.
    let (mut chat, mut emote, mut window) = (Vec::new(), Vec::new(), Vec::new());
    for n in 0..EXCHANGES {
        let start = Instant::now();
        edge.say("han", &format!("ping {n}"));
        let pong = format!("pong {n}");
        let find = |edge: &Edge<D>| {
            edge.heard("han")
                .into_iter()
                .find(|(_, text)| *text == pong)
        };
        until(edge, "the reply is heard", |edge| find(edge).is_some()).await;
        chat.push(find(edge).unwrap().0 - start);

        let start = Instant::now();
        edge.emote("han", "wave");
        let bows = |edge: &Edge<D>| {
            let mut emotes = edge.emotes_seen("han");
            emotes.retain(|(_, emote)| emote == "bow");
            emotes
        };
        until(edge, "the bow is seen", |edge| bows(edge).len() > n).await;
        emote.push(bows(edge)[n].0 - start);

        // Only the Shared Core can turn the selected row into the visitor's profile, so the second
        // window shows that the answer to the first arrived.
        let start = Instant::now();
        edge.say("han", "/who");
        until(edge, "the directory opens", |edge| {
            edge.open_windows("han").len() == 1
        })
        .await;
        window.push(start.elapsed());
        let directory = edge.open_windows("han")[0];
        let start = Instant::now();
        edge.confirm_window("han", Some(0));
        until(edge, "the profile opens", |edge| {
            edge.open_windows("han").iter().any(|&id| id != directory)
        })
        .await;
        window.push(start.elapsed());
        edge.confirm_window("han", None);
        until(edge, "the profile closes", |edge| {
            edge.open_windows("han").is_empty()
        })
        .await;
    }
    score.chat = Latency::of(chat);
    score.emote = Latency::of(emote);
    score.window = Latency::of(window);
    for latency in [score.chat, score.emote, score.window] {
        assert!(latency.max < MAX_ROUND_TRIP);
    }

    // Moderation: muted, then sent home to the exact place of departure.
    let lando = edge.enter(in_world_admission(galaxy, "lando")).await;
    reference.moderate(ModerationAction::Mute, lando, "");
    edge.run(Duration::from_millis(50)).await;
    edge.say("lando", &format!("{galaxy} muted"));
    edge.say("han", &format!("{galaxy} audible"));
    until(edge, "Han is heard", |_| {
        reference.heard(&format!("{galaxy} audible"))
    })
    .await;
    assert!(!reference.heard(&format!("{galaxy} muted")));
    let start = Instant::now();
    reference.moderate(ModerationAction::Kick, lando, "enough");
    while edge.returned().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "Lando is not home"
        );
        edge.run(Duration::from_millis(1)).await;
    }
    score.kick = start.elapsed();
    let returned = edge.returned();
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0].canonical_character_id, "lando");
    assert_eq!(returned[0].restore_checkpoint, Some(checkpoint()));
    assert!(matches!(
        returned[0].reason,
        ExitReason::VisitorKicked { .. }
    ));

    // Leia enters the other way, from character select, for the crash.
    edge.enter(admission(galaxy, "leia")).await;
    score
}

/// Waits until everyone is home after the Shared Core died, and checks that nothing is left.
async fn survive_crash<D: InstalledClient>(edge: &mut Edge<D>, since: Instant) -> Duration {
    while edge.returned().len() < 3 {
        assert!(
            since.elapsed() < Duration::from_secs(5),
            "players are stuck"
        );
        edge.run(Duration::from_millis(1)).await;
    }
    let elapsed = since.elapsed();
    let returned = edge.returned();
    assert_eq!(returned.len(), 3, "everyone returns exactly once");
    for (character, mode) in [
        ("han", EntryMode::InWorldAddon),
        ("leia", EntryMode::CharacterSelect),
    ] {
        let mut actions = returned.iter();
        let action = actions
            .find(|action| action.canonical_character_id == character)
            .unwrap();
        assert_eq!(action.reason, ExitReason::CoreDisconnected);
        assert_eq!(action.mode, mode);
        let expected = (mode == EntryMode::InWorldAddon).then(checkpoint);
        assert_eq!(action.restore_checkpoint, expected);
    }
    // Clients learn about it a moment after the Origin Galaxy.
    edge.run(Duration::from_millis(100)).await;
    assert_eq!(edge.leftovers().await, 0, "something of the visit is left");
    elapsed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_edge_adapter_meets_the_scorecard() {
    let core = start_core(&[(REFERENCE, "greedo")]).await;
    let reference = Reference::join(&core).await;
    let mut edge = Edge::<Restoration>::start(&core, EDGE, Presenter::classic()).await;
    let mut score = run_scenario(&mut edge, EDGE, &reference).await;
    let stats = edge.adapter.stats().await.unwrap();

    let killed = Instant::now();
    drop(core);
    score.crash = survive_crash(&mut edge, killed).await;

    println!("\n| Criterion | Edge |\n|---|---|");
    let row = |name: &str, measured: String| println!("| {name} | {measured} |");
    let millis = |time: Duration| format!("{:.2} ms", time.as_secs_f64() * 1000.0);
    row("Outfit items stripped", score.stripped.to_string());
    row("Accepted moves", score.moves.to_string());
    let delivery = score.move_delivery;
    row("Move delivery (median / max)", delivery.to_string());
    row("Move jitter (max - min)", millis(delivery.jitter()));
    let correction = score.correction.to_string();
    row("Wall correction (median / max)", correction);
    row("Chat round trip (median / max)", score.chat.to_string());
    row("Emote round trip (median / max)", score.emote.to_string());
    row("SUI round trip (median / max)", score.window.to_string());
    row("Kick to home", millis(score.kick));
    row("Crash to everyone home", millis(score.crash));
    let bytes = stats.visitor_bytes / stats.visitors_created;
    row("Bytes to show a visitor", bytes.to_string());
}

/// Without the filter, the custom robe costs the visitor every item after it. This shows that the
/// scenario above would notice.
#[tokio::test]
async fn an_unfiltered_wearable_would_strip_the_outfit() {
    const PACKS: [&str; 2] = [ASSETS_CLASSIC_BASE_V1, CUSTOM_PACK];
    let core = host([cantina_space(CANTINA, &[], &[], &PACKS)], |config| config).await;
    let connect = |galaxy| core_client(&core, galaxy).with_asset_packs(PACKS);
    let _reference = Reference::join_with(connect(REFERENCE)).await;

    // The space admits the robe, and an adapter wrongly believes its clients have it.
    let mut catalog = classic_base_catalog();
    catalog.register(CUSTOM_PACK, CUSTOM_ROBE, TemplateKind::Wearable);
    let admitted: BTreeSet<_> = catalog.pack_ids();
    let careless = Presenter::new(catalog, admitted, SPECIES_HUMAN_MALE).unwrap();
    let mut edge = Edge::<Restoration>::start_with(connect(EDGE), careless).await;
    edge.enter(admission(EDGE, "han")).await;
    until(&mut edge, "the reference visitor is visible", |edge| {
        edge.looks("han", "GREEDO").is_some()
    })
    .await;
    let looks = edge.looks("han", "GREEDO").unwrap();
    assert!(looks.abandoned);
    assert_eq!(
        looks.outfit.len(),
        1,
        "only the shirt before the robe is left"
    );
}

/// Portability: the edge adapter serves SWG Source clients once given their dialect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_edge_adapter_ports_to_swg_source_with_a_dialect() {
    assert_eq!(SourceCreo1::FIELD_COUNT, 4);
    assert_eq!(SourceCreo4::FIELD_COUNT, 16);
    assert_eq!(SourceCreo6::FIELD_COUNT, 35);

    let core = start_core(&[]).await;
    let _reference = Reference::join(&core).await;
    let presenter = Presenter::classic();
    let mut edge = Edge::<SourceProbe>::start(&core, SOURCE_EDGE, presenter).await;
    edge.enter(in_world_admission(SOURCE_EDGE, "han")).await;
    edge.enter(admission(SOURCE_EDGE, "leia")).await;
    until(&mut edge, "everyone is visible", |edge| {
        edge.looks("han", "GREEDO").is_some() && edge.looks("leia", "HAN").is_some()
    })
    .await;
    assert_eq!(edge.looks("han", "GREEDO"), Some(Looks::expected()));

    edge.client("han")
        .walk(&through_the_portal(), SPEED, STEP)
        .await;
    until(&mut edge, "Leia sees Han in the cantina", |edge| {
        let world = edge.client("leia").world();
        let han = world.other("HAN").and_then(|(oid, _)| world.place_of(oid));
        // This client's transforms are rounded to an eighth of a metre.
        han.is_some_and(|han| han.cell == BAR && han.distance(&bar(0.0, 2.5)) < 0.1)
    })
    .await;
    edge.move_to("han", beyond_the_wall());
    until(&mut edge, "the wall pushes back", |edge| {
        edge.corrections("han").len() == 1
    })
    .await;
    edge.say("han", "ping");
    edge.say("han", "/info");
    until(&mut edge, "speech and window arrive", |edge| {
        let heard = edge.heard("leia").iter().any(|(_, text)| text == "ping");
        heard && edge.open_windows("han").len() == 1
    })
    .await;
    for (_, client) in &edge.clients {
        assert_eq!(client.world().faults, Vec::<String>::new());
    }

    let is_code = |line: &&str| !line.trim().is_empty() && !line.trim().starts_with("//");
    let lines = source_probe::SOURCE.lines().filter(is_code).count();
    println!("\nThe SWG Source dialect takes {lines} lines of code.");
    assert!(lines < 250, "the dialect no longer covers the differences");
}

/// Extensibility: frames of Capabilities that no adapter knows reach the code that adapters are
/// built on unchanged, so a new one needs translation in the adapter but no new transport.
#[tokio::test]
async fn frames_of_new_capabilities_reach_the_adapters() {
    const MODULES: [&str; 2] = ["sg.shared.capability.entertain.v1", SYS_ASSETS_STREAM_V1];
    let core = start_core_offering(&MODULES).await;
    let connect = |galaxy| {
        let mut config = core_client(&core, galaxy);
        for module in MODULES {
            config = config.with_handler(module);
        }
        let catalog = classic_base_catalog();
        async move { SharedCoreLink::connect(config, &catalog).await }
    };
    let mut ours = connect(EDGE).await.unwrap();
    let mut theirs = connect(SOURCE_EDGE).await.unwrap();
    let han = arrive(&mut ours, admission(EDGE, "han")).await;
    arrive(&mut theirs, admission(SOURCE_EDGE, "leia")).await;

    for module in MODULES {
        let frame = ModuleFrame {
            module_id: module.into(),
            message_type: 7,
            payload: vec![0, 1, 254, 255],
        };
        ours.send(han, frame.clone()).await;
        let received = within("the pack frame", theirs.next_event()).await;
        let LinkEvent::Frame { visit_id, payload } = received else {
            panic!("expected a frame of {module}");
        };
        assert_eq!((visit_id, payload), (han, frame.into()));
    }
}

async fn arrive(link: &mut SharedCoreLink, admission: EntryAdmission) -> u64 {
    link.begin_entry(&admission, false).await.unwrap();
    link.request_entry(&admission.canonical_character_id)
        .await
        .unwrap();
    match within("the visit", link.next_event()).await {
        LinkEvent::Entered(entered) => entered.visit_id,
        _ => panic!("expected to enter"),
    }
}
