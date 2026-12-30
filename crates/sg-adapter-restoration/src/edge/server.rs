//! The task that owns every client session, the Shared Core link and the translation between them.

mod flight;
mod gameplay;

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{BuildHasher, Hasher};
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sg_adapter_common::badge::plain_name;
use sg_adapter_common::entry::{CharacterLifecycleState, EntryPlan, ExitReason, ReturnAction};
use sg_adapter_common::soe_udp::{
    soe_op, swg_crc32, GameMessage, SoePacket, SoeSessionCodec, DEFAULT_MAX_PACKET_SIZE,
    SOE_PROTOCOL_VERSION,
};
use sg_modules::SYS_DOUBLE_HOOKS_V1;
use sg_proto::{
    CharacterShell, ClientSupport, DisplayFrame, EmoteAction, FlightFrame, GalaxyEvent, HookFrame,
    ModerationAction, ModerationCommand, ModuleFrame, MoveCorrection, MoveRejection, OriginRule,
    Payload, Posture, PostureChange, SceneEntity, SceneEntityUsed, SceneFrame, ScenePerformance,
    SpaceNotification, SpatialChat, SuiKind, Transform, Visitor,
};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, mpsc, oneshot};

use flight::{Helm, KnownFlight};
use gameplay::{Bars, Waiting};

use super::outbox::Outbox;
use super::scene::SceneLayout;
use super::{EdgeCommand, EdgeConfig, EdgeError, EdgeEvent, EdgeStats, RejectedMoves};
use crate::dialect::{ClientDialect, ClientPermissions, Gauges};
use crate::hooks::{Answer, Calls, JsonObject, Questions};
use crate::link::{EnteredVisit, EntryAdmission, LinkEvent, SharedCoreLink};
use crate::movement::{CorrectionVerdict, MoveTracker};
use crate::objects::{SceneChange, SceneObject, SceneObjects, Showing};
use crate::oid::{self, OidAllocator};
use crate::presentation::{
    ClientPresenters, ObjectForm, PresentedCharacter, PresentedObject, Presenter,
};
use crate::session::CloseReason;
use crate::ship::{Ship, ShipIds};
use crate::social::{
    emote_name, posture_for_command, posture_from_wire, posture_to_wire, social_type,
};
use crate::sui_page::{open_page, page_answer};
use crate::wire::{
    command, creature_posture, expect_network_version, ChatSystemMessage, ClientIdMsg,
    CmdSceneReady, CommandQueueEnqueue, CommandQueueRemove, ControllerData,
    CreateProjectileMessage, DataTransform, ErrorMessage, GameWire, LogoutMessage,
    ObjControllerMessage, ObjectMenu, ObjectMenuItem, ObjectMenuSelectMessage, SceneDestroyObject,
    SelectCharacter, ShipUpdateTransformMessage, SocialMessage, SpatialChatMessage,
    SuiEventNotification, SuiForceClosePage, WireError,
};

/// How often resends, timeouts and closing sessions are looked after.
const TICK: Duration = Duration::from_millis(10);
/// How long a client that is being disconnected may take to acknowledge its last messages.
const LINGER: Duration = Duration::from_secs(2);
/// Smaller packets could not carry a fragment.
const MIN_PACKET_SIZE: u32 = 64;
const CHAT_VOLUME: u16 = 100;
/// Typing this in spatial chat brings a visitor home.
const LEAVE_COMMAND: &str = "/leave";

pub(super) enum Command {
    Authorize {
        login_token: Vec<u8>,
        admission: Box<EntryAdmission>,
        reply: oneshot::Sender<Result<EntryPlan, EdgeError>>,
    },
    Leave {
        canonical_character_id: String,
        reply: oneshot::Sender<Result<(), EdgeError>>,
    },
    Moderate {
        moderator_character_id: String,
        action: ModerationAction,
        target_visit_id: u64,
        reason: String,
        reply: oneshot::Sender<Result<(), EdgeError>>,
    },
    PassOn {
        canonical_character_id: String,
        event: GalaxyEvent,
        reply: oneshot::Sender<Result<(), EdgeError>>,
    },
    Trigger {
        canonical_character_id: String,
        name: String,
        data: JsonObject,
        waits: bool,
        reply: oneshot::Sender<Result<u64, EdgeError>>,
    },
    Answer {
        call_id: u64,
        answer: Answer,
        reply: oneshot::Sender<bool>,
    },
    State {
        canonical_character_id: String,
        reply: oneshot::Sender<CharacterLifecycleState>,
    },
    Stats {
        reply: oneshot::Sender<EdgeStats>,
    },
    SwitchOff {
        reply: oneshot::Sender<()>,
    },
    SwitchOn {
        reply: oneshot::Sender<()>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Object ids of effects follow those of the scenery.
const FIRST_EFFECT: u32 = 1 << 16;
/// How many effects a client keeps before the oldest goes.
const EFFECT_IDS: u32 = 256;

/// A login the Origin Galaxy issued and no client has used yet.
struct Ticket {
    canonical_character_id: String,
    expires_at: Instant,
}

/// A character between authorization and return.
struct Character {
    home_oid: u64,
    shell: CharacterShell,
    /// Looks in its Origin Galaxy, which may have items the Shared Space does not admit.
    home_looks: PresentedCharacter,
    /// What its client supports, if that differs from the galaxy's others.
    support: Option<ClientSupport>,
    /// What it flies, if that is not what the galaxy's others do.
    ship: Option<Ship>,
    client: Option<SocketAddr>,
}

struct Client {
    session: Outbox,
    connected_at: Instant,
    stage: Stage,
    /// Set once the client is to be disconnected, at the latest at this time.
    closing: Option<Instant>,
}

enum Stage {
    /// Waiting for `ClientIdMsg`.
    Connected,
    /// Waiting for `SelectCharacter`.
    LoggedIn {
        login_token: Vec<u8>,
    },
    /// Waiting for the Shared Core.
    Entering {
        canonical_character_id: String,
        entered_at: Instant,
    },
    Visiting(Visit),
    /// Back in its Origin Galaxy. The adapter only keeps the connection alive.
    Home {
        /// Scenes the client was sent and has not reported as loaded.
        loading: u32,
    },
    /// Turned away.
    Refused,
}

struct Visit {
    canonical_character_id: String,
    visit_id: u64,
    space_id: String,
    /// What this client can display.
    presenter: Arc<Presenter>,
    /// The client's own character.
    creature: u64,
    /// When the visit entered `Stage::Visiting` (waiting for `CmdSceneReady`).
    entered_at: Instant,
    /// Whether the client has loaded the Shared Space's scene.
    loaded: bool,
    moves: MoveTracker,
    /// The teleport the client has yet to acknowledge. Until then its movement is outdated.
    teleport: Option<i32>,
    teleports: i32,
    windows: BTreeMap<u32, SuiKind>,
    /// Other visitors that exist on the client.
    shown: BTreeSet<u64>,
    /// Those that the client has yet to be told of, with the posture that this visit knows them in.
    /// They follow as the client has room, so that a crowd does not overwhelm it.
    awaited: BTreeMap<u64, i32>,
    /// See [`EnteredVisit::takes_commands`].
    takes_commands: bool,
    /// What the space has the galaxy do by itself with this visitor's commands.
    rules: Vec<OriginRule>,
    /// Commands that the Shared Core has yet to decide about, by hook id.
    waiting: BTreeMap<u64, Waiting>,
    /// How often the bars of each creature changed since the client has it, by visit.
    bar_changes: BTreeMap<u64, u32>,
    /// For a visitor who flies.
    helm: Option<Helm>,
    /// The visitors whose ships exist on the client, with the number of weapons that it shows on each.
    /// All of them are in `shown`.
    ships: BTreeMap<u64, u32>,
}

/// A visitor from any Origin Galaxy.
struct KnownVisitor {
    space_id: String,
    shell: CharacterShell,
    /// Where it is now.
    transform: Transform,
    moves: i32,
    /// For one who flies, as those know it who do so too.
    flight: Option<KnownFlight>,
}

/// The scene of each Shared Space.
struct Scenes {
    /// For those that do not bring their own.
    configured: SceneLayout,
    brought: BTreeMap<String, SceneLayout>,
}

impl Scenes {
    fn of(&self, space_id: &str) -> &SceneLayout {
        self.brought.get(space_id).unwrap_or(&self.configured)
    }
}

pub(super) struct Server<D> {
    config: EdgeConfig,
    scenes: Scenes,
    presenters: ClientPresenters,
    socket: UdpSocket,
    link: SharedCoreLink,
    events: mpsc::UnboundedSender<EdgeEvent>,
    notifications: broadcast::Sender<SpaceNotification>,
    clients: HashMap<SocketAddr, Client>,
    tickets: BTreeMap<Vec<u8>, Ticket>,
    characters: BTreeMap<String, Character>,
    visitors: BTreeMap<u64, KnownVisitor>,
    /// What the Shared Spaces show. All clients of the galaxy have the same templates, so an object
    /// with looks exists on every client in its space.
    objects: SceneObjects,
    oids: OidAllocator,
    /// The bars that scripts gave visitors, by visit.
    bars: BTreeMap<u64, Bars>,
    /// What ships show of their state, by object id.
    gauges: BTreeMap<u64, Gauges>,
    ship_ids: ShipIds,
    /// The last number of a command or a trigger that waits for a verdict.
    last_hook: u64,
    /// Triggers that the galaxy waits for a verdict on.
    triggers: Questions,
    calls: Calls,
    visitor_bytes: u64,
    visitors_created: u64,
    rejected_moves: RejectedMoves,
    refused_actions: u64,
    homes_loaded: u64,
    effects_launched: u32,
    next_effect: Instant,
    /// Disconnect packets for clients that were dropped.
    goodbyes: Vec<(SocketAddr, Vec<u8>)>,
    dialect: PhantomData<D>,
}

impl<D: ClientDialect> Server<D> {
    pub fn new(
        mut config: EdgeConfig,
        socket: UdpSocket,
        link: SharedCoreLink,
        events: mpsc::UnboundedSender<EdgeEvent>,
        notifications: broadcast::Sender<SpaceNotification>,
    ) -> Self {
        config.presenter = config
            .presenter
            .for_galaxy(link.origin_galaxy_id())
            .with_files(config.shared_core.installed.clone());
        let declared = config.shared_core.asset_packs.iter();
        Self {
            presenters: ClientPresenters::new(
                config.presenter.clone(),
                declared.map(|pack| pack.as_str().into()),
                std::mem::take(&mut config.mods),
            ),
            scenes: Scenes {
                configured: config.scene.clone(),
                brought: BTreeMap::new(),
            },
            config,
            socket,
            link,
            events,
            notifications,
            clients: HashMap::new(),
            tickets: BTreeMap::new(),
            characters: BTreeMap::new(),
            visitors: BTreeMap::new(),
            objects: SceneObjects::default(),
            oids: OidAllocator::new(),
            bars: BTreeMap::new(),
            gauges: BTreeMap::new(),
            ship_ids: ShipIds::default(),
            last_hook: 0,
            triggers: Questions::default(),
            calls: Calls::default(),
            visitor_bytes: 0,
            visitors_created: 0,
            rejected_moves: RejectedMoves::default(),
            refused_actions: 0,
            homes_loaded: 0,
            effects_launched: 0,
            next_effect: Instant::now(),
            goodbyes: Vec::new(),
            dialect: PhantomData,
        }
    }

    pub async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        let mut tick = tokio::time::interval(TICK);
        let mut buffer = vec![0; 2048];
        loop {
            tokio::select! {
                received = self.socket.recv_from(&mut buffer) => match received {
                    Ok((len, from)) => self.datagram(from, &buffer[..len]).await,
                    // Some systems report a departed peer here. Its session will time out.
                    Err(error) => tracing::debug!(%error, "receiving from game clients failed"),
                },
                event = self.link.next_event() => self.link_event(event).await,
                command = commands.recv() => match command {
                    Some(Command::Shutdown { reply }) => {
                        self.shut_down().await;
                        let _ = reply.send(());
                        return;
                    }
                    Some(command) => self.command(command).await,
                    None => return self.shut_down().await,
                },
                _ = tick.tick() => self.tick(),
            }
            self.flush().await;
        }
    }

    async fn flush(&mut self) {
        self.link.flush_leaving().await;
        self.introduce_awaited();
        let now = Instant::now();
        for (addr, datagram) in std::mem::take(&mut self.goodbyes) {
            send(&self.socket, addr, &datagram).await;
        }
        for (addr, client) in &mut self.clients {
            for datagram in client.session.poll(now) {
                send(&self.socket, *addr, &datagram).await;
            }
        }
        let finished: Vec<SocketAddr> = self
            .clients
            .iter()
            .filter(|(_, client)| {
                client
                    .closing
                    .is_some_and(|deadline| client.session.is_flushed() || deadline <= now)
            })
            .map(|(addr, _)| *addr)
            .collect();
        for addr in finished {
            if let Some(mut client) = self.clients.remove(&addr) {
                for datagram in client.session.disconnect() {
                    send(&self.socket, addr, &datagram).await;
                }
            }
        }
    }

    async fn shut_down(&mut self) {
        for action in self.link.switch_off().await {
            self.return_home(action);
        }
        let deadline = Instant::now() + LINGER;
        for client in self.clients.values_mut() {
            client.closing.get_or_insert(deadline);
        }
        let mut buffer = vec![0; 2048];
        loop {
            self.flush().await;
            if self.clients.is_empty() {
                return;
            }
            let received = tokio::time::timeout(TICK, self.socket.recv_from(&mut buffer)).await;
            if let Ok(Ok((len, from))) = received {
                if let Some(client) = self.clients.get_mut(&from) {
                    client.session.receive(&buffer[..len], Instant::now());
                }
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        self.launch_effect(now);
        self.release_commands(now);
        self.triggers.expire(now, self.config.hook_timeout);
        let (idle_timeout, login_timeout, prepare_timeout) = (
            self.config.idle_timeout,
            self.config.login_timeout,
            self.config.prepare_timeout,
        );
        let gone: Vec<SocketAddr> = self
            .clients
            .iter()
            .filter(|(_, client)| {
                let logging_in = matches!(client.stage, Stage::Connected | Stage::LoggedIn { .. });
                // A session closes by itself if its client stops acknowledging packets.
                client.session.is_closed()
                    || client.session.silence(now) > idle_timeout
                    || logging_in && now.duration_since(client.connected_at) > login_timeout
            })
            .map(|(addr, _)| *addr)
            .collect();
        for addr in gone {
            self.drop_client(addr);
        }

        let timed_out_loading: Vec<String> = self
            .clients
            .values()
            .filter_map(|client| match &client.stage {
                Stage::Entering {
                    canonical_character_id,
                    entered_at,
                } if now.saturating_duration_since(*entered_at) >= prepare_timeout => {
                    Some(canonical_character_id.clone())
                }
                Stage::Visiting(visit)
                    if !visit.loaded
                        && now.saturating_duration_since(visit.entered_at) >= prepare_timeout =>
                {
                    Some(visit.canonical_character_id.clone())
                }
                _ => None,
            })
            .collect();
        for character in timed_out_loading {
            let reason = "the client did not finish loading in time".into();
            self.end_entry(&character, ExitReason::EntryRejected { reason });
        }

        let expired: Vec<String> = self
            .tickets
            .values()
            .filter(|ticket| ticket.expires_at <= now)
            .map(|ticket| ticket.canonical_character_id.clone())
            .collect();
        for character in expired {
            let reason = "the client did not connect in time".into();
            self.end_entry(&character, ExitReason::EntryRejected { reason });
        }
    }

    /// Plays the scene's next effect if it is due, and clears away an old one.
    fn launch_effect(&mut self, now: Instant) {
        let scene = &self.scenes.configured;
        if scene.effects.is_empty() || now < self.next_effect {
            return;
        }
        self.next_effect = now + scene.effect_interval;
        let number = self.effects_launched;
        self.effects_launched = number.wrapping_add(1);
        let oid = |number: u32| oid::prop(FIRST_EFFECT + number % EFFECT_IDS);
        let mut messages = vec![destroy(oid(number.wrapping_add(1)))];
        let effect = &scene.effects[number as usize % scene.effects.len()];
        scene.prop::<D>(&mut messages, oid(number), effect);
        for client in self.clients.values_mut() {
            let Stage::Visiting(visit) = &client.stage else {
                continue;
            };
            if visit.loaded && !self.scenes.brought.contains_key(&visit.space_id) {
                for message in &messages {
                    client.session.send(message);
                }
            }
        }
    }

    // Origin Galaxy commands

    async fn command(&mut self, command: Command) {
        // A caller that stopped waiting does not need the answer.
        match command {
            Command::Authorize {
                login_token,
                admission,
                reply,
            } => {
                let _ = reply.send(self.authorize(login_token, &admission).await);
            }
            Command::Leave {
                canonical_character_id,
                reply,
            } => {
                let left = self.end_entry(&canonical_character_id, ExitReason::LeaveSpace);
                let _ = reply.send(if left {
                    Ok(())
                } else {
                    Err(EdgeError::NotVisiting(canonical_character_id))
                });
            }
            Command::Moderate {
                moderator_character_id,
                action,
                target_visit_id,
                reason,
                reply,
            } => {
                let result = match self.link.visit_of(&moderator_character_id) {
                    Some(visit_id) => {
                        let command = ModerationCommand {
                            action: action.into(),
                            target_visit_id,
                            reason,
                        };
                        self.link.send(visit_id, command).await;
                        Ok(())
                    }
                    None => Err(EdgeError::NotVisiting(moderator_character_id)),
                };
                let _ = reply.send(result);
            }
            Command::PassOn {
                canonical_character_id,
                event,
                reply,
            } => {
                let result = match self.link.visit_of(&canonical_character_id) {
                    Some(visit_id) => {
                        self.link.send(visit_id, event).await;
                        Ok(())
                    }
                    None => Err(EdgeError::NotVisiting(canonical_character_id)),
                };
                let _ = reply.send(result);
            }
            Command::Trigger {
                canonical_character_id,
                name,
                data,
                waits,
                reply,
            } => {
                let sent = self.trigger(canonical_character_id, name, data, waits);
                let _ = reply.send(sent.await);
            }
            Command::Answer {
                call_id,
                answer,
                reply,
            } => {
                let _ = reply.send(self.answer(call_id, answer).await);
            }
            Command::State {
                canonical_character_id,
                reply,
            } => {
                let _ = reply.send(self.link.state(&canonical_character_id));
            }
            Command::Stats { reply } => {
                let _ = reply.send(EdgeStats {
                    sessions: self.clients.len(),
                    active_entries: self.link.active_count(),
                    visitors: self.visitors.len(),
                    visitor_ids: self.oids.len(),
                    visitor_bytes: self.visitor_bytes,
                    visitors_created: self.visitors_created,
                    rejected_moves: self.rejected_moves,
                    refused_actions: self.refused_actions,
                    homes_loaded: self.homes_loaded,
                });
            }
            Command::SwitchOff { reply } => {
                for action in self.link.switch_off().await {
                    self.return_home(action);
                }
                let _ = reply.send(());
            }
            Command::SwitchOn { reply } => {
                self.link.switch_on();
                let _ = reply.send(());
            }
            Command::Shutdown { .. } => unreachable!("handled by the main loop"),
        }
    }

    async fn authorize(
        &mut self,
        login_token: Vec<u8>,
        admission: &EntryAdmission,
    ) -> Result<EntryPlan, EdgeError> {
        if self.tickets.contains_key(&login_token) {
            return Err(EdgeError::TokenInUse);
        }
        if !self.config.spaces.contains(&admission.space_id) {
            return Err(EdgeError::UnknownSpace(admission.space_id.clone()));
        }
        let plan = self.link.begin_entry(admission, true).await?;
        self.characters.insert(
            admission.canonical_character_id.clone(),
            Character {
                home_oid: admission.home_oid,
                shell: admission.shell.clone(),
                home_looks: self.config.presenter.present(&admission.shell),
                support: admission.client.clone(),
                ship: admission.ship.clone(),
                client: None,
            },
        );
        self.tickets.insert(
            login_token,
            Ticket {
                canonical_character_id: admission.canonical_character_id.clone(),
                expires_at: Instant::now() + self.config.login_timeout,
            },
        );
        Ok(plan)
    }

    /// Ends a character's entry or visit. Returns whether it had one.
    fn end_entry(&mut self, canonical_character_id: &str, reason: ExitReason) -> bool {
        match self.link.end(canonical_character_id, reason) {
            Ok(action) => {
                self.return_home(action);
                true
            }
            Err(_) => false,
        }
    }

    /// Hands a character back: tells its client and its Origin Galaxy, and forgets the visit.
    fn return_home(&mut self, action: ReturnAction) {
        let id = &action.canonical_character_id;
        self.tickets
            .retain(|_, ticket| ticket.canonical_character_id != *id);
        let client = self.characters.remove(id).and_then(|character| {
            let client = self.clients.get_mut(&character.client?)?;
            Some((character, client))
        });
        if let Some((character, client)) = client {
            let mut loading = 0;
            if let Stage::Visiting(visit) = &client.stage {
                loading += u32::from(!visit.loaded);
                for &window in visit.windows.keys() {
                    let page_id = window as i32;
                    client
                        .session
                        .send(&SuiForceClosePage { page_id }.to_message());
                }
                for visit_id in &visit.shown {
                    if let Some(oids) = self.oids.get(*visit_id) {
                        client.session.send(&destroy(oids.creature()));
                        if visit.ships.contains_key(visit_id) {
                            client.session.send(&destroy(oids.ship()));
                        }
                    }
                }
                let objects = self.objects.seen_by(visit.visit_id, &visit.space_id);
                for object in objects.filter(|object| object.looks.is_some()) {
                    client.session.send(&destroy(object.oid));
                }
            }
            match &action.restore_checkpoint {
                Some(checkpoint) => {
                    for message in self.scenes.configured.return_home::<D>(
                        character.home_oid,
                        self.oids.reserve(),
                        &character.home_looks,
                        checkpoint,
                        unix_time(),
                    ) {
                        client.session.send(&message);
                    }
                    if let Some(message) = farewell(&action.reason) {
                        client.session.send(&system_message(&message));
                    }
                    client.stage = Stage::Home {
                        loading: loading + 1,
                    };
                }
                None => {
                    let message = farewell(&action.reason).unwrap_or_default();
                    refuse(client, &message);
                }
            }
        }

        if let Some(visit_id) = action.visit_id {
            self.calls.forget_visit(visit_id);
            self.triggers.forget_visit(visit_id);
            self.visitor_left(visit_id);
            self.forget_empty_spaces();
        }
        let _ = self.events.send(EdgeEvent::Returned(action));
    }

    // Game clients

    async fn datagram(&mut self, from: SocketAddr, bytes: &[u8]) {
        if bytes.starts_with(&[0, soe_op::CONNECT]) {
            return self.connect(from, bytes).await;
        }
        let Some(client) = self.clients.get_mut(&from) else {
            return;
        };
        for message in client.session.receive(bytes, Instant::now()) {
            tracing::debug!(%from, cmd_crc = format_args!("0x{:08X}", message.cmd_crc), len = message.body.len(), "rx game message");
            if let Err(error) = self.client_message(from, &message).await {
                tracing::warn!(%from, cmd_crc = format_args!("0x{:08X}", message.cmd_crc), %error, "ignoring game message");
            }
        }
        if self
            .clients
            .get(&from)
            .is_some_and(|c| c.session.is_closed())
        {
            self.drop_client(from);
        }
    }

    async fn connect(&mut self, from: SocketAddr, bytes: &[u8]) {
        let Ok(SoePacket::Connect {
            protocol_version: SOE_PROTOCOL_VERSION,
            conn_id,
            max_packet_size: max_packet_size @ MIN_PACKET_SIZE..,
        }) = SoePacket::decode_inner(bytes)
        else {
            return;
        };
        // A client repeats its request until the confirmation arrives.
        let repeated = self
            .clients
            .get(&from)
            .is_some_and(|client| client.session.codec().conn_id == conn_id);
        if !repeated {
            // The client started over, so the old session needs no goodbye.
            self.forget_client(from);
            if self.clients.len() >= self.config.max_sessions {
                tracing::warn!(%from, "refusing a game client, the adapter is full");
                return;
            }
            let mut codec = SoeSessionCodec::new(conn_id, random_seed());
            codec.max_packet_size = max_packet_size.min(DEFAULT_MAX_PACKET_SIZE);
            tracing::info!(%from, conn_id, crc_seed = format_args!("0x{:08X}", codec.crc_seed), max_packet = codec.max_packet_size, "SOE UDP client connected");
            let now = Instant::now();
            self.clients.insert(
                from,
                Client {
                    session: Outbox::new(codec, now),
                    connected_at: now,
                    stage: Stage::Connected,
                    closing: None,
                },
            );
        }
        let codec = self.clients[&from].session.codec();
        let confirm = SoePacket::Confirm {
            conn_id,
            crc_seed: codec.crc_seed,
            crc_bytes: codec.crc_bytes,
            encrypt_method: codec.encrypt_method,
            max_packet_size: codec.max_packet_size,
        };
        if let Ok(datagram) = codec.encode_datagram(&confirm) {
            send(&self.socket, from, &datagram).await;
        }
    }

    /// Disconnects a client and ends its visit.
    fn drop_client(&mut self, addr: SocketAddr) {
        if let Some(client) = self.clients.get_mut(&addr) {
            if client.session.close_reason() != Some(CloseReason::Peer) {
                let goodbye = client.session.disconnect();
                self.goodbyes
                    .extend(goodbye.into_iter().map(|datagram| (addr, datagram)));
            }
        }
        self.forget_client(addr);
    }

    /// Forgets a client that is gone and ends its visit.
    fn forget_client(&mut self, addr: SocketAddr) {
        let character = match self.clients.remove(&addr).map(|client| client.stage) {
            Some(Stage::Entering {
                canonical_character_id,
                ..
            }) => canonical_character_id,
            Some(Stage::Visiting(visit)) => visit.canonical_character_id,
            _ => return,
        };
        self.end_entry(&character, ExitReason::LeaveSpace);
    }

    async fn client_message(
        &mut self,
        from: SocketAddr,
        message: &GameMessage,
    ) -> Result<(), WireError> {
        let Some(client) = self.clients.get_mut(&from) else {
            return Ok(());
        };
        match &mut client.stage {
            _ if client.closing.is_some() => {}
            Stage::Connected if message.cmd_crc == ClientIdMsg::CRC => {
                let login = ClientIdMsg::from_message(message)?;
                tracing::info!(%from, version = %login.version, token_len = login.token.len(), "rx ClientIdMsg");
                if let Err(error) = expect_network_version(D::NETWORK_VERSION_ID, &login.version) {
                    tracing::warn!(%from, %error, "rejecting client version");
                    refuse(client, &error.to_string());
                } else if !self.tickets.contains_key(&login.token) {
                    tracing::warn!(%from, "rejecting unknown login token");
                    refuse(client, "This login is not valid for a Shared Space.");
                } else {
                    let permissions = D::encode_permissions(&ClientPermissions::VISITOR);
                    client.session.send(&permissions);
                    client.stage = Stage::LoggedIn {
                        login_token: login.token,
                    };
                }
            }
            Stage::LoggedIn { login_token } if message.cmd_crc == SelectCharacter::CRC => {
                let selected = SelectCharacter::from_message(message)?.character_oid;
                tracing::info!(%from, character_oid = selected, "rx SelectCharacter");
                let character = self
                    .tickets
                    .get(login_token)
                    .map(|ticket| ticket.canonical_character_id.clone())
                    .filter(|id| {
                        let character = self.characters.get(id);
                        character.is_some_and(|character| character.home_oid == selected)
                    });
                let Some(character) = character else {
                    refuse(client, "This character may not enter a Shared Space now.");
                    return Ok(());
                };
                self.tickets.remove(login_token);
                client.stage = Stage::Entering {
                    canonical_character_id: character.clone(),
                    entered_at: Instant::now(),
                };
                if let Some(character) = self.characters.get_mut(&character) {
                    character.client = Some(from);
                }
                if let Err(error) = self.link.request_entry(&character).await {
                    let reason = error.to_string();
                    self.end_entry(&character, ExitReason::EntryRejected { reason });
                }
            }
            Stage::Visiting(_) => self.visitor_message(from, message).await?,
            Stage::Home { loading } if message.cmd_crc == CmdSceneReady::CRC => {
                CmdSceneReady::from_message(message)?;
                client.session.send(&SceneLayout::ready());
                if *loading > 0 {
                    *loading -= 1;
                    if *loading == 0 {
                        self.homes_loaded += 1;
                    }
                }
            }
            Stage::Entering { .. } | Stage::Home { .. }
                if message.cmd_crc == LogoutMessage::CRC =>
            {
                self.drop_client(from);
            }
            _ => {}
        }
        Ok(())
    }

    /// Translates what a visitor does in the Shared Space.
    async fn visitor_message(
        &mut self,
        from: SocketAddr,
        message: &GameMessage,
    ) -> Result<(), WireError> {
        let Some(Client {
            stage: Stage::Visiting(visit),
            session,
            ..
        }) = self.clients.get_mut(&from)
        else {
            return Ok(());
        };
        match message.cmd_crc {
            CmdSceneReady::CRC => {
                CmdSceneReady::from_message(message)?;
                tracing::info!(%from, visit_id = visit.visit_id, "rx CmdSceneReady");
                session.send(&SceneLayout::ready());
                if !std::mem::replace(&mut visit.loaded, true) {
                    let visit_id = visit.visit_id;
                    let character = visit.canonical_character_id.clone();
                    // What its client has was claimed as it asked to enter, and it gets nothing here.
                    if let Err(error) = self.link.visit_ready(visit_id, Vec::new()).await {
                        let reason = error.to_string();
                        self.end_entry(&character, ExitReason::EntryRejected { reason });
                    }
                }
            }
            LogoutMessage::CRC => {
                tracing::info!(%from, "rx LogoutMessage");
                self.drop_client(from);
            }
            // The Shared Core accepts nothing from a visitor whose client is still loading, but its
            // ship may have been put somewhere already.
            _ if !visit.loaded && message.cmd_crc != ObjControllerMessage::CRC => {}
            ObjControllerMessage::CRC => {
                let Ok(message) = ObjControllerMessage::from_message(message) else {
                    self.refused_actions += 1;
                    return Ok(());
                };
                if let (Some(helm), ControllerData::TeleportAck { sequence }) =
                    (&mut visit.helm, &message.data)
                {
                    if message.oid == helm.oid && helm.teleport == Some(*sequence) {
                        helm.teleport = None;
                    }
                }
                if message.oid != visit.creature || !visit.loaded {
                    return Ok(());
                }
                match message.data {
                    ControllerData::Transform(moved) => {
                        // Whoever flies sits still in the ship.
                        if visit.teleport.is_none() && visit.helm.is_none() {
                            let target = move_target(self.scenes.of(&visit.space_id), &moved);
                            if let Some(intent) = visit.moves.moved(target, moved.speed) {
                                self.link.send(visit.visit_id, intent).await;
                            }
                        }
                    }
                    ControllerData::TeleportAck { sequence } => {
                        if visit.teleport == Some(sequence) {
                            visit.teleport = None;
                        }
                    }
                    ControllerData::CommandQueueEnqueue(queued) => {
                        if queued.sequence_id != 0 {
                            let done = CommandQueueRemove {
                                sequence_id: queued.sequence_id,
                                ..Default::default()
                            };
                            let done = ControllerData::CommandQueueRemove(done);
                            session.send(&controller(visit.creature, done));
                        }
                        self.queued_command(from, &queued).await;
                    }
                    ControllerData::SpatialChatSend(chat) => self.speak(from, &chat.text.0).await,
                    ControllerData::SocialSend(social) => {
                        self.gesture(from, social.target, social.social_type).await;
                    }
                    ControllerData::SetPosture { posture, .. } => {
                        if let Some(posture) = posture_from_wire(posture) {
                            self.take_posture(from, posture).await;
                        }
                    }
                    ControllerData::ObjectMenuRequest(menu) => {
                        let object = self
                            .objects
                            .at(visit.visit_id, &visit.space_id, menu.target);
                        if let Some(object) = object {
                            let answer = object_menu(menu, &object.entity);
                            session.send(&controller(visit.creature, answer));
                        } else {
                            self.refused_actions += 1;
                        }
                    }
                    ControllerData::ObjectMenuResponse(_)
                    | ControllerData::Animate(_)
                    | ControllerData::SpatialChatReceive(_)
                    | ControllerData::SocialReceive(_)
                    | ControllerData::CommandQueueRemove(_)
                    | ControllerData::Other { .. } => self.refused_actions += 1,
                }
            }
            ShipUpdateTransformMessage::CRC => {
                let moved = ShipUpdateTransformMessage::from_message(message)?;
                self.flown(from, &moved).await;
            }
            CreateProjectileMessage::CRC => {
                let shot = CreateProjectileMessage::from_message(message)?;
                self.fired(from, &shot).await;
            }
            SuiEventNotification::CRC => {
                let event = SuiEventNotification::from_message(message)?;
                if let Some(&kind) = visit.windows.get(&(event.page_id as u32)) {
                    self.link
                        .send(visit.visit_id, page_answer(kind, &event))
                        .await;
                }
            }
            ObjectMenuSelectMessage::CRC => {
                let Ok(chosen) = ObjectMenuSelectMessage::from_message(message) else {
                    self.refused_actions += 1;
                    return Ok(());
                };
                let object = self
                    .objects
                    .at(visit.visit_id, &visit.space_id, chosen.target);
                let usable = object.filter(|object| object.is_usable());
                if let Some(object) = usable.filter(|_| chosen.item_type == ObjectMenuItem::USE) {
                    let used = SceneFrame::Used(SceneEntityUsed {
                        entity_id: object.entity.entity_id,
                    });
                    self.link.send(visit.visit_id, used).await;
                } else {
                    self.refused_actions += 1;
                }
            }
            // Only what is listed above leaves this adapter. Everything else a game client can ask
            // of its server ends here, whether or not this adapter has heard of it.
            other => {
                self.refused_actions += 1;
                tracing::debug!(%from, cmd_crc = format_args!("0x{:08X}", other), len = message.body.len(), "ignoring unhandled visitor game message");
            }
        }
        Ok(())
    }

    async fn queued_command(&mut self, from: SocketAddr, queued: &CommandQueueEnqueue) {
        let params = &queued.params.0;
        match queued.command {
            command::SPATIAL_CHAT => {
                if let Some(text) = command::spatial_chat_text(params) {
                    self.speak(from, text).await;
                }
            }
            command::SOCIAL => {
                if let Some((target, number)) = command::social_target_and_type(params) {
                    self.gesture(from, target, number).await;
                }
            }
            other => match posture_for_command(other) {
                Some(posture) => self.take_posture(from, posture).await,
                None => match self.known_command(other) {
                    Some(known) => self.intercept(from, known, queued).await,
                    None => self.refused_actions += 1,
                },
            },
        }
    }

    /// The command of the galaxy with this hash, if its doubles can run commands.
    fn known_command(&self, crc: u32) -> Option<EdgeCommand> {
        let mut commands = self.config.commands.iter();
        let known = commands.find(|known| swg_crc32(known.name.as_bytes()) == crc)?;
        let mut supports = self.config.shared_core.supports.iter();
        let has_hooks = supports.any(|id| id == SYS_DOUBLE_HOOKS_V1);
        has_hooks.then(|| known.clone())
    }

    /// The visiting client at `addr`.
    fn visiting(&mut self, addr: SocketAddr) -> Option<(&mut Visit, &mut Outbox)> {
        match self.clients.get_mut(&addr) {
            Some(Client {
                stage: Stage::Visiting(visit),
                session,
                ..
            }) => Some((visit, session)),
            _ => None,
        }
    }

    // The Shared Core tells others what a visitor did, but not the visitor. A client waits for the
    // server before it shows its own speech, emotes and postures, so the adapter confirms them.

    async fn speak(&mut self, from: SocketAddr, text: &str) {
        let Some((visit, _)) = self.visiting(from) else {
            return;
        };
        let visit_id = visit.visit_id;
        if text.trim().eq_ignore_ascii_case(LEAVE_COMMAND) {
            let character = visit.canonical_character_id.clone();
            self.end_entry(&character, ExitReason::LeaveSpace);
            return;
        }
        // Commands for the Shared Core are answered with a window instead of being said aloud.
        if !text.starts_with('/') {
            self.deliver_chat(visit_id, text, &[visit_id]);
        }
        let chat = SpatialChat {
            text: text.into(),
            ..Default::default()
        };
        self.link.send(visit_id, chat).await;
    }

    async fn gesture(&mut self, from: SocketAddr, target: u64, number: u32) {
        let target = self.oids.visit_of(target);
        let (Some((visit, _)), Some(emote)) = (self.visiting(from), emote_name(D::EMOTES, number))
        else {
            return;
        };
        let visit_id = visit.visit_id;
        // A client can name anyone, but someone in another space is nobody here.
        let is_here = |target: &u64| *target == visit_id || visit.shown.contains(target);
        let target_visit_id = target.filter(is_here).unwrap_or_default();
        self.deliver_emote(visit_id, emote, target_visit_id, &[visit_id]);
        let action = EmoteAction {
            emote: emote.into(),
            target_visit_id,
            ..Default::default()
        };
        self.link.send(visit_id, action).await;
    }

    async fn take_posture(&mut self, from: SocketAddr, posture: Posture) {
        let Some((visit, session)) = self.visiting(from) else {
            return;
        };
        let visit_id = visit.visit_id;
        for message in posture_messages(visit.creature, posture.into()) {
            session.send(&message);
        }
        let change = PostureChange {
            posture: posture.into(),
            ..Default::default()
        };
        self.link.send(visit_id, change).await;
    }

    // Shared Core

    async fn link_event(&mut self, event: LinkEvent) {
        match event {
            LinkEvent::Entered(entered) => self.entered(entered),
            LinkEvent::Returned(action) => self.return_home(action),
            LinkEvent::CoreLost(actions) => {
                for action in actions {
                    self.return_home(action);
                }
            }
            LinkEvent::Frame {
                visit_id,
                payload: Payload::MoveCorrection(correction),
            } => self.correct(visit_id, &correction).await,
            LinkEvent::Frame {
                visit_id,
                payload: Payload::MoveAck(ack),
            } => self.move_acked(visit_id, ack.seq).await,
            LinkEvent::Frame { visit_id, payload } => self.frame(visit_id, payload),
            LinkEvent::FenceReturned(fence) => self.resume_moves(fence).await,
        }
    }

    fn entered(&mut self, entered: EnteredVisit) {
        let id = entered.canonical_character_id.clone();
        let packs = &entered.asset_packs;
        let optional = entered.optional_packs.iter();
        let optional = optional.map(|descriptor| descriptor.pack_id.as_str().into());
        let scene = entered.scene_descriptor.as_ref();
        let announced = scene.map_or(&[][..], |scene| &scene.stream_manifests);
        // The same that the Shared Core was told.
        let support = self
            .characters
            .get(&id)
            .and_then(|character| character.support.as_ref())
            .unwrap_or(self.link.default_client())
            .clone();
        let admitted = self
            .presenters
            .admit(packs, announced, &optional.collect(), Some(&support));
        let presenter = match admitted {
            Ok(presenter) => presenter,
            Err(error) => {
                let reason = error.to_string();
                self.end_entry(&id, ExitReason::EntryRejected { reason });
                return;
            }
        };
        let space_id = &entered.space_id;
        let scene = entered.scene_descriptor.clone().unwrap_or_default();
        if !self.characters.contains_key(&id) {
            self.end_entry(&id, ExitReason::LeaveSpace);
            return;
        }
        let brought = self
            .scenes
            .configured
            .for_scene(&scene, &presenter, &support);
        match brought {
            Ok(Some(scene)) => {
                self.scenes.brought.insert(space_id.clone(), scene);
            }
            Ok(None) => {
                self.scenes.brought.remove(space_id);
            }
            Err(reason) => {
                self.end_entry(&id, ExitReason::EntryRejected { reason });
                return;
            }
        }
        let scene = self.scenes.of(space_id);
        let changes = self.objects.enter(
            entered.visit_id,
            space_id,
            entered.shows_objects,
            &entered.entities,
            |entity| looks_of(&presenter, scene, entity),
        );
        for change in changes {
            match change {
                SceneChange::Gone(object) => self.tell_gone(space_id, &object),
                SceneChange::Moved(id) => {
                    let object = self.objects.get(space_id, id);
                    if let Some(object) = object.filter(|object| object.looks.is_some()) {
                        let mut news = Vec::new();
                        if self.scenes.of(space_id).is_space() {
                            // It can be turned in any way.
                            news.push(destroy(object.oid));
                            news.extend(self.created(space_id, id));
                        } else {
                            let place = object.place();
                            let scene = self.scenes.of(space_id);
                            news.push(scene.moved::<D>(object.oid, &place, 0.0, object.moves));
                        }
                        self.tell_of(space_id, id, &news);
                    }
                }
                SceneChange::Shown(id) => {
                    let news = self.created(space_id, id);
                    self.tell_of(space_id, id, &news);
                }
            }
        }

        let oids = self.oids.assign_character(entered.visit_id, &id);
        let helm = match self.helm(&entered, &presenter, oids) {
            Ok(helm) => helm,
            Err(reason) => {
                self.end_entry(&id, ExitReason::EntryRejected { reason });
                return;
            }
        };
        let ship = helm
            .as_ref()
            .and_then(|helm| self.own_ship(helm, &entered.transform));
        if helm.is_some() && ship.is_none() {
            let reason = "there are too many ships for the game client to fly another".into();
            self.end_entry(&id, ExitReason::EntryRejected { reason });
            return;
        }
        let objects = self.objects.seen_by(entered.visit_id, space_id);
        let objects: Vec<u64> = objects.map(|object| object.entity.entity_id).collect();
        let mut around = Vec::new();
        for object in objects {
            around.extend(self.created(space_id, object));
        }

        let place = self.characters.get(&id).and_then(|character| {
            let client = self.clients.get_mut(&character.client?)?;
            Some((character, client))
        });
        let Some((character, client)) = place else {
            self.end_entry(&id, ExitReason::LeaveSpace);
            return;
        };

        let looks = presenter.present(&character.shell);
        let scene = self.scenes.of(space_id);
        let transform = &entered.transform;
        let scene = scene.enter::<D>(oids, &looks, transform, ship.as_ref(), unix_time());
        for message in scene.iter().chain(&around) {
            client.session.send(message);
        }
        client.stage = Stage::Visiting(Visit {
            canonical_character_id: id.clone(),
            visit_id: entered.visit_id,
            space_id: entered.space_id.clone(),
            presenter,
            creature: oids.creature(),
            entered_at: Instant::now(),
            loaded: false,
            moves: MoveTracker::new(),
            teleport: None,
            teleports: 0,
            windows: BTreeMap::new(),
            shown: BTreeSet::new(),
            awaited: BTreeMap::new(),
            takes_commands: entered.takes_commands,
            rules: Vec::new(),
            waiting: BTreeMap::new(),
            bar_changes: BTreeMap::new(),
            helm,
            ships: BTreeMap::new(),
        });
        if let Some(text) = entered.standing.explained() {
            client.session.send(&system_message(&text));
        }
        let addr = character.client;
        self.visitors.insert(
            entered.visit_id,
            KnownVisitor {
                space_id: entered.space_id.clone(),
                shell: character.shell.clone(),
                transform: entered.transform,
                moves: 0,
                flight: None,
            },
        );
        for visitor in entered.visitors {
            self.meet(&entered.space_id, &visitor);
            self.show(&visitor, |client| Some(client) == addr);
        }
        let _ = self.events.send(EdgeEvent::VisitStarted {
            canonical_character_id: id,
            visit_id: entered.visit_id,
            standing: entered.standing,
        });
    }

    /// Records a visitor the Shared Core described.
    fn meet(&mut self, space_id: &str, visitor: &Visitor) {
        let transform = visitor.transform.unwrap_or_default();
        let known = self
            .visitors
            .entry(visitor.visit_id)
            .or_insert_with(|| KnownVisitor {
                space_id: space_id.into(),
                shell: visitor.character_shell.clone().unwrap_or_default(),
                transform,
                moves: 0,
                flight: None,
            });
        known.transform = transform;
    }

    /// Lets the chosen clients in the Shared Space of a visitor that do not have it yet hear of it as
    /// soon as they have room.
    fn show(&mut self, visitor: &Visitor, chosen: impl Fn(SocketAddr) -> bool) {
        let Some(known) = self.visitors.get(&visitor.visit_id) else {
            return;
        };
        match &visitor.character_shell {
            Some(shell) => {
                let character = &shell.canonical_character_id;
                self.oids.assign_character(visitor.visit_id, character)
            }
            None => self.oids.assign(visitor.visit_id),
        };
        for (addr, client) in &mut self.clients {
            let Stage::Visiting(visit) = &mut client.stage else {
                continue;
            };
            if visit.space_id == known.space_id
                && visit.visit_id != visitor.visit_id
                && chosen(*addr)
                && !visit.shown.contains(&visitor.visit_id)
            {
                visit.awaited.insert(visitor.visit_id, visitor.posture);
            }
        }
    }

    /// Tells each client of as many visitors as it has room for.
    fn introduce_awaited(&mut self) {
        let addrs: Vec<SocketAddr> = self.clients.keys().copied().collect();
        for addr in addrs {
            while let Some((visit, session)) = self.visiting(addr) {
                let Some((&next, _)) = visit.awaited.first_key_value() else {
                    break;
                };
                if !session.has_room() {
                    break;
                }
                self.introduce(addr, next);
            }
        }
    }

    /// Creates a visitor on a client that has yet to be told of it, as the visitor is now. Whatever
    /// is about the visitor has to come after this.
    fn introduce(&mut self, addr: SocketAddr, visit_id: u64) {
        let Some((visit, _)) = self.visiting(addr) else {
            return;
        };
        let Some(posture) = visit.awaited.remove(&visit_id) else {
            return;
        };
        let presenter = visit.presenter.clone();
        let ship = self.ship_of(addr, visit_id);
        let (Some(known), Some(oids)) = (self.visitors.get(&visit_id), self.oids.get(visit_id))
        else {
            return;
        };
        let looks = presenter.present(&known.shell);
        for dropped in &looks.dropped {
            tracing::info!(
                visit_id,
                template = %dropped.template_path,
                "leaving out a wearable that the space does not admit or a client lacks"
            );
        }
        let scene = self.scenes.of(&known.space_id);
        let messages = scene.appear::<D>(oids, &looks, &known.transform, ship.as_ref(), posture);
        let Some((visit, session)) = self.visiting(addr) else {
            return;
        };
        visit.shown.insert(visit_id);
        if let Some(ship) = &ship {
            visit.ships.insert(visit_id, ship.weapons());
        }
        for message in &messages {
            session.send(message);
        }
        let bytes = messages.iter().map(|message| message.encode().len() as u64);
        self.visitor_bytes += bytes.sum::<u64>();
        self.visitors_created += 1;
        if let Some(bars) = self.bars.get(&visit_id).cloned() {
            self.send_bars(addr, visit_id, &bars);
        }
    }

    fn frame(&mut self, visit_id: u64, payload: Payload) {
        match payload {
            Payload::VisitorJoined(joined) => {
                if let Some(visitor) = joined.visitor {
                    self.meet(&joined.space_id, &visitor);
                    self.show(&visitor, |_| true);
                }
            }
            Payload::VisitorLeft(_) => self.visitor_left(visit_id),
            Payload::VisitorTransform(moved) => {
                let Some(transform) = moved.transform else {
                    return;
                };
                let (Some(known), Some(oids)) =
                    (self.visitors.get_mut(&visit_id), self.oids.get(visit_id))
                else {
                    return;
                };
                known.moves = known.moves.wrapping_add(1);
                known.transform = transform;
                let scene = self.scenes.of(&known.space_id);
                let creature = oids.creature();
                let message = scene.moved::<D>(creature, &transform, moved.speed, known.moves);
                // Who flies too hears of the ship instead.
                let aboard: BTreeSet<u64> = self
                    .clients
                    .values()
                    .filter_map(|client| match &client.stage {
                        Stage::Visiting(visit) if visit.ships.contains_key(&visit_id) => {
                            Some(visit.visit_id)
                        }
                        _ => None,
                    })
                    .collect();
                self.tell_watchers(visit_id, &[message], |watcher| !aboard.contains(&watcher));
            }
            Payload::PostureChange(change) => {
                if let Some(oids) = self.oids.get(visit_id) {
                    let messages = posture_messages(oids.creature(), change.posture);
                    // Fail closed: deliver posture updates only to explicitly listed recipients.
                    let in_range = &change.recipient_visit_ids;
                    // A visitor hears of its own posture only if that is not what it asked for.
                    if in_range.contains(&visit_id) {
                        self.tell_client(visit_id, &messages);
                    }
                    self.tell_watchers(visit_id, &messages, |visit_id| {
                        in_range.contains(&visit_id)
                    });
                    for client in self.clients.values_mut() {
                        let Stage::Visiting(visit) = &mut client.stage else {
                            continue;
                        };
                        let awaited = visit.awaited.get_mut(&visit_id);
                        let in_range = in_range.contains(&visit.visit_id);
                        if let Some(posture) = awaited.filter(|_| in_range) {
                            *posture = change.posture;
                        }
                    }
                }
            }
            Payload::SpatialChat(chat) => {
                self.deliver_chat(visit_id, &chat.text, &chat.recipient_visit_ids);
            }
            Payload::EmoteAction(action) => self.deliver_emote(
                visit_id,
                &action.emote,
                action.target_visit_id,
                &action.recipient_visit_ids,
            ),
            Payload::SuiOpen(open) => {
                let addr = self.client_of(visit_id);
                if let Some((visit, session)) = addr.and_then(|addr| self.visiting(addr)) {
                    let kind = SuiKind::try_from(open.kind).unwrap_or(SuiKind::MessageBox);
                    visit.windows.insert(open.sui_id, kind);
                    session.send(&open_page(&open).to_message());
                }
            }
            Payload::SuiClose(close) => {
                let addr = self.client_of(visit_id);
                if let Some((visit, session)) = addr.and_then(|addr| self.visiting(addr)) {
                    visit.windows.remove(&close.sui_id);
                    let page_id = close.sui_id as i32;
                    session.send(&SuiForceClosePage { page_id }.to_message());
                }
            }
            Payload::ErrorResponse(error) => {
                tracing::debug!(visit_id, message = %error.message, "refused by Shared Core");
                self.question_refused(visit_id, error.request_seq);
                self.ship_untold(visit_id);
                if let Some(character) = self.link.character_of(visit_id) {
                    let _ = self.events.send(EdgeEvent::Refused {
                        canonical_character_id: character.into(),
                        error,
                    });
                }
            }
            Payload::SpaceNotification(notification) => {
                // An error means that nobody listens.
                let _ = self.notifications.send(notification);
            }
            Payload::ModuleFrame(frame) => self.module_frame(visit_id, &frame),
            // The link consumes the rest.
            _ => tracing::debug!(visit_id, "ignoring frame from Shared Core"),
        }
    }

    fn module_frame(&mut self, visit_id: u64, frame: &ModuleFrame) {
        if let Some(Ok(frame)) = HookFrame::decode(frame) {
            self.hook_frame(visit_id, frame);
        } else if let Some(Ok(frame)) = DisplayFrame::decode(frame) {
            self.display_frame(&frame);
        } else if let Some(Ok(frame)) = FlightFrame::decode(frame) {
            self.flight_frame(visit_id, frame);
        } else {
            self.scene_frame(frame);
        }
    }

    /// Shows what a Shared Space does by itself to the visitors it is for.
    fn scene_frame(&mut self, frame: &ModuleFrame) {
        let Some(Ok(frame)) = SceneFrame::decode(frame) else {
            tracing::debug!(module = %frame.module_id, "ignoring a module frame");
            return;
        };
        let mut space_id = None;
        let mut recipients = Vec::new();
        for &id in frame.recipients() {
            let live_space = self
                .clients
                .values()
                .find_map(|client| match &client.stage {
                    Stage::Visiting(visit) if visit.visit_id == id => Some(visit.space_id.as_str()),
                    _ => None,
                });
            if let Some(space) = live_space {
                if space_id.is_none() {
                    space_id = Some(space.to_owned());
                }
                recipients.push(id);
            }
        }
        // Only live local visits belong in the object cache or hear scene news.
        let Some(space_id) = space_id else {
            return;
        };
        match frame {
            SceneFrame::Shown(shown) => {
                if let Some(entity) = shown.entity {
                    self.show_object(&space_id, &recipients, &entity);
                }
            }
            SceneFrame::Moved(moved) => self.object_moved(&space_id, &moved),
            SceneFrame::Removed(removed) => {
                if let Some(object) = self.objects.remove(&space_id, removed.entity_id) {
                    self.tell_gone(&space_id, &object);
                }
            }
            SceneFrame::Performance(performance) => self.perform(&space_id, &performance),
            SceneFrame::Notice(notice) => {
                self.tell_clients(&recipients, &[system_message(&notice.text)]);
            }
            // Only an Origin Adapter says this.
            SceneFrame::Used(_) => {}
        }
    }

    /// The visits in a space whose clients are here and shown an object.
    fn onlookers_of(&self, space_id: &str, object: &SceneObject) -> Vec<u64> {
        let visits = self
            .clients
            .values()
            .filter_map(|client| match &client.stage {
                Stage::Visiting(visit) if visit.space_id == space_id => Some(visit.visit_id),
                _ => None,
            });
        let visits = visits.filter(|visit_id| self.objects.sees(*visit_id, object));
        visits.collect()
    }

    /// Tells everyone who is shown an object of it.
    fn tell_of(&mut self, space_id: &str, entity_id: u64, messages: &[GameMessage]) {
        let object = self.objects.get(space_id, entity_id);
        let onlookers = object.map(|object| self.onlookers_of(space_id, object));
        self.tell_clients(&onlookers.unwrap_or_default(), messages);
    }

    /// Forgets an object that is gone, and tells everyone who was shown it. The Shared Core says so to one
    /// kind of client after the other, and the first time counts for all.
    fn tell_gone(&mut self, space_id: &str, object: &SceneObject) {
        let onlookers = self.onlookers_of(space_id, object);
        let farewell = self.forget_object(object);
        self.tell_clients(&onlookers, farewell.as_slice());
    }

    /// Records an object as the Shared Core shows it to `recipients`, and tells the clients that see
    /// anything of the change.
    fn show_object(&mut self, space_id: &str, recipients: &[u64], entity: &SceneEntity) {
        let presenter = self
            .clients
            .values()
            .find_map(|client| match &client.stage {
                Stage::Visiting(visit) if visit.space_id == space_id => Some(&visit.presenter),
                _ => None,
            });
        let scene = self.scenes.of(space_id);
        let looks = |entity: &SceneEntity| {
            let looks = presenter.and_then(|presenter| looks_of(presenter, scene, entity));
            if looks.is_none() {
                tracing::info!(
                    template = %entity.template_path,
                    "leaving out an object the space does not admit or the local clients lack"
                );
            }
            looks
        };
        let entity_id = entity.entity_id;
        match self.objects.show(space_id, recipients, entity, looks) {
            Showing::New(replaced) => {
                if let Some(old) = replaced {
                    self.tell_gone(space_id, &old);
                }
                let messages = self.created(space_id, entity_id);
                self.tell_of(space_id, entity_id, &messages);
            }
            Showing::Known(changed) => {
                let Some(object) = self.objects.get(space_id, entity_id) else {
                    return;
                };
                let oid = object.oid;
                let is_staged = object.looks.is_some();
                let (new, gone): (Vec<u64>, Vec<u64>) = changed
                    .into_iter()
                    .partition(|visit_id| self.objects.sees(*visit_id, object));
                if is_staged {
                    self.tell_clients(&gone, &[destroy(oid)]);
                }
                if !new.is_empty() {
                    let messages = self.created(space_id, entity_id);
                    self.tell_clients(&new, &messages);
                }
            }
        }
    }

    /// Frees what is kept by the local id of an object that is gone, and returns what tells clients so
    /// if they have it.
    fn forget_object(&mut self, object: &SceneObject) -> Option<GameMessage> {
        self.gauges.remove(&object.oid);
        self.ship_ids.release(object.oid);
        object.looks.is_some().then(|| destroy(object.oid))
    }

    fn perform(&mut self, space_id: &str, performance: &ScenePerformance) {
        let object = self.objects.get(space_id, performance.entity_id);
        let actor = self.oids.get(performance.visit_id);
        let place = object
            .map(|object| object.place())
            .or(performance.transform);
        let name = object.map(|object| plain_name(&object.entity.name));
        let name = name.unwrap_or_default();
        let shown = object.filter(|object| object.looks.is_some());
        let shown = shown.map(|object| (object.oid, self.onlookers_of(space_id, object)));
        for &recipient in &performance.recipient_visit_ids {
            let Some(addr) = self.client_of(recipient) else {
                continue;
            };
            self.introduce(addr, performance.visit_id);
            let Some(Client {
                stage: Stage::Visiting(visit),
                session,
                ..
            }) = self.clients.get_mut(&addr)
            else {
                continue;
            };
            let visible =
                recipient == performance.visit_id || visit.shown.contains(&performance.visit_id);
            let flies = visit.helm.is_some() && recipient == performance.visit_id
                || visit.ships.contains_key(&performance.visit_id);
            let actor = actor.filter(|_| visible).map(|oids| match flies {
                true => oids.ship(),
                false => oids.creature(),
            });
            let shown = shown.as_ref().filter(|(_, to)| to.contains(&recipient));
            let performer = shown.map(|(oid, _)| *oid).or(actor);
            let scene = self.scenes.of(space_id);
            for message in scene.perform(performance, performer, place.as_ref()) {
                session.send(&message);
            }
            let speech = &performance.speech;
            if speech.is_empty() {
                continue;
            }
            // A client shows no speech of an object that it does not have.
            session.send(&match performer {
                Some(source) => {
                    let chat = SpatialChatMessage {
                        source,
                        text: speech.as_str().into(),
                        volume: CHAT_VOLUME,
                        source_name: name.as_str().into(),
                        ..Default::default()
                    };
                    controller(visit.creature, ControllerData::SpatialChatReceive(chat))
                }
                None if name.is_empty() => system_message(speech),
                None => system_message(&format!("{name}: {speech}")),
            });
        }
    }

    /// Moves a visitor back after a rejected move, unless it has validly moved on since.
    async fn correct(&mut self, visit_id: u64, correction: &MoveCorrection) {
        let rejected = &mut self.rejected_moves;
        *match correction.reason() {
            MoveRejection::Blocked => &mut rejected.blocked,
            MoveRejection::OffFloor => &mut rejected.off_floor,
            MoveRejection::TooFast => &mut rejected.too_fast,
            MoveRejection::Unspecified => &mut rejected.other,
        } += 1;
        let (Some(transform), Some(addr)) = (correction.transform, self.client_of(visit_id)) else {
            return;
        };
        let Some(Client {
            stage: Stage::Visiting(visit),
            session,
            ..
        }) = self.clients.get_mut(&addr)
        else {
            return;
        };
        match visit.moves.corrected(correction.client_seq) {
            CorrectionVerdict::Apply => {
                visit.teleports = visit.teleports.wrapping_add(1).max(1);
                visit.teleport = Some(visit.teleports);
                let scene = self.scenes.of(&visit.space_id);
                let teleport = scene.teleport(&transform, visit.teleports);
                let teleport = ControllerData::Transform(teleport);
                session.send(&controller(visit.creature, teleport));
            }
            CorrectionVerdict::SendFence => {
                let fence = self.link.fence().await;
                visit.moves.hold(fence);
            }
            CorrectionVerdict::Ignore => {}
        }
    }

    /// Releases held moves early when the Shared Core explicitly acknowledges the latest intent.
    async fn move_acked(&mut self, visit_id: u64, seq: u64) {
        let Some(addr) = self.client_of(visit_id) else {
            return;
        };
        let intent = self
            .visiting(addr)
            .and_then(|(visit, _)| visit.moves.acknowledged(seq));
        if let Some(intent) = intent {
            self.link.send(visit_id, intent).await;
        }
    }

    /// Sends the move that was held back for `fence`.
    async fn resume_moves(&mut self, fence: u64) {
        for client in self.clients.values_mut() {
            let Stage::Visiting(visit) = &mut client.stage else {
                continue;
            };
            if let Some(intent) = visit.moves.fence_returned(fence) {
                self.link.send(visit.visit_id, intent).await;
            }
        }
    }

    fn client_of(&self, visit_id: u64) -> Option<SocketAddr> {
        let character = self.link.character_of(visit_id)?;
        self.characters.get(character)?.client
    }

    /// Sends messages to the client of a visit.
    fn tell_client(&mut self, visit_id: u64, messages: &[GameMessage]) {
        let addr = self.client_of(visit_id);
        if let Some((_, session)) = addr.and_then(|addr| self.visiting(addr)) {
            for message in messages {
                session.send(message);
            }
        }
    }

    fn tell_clients(&mut self, visits: &[u64], messages: &[GameMessage]) {
        for &visit_id in visits {
            self.tell_client(visit_id, messages);
        }
    }

    /// Sends messages to the clients of the chosen visits on which visitor `subject` exists.
    fn tell_watchers(
        &mut self,
        subject: u64,
        messages: &[GameMessage],
        chosen: impl Fn(u64) -> bool,
    ) {
        for client in self.clients.values_mut() {
            let Stage::Visiting(visit) = &client.stage else {
                continue;
            };
            if visit.shown.contains(&subject) && chosen(visit.visit_id) {
                for message in messages {
                    client.session.send(message);
                }
            }
        }
    }

    fn deliver_chat(&mut self, speaker: u64, text: &str, recipients: &[u64]) {
        let (Some(known), Some(oids)) = (self.visitors.get(&speaker), self.oids.get(speaker))
        else {
            return;
        };
        let chat = SpatialChatMessage {
            source: oids.creature(),
            text: text.into(),
            volume: CHAT_VOLUME,
            source_name: plain_name(&known.shell.display_name).into(),
            ..Default::default()
        };
        let chat = ControllerData::SpatialChatReceive(chat);
        self.tell_recipients(recipients, &[speaker], chat);
    }

    fn deliver_emote(&mut self, actor: u64, emote: &str, target: u64, recipients: &[u64]) {
        let (Some(oids), Some(number)) = (self.oids.get(actor), social_type(D::EMOTES, emote))
        else {
            return;
        };
        let social = SocialMessage {
            source: oids.creature(),
            target: self.oids.get(target).map_or(0, |oids| oids.creature()),
            social_type: number,
            flags: SocialMessage::ANIMATION_AND_TEXT,
        };
        let social = ControllerData::SocialReceive(social);
        self.tell_recipients(recipients, &[actor, target], social);
    }

    /// Tells visitors of something that others do, who must exist on their clients for that.
    fn tell_recipients(&mut self, recipients: &[u64], others: &[u64], data: ControllerData) {
        for &recipient in recipients {
            let Some(addr) = self.client_of(recipient) else {
                continue;
            };
            for &other in others {
                self.introduce(addr, other);
            }
            if let Some((visit, session)) = self.visiting(addr) {
                session.send(&controller(visit.creature, data.clone()));
            }
        }
    }

    /// Removes a visitor from every client and frees its object ids.
    fn visitor_left(&mut self, visit_id: u64) {
        self.visitors.remove(&visit_id);
        self.bars.remove(&visit_id);
        let Some(oids) = self.oids.release(visit_id) else {
            return;
        };
        self.gauges.remove(&oids.ship());
        self.ship_ids.release(oids.ship());
        for client in self.clients.values_mut() {
            if let Stage::Visiting(visit) = &mut client.stage {
                visit.awaited.remove(&visit_id);
                visit.bar_changes.remove(&visit_id);
                if visit.shown.remove(&visit_id) {
                    client.session.send(&destroy(oids.creature()));
                    if visit.ships.remove(&visit_id).is_some() {
                        client.session.send(&destroy(oids.ship()));
                    }
                }
            }
        }
    }

    /// Forgets visitors of Shared Spaces where this galaxy has nobody left, and the objects where it
    /// has nobody left who is shown them. The Shared Core sends no more news about them.
    fn forget_empty_spaces(&mut self) {
        let visits = self.clients.values();
        let visits = visits.filter_map(|client| match &client.stage {
            Stage::Visiting(visit) => Some((visit.visit_id, visit.space_id.as_str())),
            _ => None,
        });
        let (visits, occupied): (BTreeSet<u64>, BTreeSet<&str>) = visits.unzip();
        self.objects.retain_visits(|id| visits.contains(&id));
        let brought = &mut self.scenes.brought;
        brought.retain(|space_id, _| occupied.contains(space_id.as_str()));
        let oids = &mut self.oids;
        let bars = &mut self.bars;
        self.visitors.retain(|&visit_id, visitor| {
            let keep = occupied.contains(visitor.space_id.as_str());
            if !keep {
                bars.remove(&visit_id);
                oids.release(visit_id);
            }
            keep
        });
        let (oids, objects) = (&self.oids, &self.objects);
        let is_there = |oid| oids.has_ship(oid) || objects.has(oid);
        self.ship_ids.retain(is_there);
        self.gauges.retain(|oid, _| is_there(*oid));
    }
}

/// How the clients of a presenter show an object in a scene. Ships exist in space only.
fn looks_of(
    presenter: &Presenter,
    scene: &SceneLayout,
    entity: &SceneEntity,
) -> Option<PresentedObject> {
    let looks = presenter.present_object(entity)?;
    (looks.form != ObjectForm::Ship || scene.is_space()).then_some(looks)
}

async fn send(socket: &UdpSocket, to: SocketAddr, datagram: &[u8]) {
    // A lost datagram is sent again, whatever lost it.
    if let Err(error) = socket.send_to(datagram, to).await {
        tracing::debug!(%to, %error, "sending to game client failed");
    }
}

/// Tells a client why it cannot stay and disconnects it, which takes it back to character select.
fn refuse(client: &mut Client, reason: &str) {
    if !reason.is_empty() {
        let error = ErrorMessage {
            name: "Shared Space".into(),
            description: reason.into(),
            fatal: false,
        };
        client.session.send(&error.to_message());
    }
    client.stage = Stage::Refused;
    client.closing = Some(Instant::now() + LINGER);
}

fn move_target(scene: &SceneLayout, moved: &DataTransform) -> Transform {
    // The Shared Core corrects movement into cells it does not know.
    scene.from_client(moved).unwrap_or(Transform {
        cell_id: u32::MAX,
        ..Default::default()
    })
}

fn controller(oid: u64, data: ControllerData) -> GameMessage {
    ObjControllerMessage::to_client(oid, data).to_message()
}

/// Offers what a visitor can do with an object, which is to use it if it is usable.
fn object_menu(request: ObjectMenu, entity: &SceneEntity) -> ControllerData {
    let use_it = (!entity.use_label.is_empty()).then(|| ObjectMenuItem {
        id: 1,
        parent: 0,
        item_type: ObjectMenuItem::USE,
        flags: ObjectMenuItem::ENABLED | ObjectMenuItem::SERVER_NOTIFY,
        label: entity.use_label.as_str().into(),
    });
    ControllerData::ObjectMenuResponse(ObjectMenu {
        items: use_it.into_iter().collect(),
        ..request
    })
}

fn posture_messages(creature: u64, posture: i32) -> [GameMessage; 2] {
    let posture = posture_to_wire(posture);
    let animate = ControllerData::SetPosture {
        posture,
        immediate: false,
    };
    [
        creature_posture(creature, posture).to_message(),
        controller(creature, animate),
    ]
}

fn destroy(oid: u64) -> GameMessage {
    SceneDestroyObject {
        oid,
        hyperspace: false,
    }
    .to_message()
}

fn system_message(text: &str) -> GameMessage {
    ChatSystemMessage {
        message: text.into(),
        ..Default::default()
    }
    .to_message()
}

/// What to tell a player whose visit ended without being asked for.
fn farewell(reason: &ExitReason) -> Option<String> {
    Some(match reason {
        ExitReason::LeaveSpace => return None,
        ExitReason::VisitorKicked { reason, .. } if reason.is_empty() => {
            "You were removed from the Shared Space.".into()
        }
        ExitReason::VisitorKicked { reason, .. } => {
            format!("You were removed from the Shared Space: {reason}")
        }
        ExitReason::OriginKillSwitch => "Your galaxy closed its Shared Spaces.".into(),
        ExitReason::CoreDisconnected => "The Shared Space is no longer available.".into(),
        ExitReason::EntryRejected { reason } => {
            format!("You could not enter the Shared Space: {reason}")
        }
    })
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The session key protects against stray packets, not attackers, so a hash seed is enough.
fn random_seed() -> u32 {
    RandomState::new().build_hasher().finish() as u32
}

#[cfg(test)]
mod tests {
    use sg_adapter_common::client::AdapterClientConfig;
    use sg_gateway::{GatewayConfig, GatewayServer, SpaceGatewayHandler};
    use sg_proto::{VisitorLeft, VisitorTransform};
    use sg_space::{SpaceManager, VisitTokenVerifier};

    use super::*;
    use crate::dialect::Restoration;
    use crate::session::ReliableSession;
    use crate::wire::SceneCreateObjectByCrc;

    const SPACE: &str = "cantina";
    /// With all their messages, far more than may wait for one client.
    const CROWD: u64 = 5_000;

    /// A game client that loads a scene which many are in already.
    struct Newcomer {
        server: Server<Restoration>,
        socket: UdpSocket,
        addr: SocketAddr,
        session: ReliableSession,
        heard: Vec<GameMessage>,
        _core: GatewayServer,
    }

    impl Newcomer {
        /// Arrives as visit 1, where visits 2 to [`CROWD`] are.
        async fn arrive() -> Self {
            let manager = SpaceManager::new(VisitTokenVerifier::new([]));
            let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
            let core = GatewayServer::bind("127.0.0.1:0", GatewayConfig::new(handler));
            let core = core.await.unwrap();
            let url = format!("ws://{}", core.local_addr());
            let shared_core = AdapterClientConfig::new(url, "resto", "test", "any");
            let config = EdgeConfig::classic("127.0.0.1:0".parse().unwrap(), shared_core, SPACE);
            let catalog = config.presenter.catalog();
            let link = SharedCoreLink::connect(config.shared_core.clone(), catalog);
            let link = link.await.unwrap();
            let home_looks = config.presenter.present(&CharacterShell::default());
            let own = UdpSocket::bind(config.bind_addr).await.unwrap();
            let (events, _) = mpsc::unbounded_channel();
            let (notifications, _) = broadcast::channel(16);
            let mut server = Server::new(config, own, link, events, notifications);

            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let addr = socket.local_addr().unwrap();
            let codec = SoeSessionCodec::new(1, 0xDEAD_BEEF);
            let now = Instant::now();
            let character = Character {
                home_oid: 1,
                shell: CharacterShell::default(),
                home_looks,
                support: None,
                ship: None,
                client: Some(addr),
            };
            server.characters.insert("han".into(), character);
            let client = Client {
                session: Outbox::new(codec.clone(), now),
                connected_at: now,
                stage: Stage::Entering {
                    canonical_character_id: "han".into(),
                    entered_at: now,
                },
                closing: None,
            };
            server.clients.insert(addr, client);
            let visitor = |visit_id| Visitor {
                visit_id,
                transform: Some(place(1.0)),
                ..Default::default()
            };
            server.entered(EnteredVisit {
                canonical_character_id: "han".into(),
                visit_id: 1,
                space_id: SPACE.into(),
                transform: place(0.0),
                visitors: (2..=CROWD).map(visitor).collect(),
                asset_packs: [sg_modules::ASSETS_CLASSIC_BASE_V1.into()].into(),
                scene_descriptor: None,
                shows_objects: true,
                entities: Vec::new(),
                optional_packs: Vec::new(),
                standing: Default::default(),
                takes_commands: false,
                flight_speed: 0.0,
            });
            Self {
                server,
                socket,
                addr,
                session: ReliableSession::new(codec, now),
                heard: Vec::new(),
                _core: core,
            }
        }

        fn close_reason(&self) -> Option<CloseReason> {
            self.server.clients[&self.addr].session.close_reason()
        }

        fn creature(&self, visit_id: u64) -> u64 {
            self.server.oids.get(visit_id).unwrap().creature()
        }

        /// Takes in what is on its way, and acknowledges it.
        async fn listen(&mut self) {
            self.server.flush().await;
            let mut buffer = [0; 2048];
            let wait = Duration::from_millis(1);
            while let Ok(received) =
                tokio::time::timeout(wait, self.socket.recv_from(&mut buffer)).await
            {
                let (len, _) = received.unwrap();
                let messages = self.session.receive(&buffer[..len], Instant::now());
                self.heard.extend(messages);
            }
            for datagram in self.session.poll(Instant::now()) {
                self.server.datagram(self.addr, &datagram).await;
            }
            assert_eq!(self.close_reason(), None);
        }

        /// Listens until all is quiet.
        async fn listen_to_all(&mut self) {
            let mut heard = usize::MAX;
            while heard != self.heard.len() || !self.server.clients[&self.addr].session.is_flushed()
            {
                heard = self.heard.len();
                self.listen().await;
            }
        }

        /// Which messages create this object.
        fn creations(&self, oid: u64) -> Vec<usize> {
            let heard = self.heard.iter().enumerate();
            let created = heard.filter(|(_, message)| {
                let message = SceneCreateObjectByCrc::from_message(message);
                message.is_ok_and(|created| created.oid == oid)
            });
            created.map(|(index, _)| index).collect()
        }

        /// Checks that the client was told once of a visitor, who was at `x` then.
        fn assert_appeared(&self, visit_id: u64, x: f32, posture: Posture) -> usize {
            let creations = self.creations(self.creature(visit_id));
            let [at] = creations[..] else {
                panic!("visitor {visit_id} was created at {creations:?}");
            };
            let Stage::Visiting(visit) = &self.server.clients[&self.addr].stage else {
                panic!("newcomer is not visiting");
            };
            let looks = visit
                .presenter
                .present(&self.server.visitors[&visit_id].shell);
            let oids = self.server.oids.get(visit_id).unwrap();
            let scene = self.server.scenes.of(SPACE);
            let expected =
                scene.appear::<Restoration>(oids, &looks, &place(x), None, posture.into());
            assert_eq!(self.heard[at..][..expected.len()], expected);
            at
        }
    }

    fn place(x: f32) -> Transform {
        Transform {
            cell_id: 1,
            x,
            ..Default::default()
        }
    }

    fn moved(x: f32) -> Payload {
        Payload::VisitorTransform(VisitorTransform {
            transform: Some(place(x)),
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn whoever_does_something_is_introduced_before_and_only_once() {
        let mut newcomer = Newcomer::arrive().await;
        newcomer.server.introduce(newcomer.addr, CROWD);
        newcomer.server.frame(CROWD, moved(2.0));
        newcomer.server.introduce(newcomer.addr, CROWD);
        newcomer.listen_to_all().await;
        let last = newcomer.assert_appeared(CROWD, 1.0, Posture::Unspecified);
        let first = newcomer.assert_appeared(2, 1.0, Posture::Unspecified);
        assert!(last < first);
        assert_eq!(newcomer.server.visitors_created, CROWD - 1);
    }

    #[tokio::test]
    async fn a_newcomer_hears_of_a_crowd_no_faster_than_it_listens() {
        let mut newcomer = Newcomer::arrive().await;
        assert_eq!(newcomer.close_reason(), None, "before it could say a word");
        let (gone, mover, sitter, secret) = (CROWD - 1, CROWD, CROWD - 2, CROWD - 3);
        let gone_creature = newcomer.creature(gone);
        newcomer.listen().await;
        newcomer.assert_appeared(2, 1.0, Posture::Unspecified);

        // News of someone who it knows, and of some who it has yet to hear of.
        let server = &mut newcomer.server;
        server.frame(2, moved(2.0));
        server.frame(mover, moved(3.0));
        server.frame(mover, moved(4.0));
        server.frame(gone, Payload::VisitorLeft(VisitorLeft::default()));
        for (visit_id, recipient) in [(sitter, 1), (secret, 2)] {
            let sat = PostureChange {
                posture: Posture::Sitting.into(),
                recipient_visit_ids: vec![recipient],
                ..Default::default()
            };
            server.frame(visit_id, Payload::PostureChange(sat));
        }
        newcomer.listen_to_all().await;

        let heard = newcomer.heard.iter();
        let created = heard.filter_map(|m| SceneCreateObjectByCrc::from_message(m).ok());
        let mut created: Vec<u64> = created.map(|created| created.oid).collect();
        created.sort_unstable();
        assert!(created.windows(2).all(|two| two[0] != two[1]), "only once");
        let others = (2..=CROWD).filter(|id| *id != gone);
        for creature in others.map(|id| newcomer.creature(id)) {
            assert!(created.binary_search(&creature).is_ok());
        }
        let first = newcomer.assert_appeared(2, 1.0, Posture::Unspecified);
        let step = newcomer.server.scenes.of(SPACE).moved::<Restoration>(
            newcomer.creature(2),
            &place(2.0),
            0.0,
            1,
        );
        let stepped = newcomer.heard.iter().position(|message| *message == step);
        assert!(stepped.unwrap() > first);
        newcomer.assert_appeared(mover, 4.0, Posture::Unspecified);
        newcomer.assert_appeared(sitter, 1.0, Posture::Sitting);
        // What it was not to be told of, it does not learn from this either.
        newcomer.assert_appeared(secret, 1.0, Posture::Unspecified);
        assert!(newcomer.creations(gone_creature).is_empty());
        let farewell = destroy(gone_creature);
        assert!(!newcomer.heard.contains(&farewell));
        assert_eq!(newcomer.server.visitors_created, CROWD - 2);
    }

    #[tokio::test]
    async fn a_queued_frame_for_a_departed_visitor_does_not_revive_purged_objects() {
        let mut newcomer = Newcomer::arrive().await;
        // Seat a scene-less spectator on a second client so the Space stays occupied.
        let spec_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let spec_addr = spec_socket.local_addr().unwrap();
        let now = Instant::now();
        let home_looks = newcomer
            .server
            .config
            .presenter
            .present(&CharacterShell::default());
        newcomer.server.characters.insert(
            "leia".into(),
            Character {
                home_oid: 2,
                shell: CharacterShell::default(),
                home_looks,
                support: None,
                ship: None,
                client: Some(spec_addr),
            },
        );
        newcomer.server.clients.insert(
            spec_addr,
            Client {
                session: Outbox::new(SoeSessionCodec::new(2, 0xCAFE_BABE), now),
                connected_at: now,
                stage: Stage::Entering {
                    canonical_character_id: "leia".into(),
                    entered_at: now,
                },
                closing: None,
            },
        );
        newcomer.server.entered(EnteredVisit {
            canonical_character_id: "leia".into(),
            visit_id: 99_001,
            space_id: SPACE.into(),
            transform: place(0.0),
            visitors: Vec::new(),
            asset_packs: [sg_modules::ASSETS_CLASSIC_BASE_V1.into()].into(),
            scene_descriptor: None,
            shows_objects: false,
            entities: Vec::new(),
            optional_packs: Vec::new(),
            standing: Default::default(),
            takes_commands: false,
            flight_speed: 0.0,
        });

        // 1. Eligible visitor 1 leaves locally, purging the object cache while spectator stays.
        let departed_id = 1;
        newcomer.server.clients.remove(&newcomer.addr);
        newcomer
            .server
            .objects
            .retain_visits(|id| id != departed_id);
        newcomer.server.visitors.remove(&departed_id);
        assert!(!newcomer.server.objects.are_shown_to(departed_id));

        // 2. A queued VisitorJoined restores visitor 1 to `self.visitors`.
        newcomer.server.frame(
            departed_id,
            Payload::VisitorJoined(sg_proto::VisitorJoined {
                space_id: SPACE.into(),
                visitor: Some(Visitor {
                    visit_id: departed_id,
                    transform: Some(place(1.0)),
                    ..Default::default()
                }),
            }),
        );

        // 3. A queued Shown addressed to departed visitor 1 must not revive the purged cache.
        let shown = ModuleFrame::from(SceneFrame::Shown(sg_proto::SceneEntityShown {
            entity: Some(SceneEntity {
                entity_id: 42,
                template_path:
                    "object/tangible/furniture/all/shared_frn_all_lamp_candlestick_s01.iff".into(),
                name: "a lamp".into(),
                transform: Some(place(0.0)),
                ..Default::default()
            }),
            recipient_visit_ids: vec![departed_id],
        }));
        newcomer
            .server
            .frame(departed_id, Payload::ModuleFrame(shown));

        assert!(!newcomer.server.objects.are_shown_to(departed_id));
        assert!(newcomer.server.objects.get(SPACE, 42).is_none());
    }
}
