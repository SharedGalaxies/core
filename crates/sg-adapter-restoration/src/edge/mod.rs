//! The edge adapter.
//!
//! [`EdgeAdapter`] terminates SOE UDP v2 sessions of game clients at the edge of the Origin Galaxy,
//! beside or in place of its `ConnectionServer`. It builds every scene from game messages alone and
//! carries all of the galaxy's visitors over one Shared Core connection.
//!
//! The Origin Galaxy uses two calls. [`EdgeAdapter::authorize_entry`] hands a character over: it
//! checks the entry guards, saves the return checkpoint and issues the login the client connects
//! with. [`EdgeAdapter::next_event`] hands the character back with a [`ReturnAction`].

mod outbox;
mod scene;
mod server;

use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::entry::{CharacterLifecycleState, EntryPlan, ReturnAction};
use sg_assets::SignedAssetManifest;
use sg_modules::{
    SYS_DOUBLE_HOOKS_V1, SYS_EVENTS_V1, SYS_FLIGHT_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1, SYS_WORLD_V1,
};
use sg_proto::{
    ErrorResponse, GalaxyEvent, ModerationAction, OriginCall, OriginRule, SpaceNotification,
    TableLookup,
};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

pub use scene::{BuildingLayout, SceneCell, SceneLayout, SceneProp};

use crate::dialect::{ClientDialect, Restoration};
use crate::hooks::{Answer, JsonObject, Verdict};
use crate::link::{
    installed_client_support, require_supported, EntryAdmission, LinkError, SharedCoreLink,
    Standing,
};
use crate::presentation::Presenter;
use crate::ship::Ship;
use server::{Command, Server};

const COMMAND_QUEUE: usize = 256;
/// Notifications that a listener may be behind before it misses the oldest.
const NOTIFICATIONS: usize = 256;
/// The Capabilities that this adapter translates for its clients.
const SUPPORTED: [&str; 7] = [
    SYS_SPATIAL_V1,
    SYS_SCENE_V1,
    SYS_EVENTS_V1,
    SYS_WORLD_V1,
    SYS_DOUBLE_HOOKS_V1,
    SYS_GAMEPLAY_DISPLAY_V1,
    SYS_FLIGHT_V1,
];

/// A command of the galaxy that its doubles can run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EdgeCommand {
    /// In lowercase, as in the galaxy's command table.
    pub name: String,
    /// The kinds that the galaxy counts it to, such as "ranged".
    pub tags: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct EdgeConfig {
    /// Where game clients connect.
    pub bind_addr: SocketAddr,
    pub shared_core: AdapterClientConfig,
    /// Presents everything the galaxy's own clients have. In a Shared Space it is limited to the
    /// Asset packs that the Shared Core says the space admits.
    pub presenter: Presenter,
    /// Verified manifests of asset packs that some clients may have installed as a mod, and of the
    /// galaxy's own. Which client has which is up to [`EntryAdmission::client`].
    ///
    /// A client enters a space that needs one of these packs only with the version whose signature
    /// and publisher the space announces. Of the others, what a client lacks is left out for it.
    pub mods: Vec<SignedAssetManifest>,
    /// The Shared Spaces that characters may enter, by space id.
    pub spaces: BTreeSet<String>,
    /// The scene of the spaces that are the inside of a building. Other spaces bring theirs along.
    pub scene: SceneLayout,
    /// What a character flies whose [admission](EntryAdmission::ship) does not say. Every client of
    /// the galaxy must have it if the galaxy declares `sg.shared.capability.flight.v1`.
    pub ship: Ship,
    /// How long an authorized character may take to connect before it is sent home.
    pub login_timeout: Duration,
    /// How long a client may stay loading a Shared Space without sending `CmdSceneReady` before it
    /// is returned home. Matches `SpaceConfig::DEFAULT_PREPARE_TIMEOUT` by default.
    pub prepare_timeout: Duration,
    /// How long a client may stay silent before it counts as gone.
    pub idle_timeout: Duration,
    pub max_sessions: usize,
    /// The commands that visitors can use where the galaxy declares
    /// `sg.server.capability.double_hooks.v1`. The adapter refuses all others, and runs none
    /// itself: see [`EdgeEvent::CommandAllowed`].
    pub commands: Vec<EdgeCommand>,
    /// How long a command waits for the Shared Core before it goes ahead, and how long a trigger can
    /// still get a verdict.
    pub hook_timeout: Duration,
}

impl EdgeConfig {
    /// Default preparation deadline for a client loading a Shared Space.
    pub const DEFAULT_PREPARE_TIMEOUT: Duration = Duration::from_secs(30);
    /// Longer than the Shared Core lets its scripts take.
    pub const DEFAULT_HOOK_TIMEOUT: Duration = Duration::from_millis(500);

    /// An adapter for one Shared Space, the classic cantina, for clients with classic content only.
    ///
    /// It shows the world, objects and performances of a space, since that is all up to the
    /// adapter. A galaxy that calls [`EdgeAdapter::pass_on`] declares
    /// `sg.server.capability.events.v1` in `shared_core` as well, and one that runs `commands` and
    /// answers calls declares `sg.server.capability.double_hooks.v1`. One whose clients have ships
    /// declares `sg.shared.capability.flight.v1`.
    pub fn classic(
        bind_addr: SocketAddr,
        shared_core: AdapterClientConfig,
        space_id: impl Into<String>,
    ) -> Self {
        Self {
            bind_addr,
            shared_core: shared_core
                .with_handler(SYS_SCENE_V1)
                .with_handler(SYS_WORLD_V1)
                .with_handler(SYS_GAMEPLAY_DISPLAY_V1),
            presenter: Presenter::classic(),
            mods: Vec::new(),
            spaces: [space_id.into()].into(),
            scene: SceneLayout::classic_cantina(),
            ship: Ship::default(),
            login_timeout: Duration::from_secs(60),
            prepare_timeout: Self::DEFAULT_PREPARE_TIMEOUT,
            idle_timeout: Duration::from_secs(46),
            max_sessions: 1024,
            commands: Vec::new(),
            hook_timeout: Self::DEFAULT_HOOK_TIMEOUT,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EdgeError {
    #[error(transparent)]
    Link(#[from] LinkError),
    #[error("this adapter does not lead to the Shared Space `{0}`")]
    UnknownSpace(String),
    #[error("cannot listen for game clients: {0}")]
    Io(#[from] io::Error),
    #[error("login token is already in use")]
    TokenInUse,
    #[error("character `{0}` is not in a Shared Space")]
    NotVisiting(String),
    #[error("the data is longer than the Shared Core takes")]
    TooLong,
    #[error("the edge adapter has stopped")]
    Stopped,
}

/// What the Origin Galaxy must know about.
#[derive(Clone, Debug, PartialEq)]
pub enum EdgeEvent {
    /// The Shared Core let the character in. Others see it once its client has loaded the scene.
    VisitStarted {
        canonical_character_id: String,
        visit_id: u64,
        standing: Standing,
    },
    /// What the Shared Space has the galaxy do by itself with the character's double. Replaces all
    /// earlier rules of the visit. The adapter blocks commands on its own; whatever else the rules
    /// say is up to the galaxy.
    RulesChanged {
        canonical_character_id: String,
        rules: Vec<OriginRule>,
    },
    /// The galaxy runs a command on the character's unsaved double. There are none for a character
    /// that watches only, or in a space without `sg.server.capability.double_hooks.v1`.
    CommandAllowed(AllowedCommand),
    /// The answer to an [`EdgeAdapter::trigger`] that waits.
    TriggerDecided {
        canonical_character_id: String,
        verdict: Verdict,
    },
    /// A script asks for something to be done with the character's double. Its `call_id` is for
    /// [`EdgeAdapter::answer`], and no two calls of an adapter share one.
    OriginCall {
        canonical_character_id: String,
        call: OriginCall,
    },
    /// A script reads a row of one of the galaxy's tables. The answer is like that of a call.
    TableLookup {
        canonical_character_id: String,
        lookup: TableLookup,
    },
    /// The character is the Origin Galaxy's again and must be restored as described.
    Returned(ReturnAction),
    /// The Shared Core refused something a visitor or moderator did.
    Refused {
        canonical_character_id: String,
        error: ErrorResponse,
    },
}

/// A command that a visitor used and no script or rule kept back. Scripts may have changed it.
#[derive(Clone, Debug, PartialEq)]
pub struct AllowedCommand {
    pub canonical_character_id: String,
    pub visit_id: u64,
    pub command: String,
    /// `params` is what the client sent along, if anything.
    pub args: JsonObject,
    /// The target, if it is in the Shared Space. At most one of the two is not 0.
    pub target_visit_id: u64,
    pub target_entity_id: u64,
}

/// Moves the Shared Core rejected, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RejectedMoves {
    /// Into or through a wall.
    pub blocked: u64,
    pub off_floor: u64,
    pub too_fast: u64,
    pub other: u64,
}

/// A snapshot of what the adapter holds, for monitoring and leak checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EdgeStats {
    pub sessions: usize,
    /// Characters that began entering and have not returned.
    pub active_entries: usize,
    /// Visitors known from any Origin Galaxy, this one included.
    pub visitors: usize,
    /// Visitors that hold local object ids.
    pub visitor_ids: usize,
    /// Game message bytes sent to create other visitors on clients.
    pub visitor_bytes: u64,
    /// Other visitors created on clients.
    pub visitors_created: u64,
    pub rejected_moves: RejectedMoves,
    /// What visitors' clients sent that has no place in a Shared Space, such as trades, loot and
    /// combat. It went no further than this adapter.
    pub refused_actions: u64,
    /// Clients that finished loading their home scene after a visit.
    pub homes_loaded: u64,
}

/// A running edge adapter. Dropping it stops it without telling clients; see
/// [`shutdown`](Self::shutdown).
pub struct EdgeAdapter {
    local_addr: SocketAddr,
    commands: mpsc::Sender<Command>,
    events: mpsc::UnboundedReceiver<EdgeEvent>,
    /// Never read. Listeners are copies of it, so that they notice when the adapter stops.
    notifications: broadcast::Receiver<SpaceNotification>,
    task: JoinHandle<()>,
}

impl EdgeAdapter {
    /// Connects to the Shared Core and starts serving Restoration clients.
    ///
    /// Fails if `config` declares support for a Capability that this adapter does not translate:
    /// anything but `sg.shared.capability.spatial.v1`, `sg.shared.capability.scene.v1`,
    /// `sg.server.capability.events.v1`, `sg.shared.capability.world.v1`,
    /// `sg.server.capability.double_hooks.v1` and `sg.shared.capability.gameplay_display.v1`.
    pub async fn start(config: EdgeConfig) -> Result<Self, EdgeError> {
        Self::start_with_dialect::<Restoration>(config).await
    }

    /// Starts serving clients of another version.
    pub async fn start_with_dialect<D: ClientDialect>(
        mut config: EdgeConfig,
    ) -> Result<Self, EdgeError> {
        require_supported(&mut config.shared_core, &SUPPORTED)?;
        let default_client =
            installed_client_support(&config.shared_core, &config.presenter, &config.mods);
        let link = SharedCoreLink::connect(config.shared_core.clone(), config.presenter.catalog())
            .await?
            .with_default_client(default_client);
        let socket = UdpSocket::bind(config.bind_addr).await?;
        let local_addr = socket.local_addr()?;
        let (commands, command_queue) = mpsc::channel(COMMAND_QUEUE);
        let (event_queue, events) = mpsc::unbounded_channel();
        let (notify, notifications) = broadcast::channel(NOTIFICATIONS);
        let server = Server::<D>::new(config, socket, link, event_queue, notify);
        Ok(Self {
            local_addr,
            commands,
            events,
            notifications,
            task: tokio::spawn(server.run(command_queue)),
        })
    }

    /// The address game clients connect to.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Hands a character over to the adapter.
    ///
    /// On success the Origin Galaxy must carry out the plan, which for in-world entry means
    /// removing the character's body, and send the client to [`local_addr`](Self::local_addr) with
    /// `login_token`. The client must then select the character by its home object id. Whatever
    /// happens next, one [`EdgeEvent::Returned`] will follow.
    pub async fn authorize_entry(
        &self,
        login_token: Vec<u8>,
        admission: EntryAdmission,
    ) -> Result<EntryPlan, EdgeError> {
        self.ask(|reply| Command::Authorize {
            login_token,
            admission: Box::new(admission),
            reply,
        })
        .await?
    }

    /// Brings a character home.
    pub async fn leave(&self, canonical_character_id: &str) -> Result<(), EdgeError> {
        self.ask(|reply| Command::Leave {
            canonical_character_id: canonical_character_id.into(),
            reply,
        })
        .await?
    }

    /// Moderates a visitor on behalf of a character who is a moderator of the Shared Space.
    ///
    /// The Shared Core decides whether that is allowed; a refusal is an [`EdgeEvent::Refused`].
    pub async fn moderate(
        &self,
        moderator_character_id: &str,
        action: ModerationAction,
        target_visit_id: u64,
        reason: &str,
    ) -> Result<(), EdgeError> {
        self.ask(|reply| Command::Moderate {
            moderator_character_id: moderator_character_id.into(),
            action,
            target_visit_id,
            reason: reason.into(),
            reply,
        })
        .await?
    }

    /// Passes something that happened to a visitor in its Origin Galaxy on to the Shared Space, whose
    /// scripts can react to it. The galaxy decides which events it passes on, and what they mean.
    ///
    /// `name` is of lowercase words separated by dots, as in `badge.granted`. A refusal by the
    /// Shared Core is an [`EdgeEvent::Refused`].
    pub async fn pass_on(
        &self,
        canonical_character_id: &str,
        name: &str,
        data: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), EdgeError> {
        let data = serde_json::to_string(data).expect("JSON values are serializable");
        self.ask(|reply| Command::PassOn {
            canonical_character_id: canonical_character_id.into(),
            event: GalaxyEvent {
                name: name.into(),
                data_json: data,
            },
            reply,
        })
        .await?
    }

    /// Tells the Shared Space of something in the galaxy's own code that runs for a character's double.
    /// Scripts know it as `galaxy/` and `name`.
    ///
    /// If it `waits`, an [`EdgeEvent::TriggerDecided`] with the returned hook id says whether it
    /// goes ahead, unless the Shared Core takes longer than [`EdgeConfig::hook_timeout`]. Nothing
    /// goes ahead for a character that watches only, or in a space without
    /// `sg.server.capability.double_hooks.v1`.
    pub async fn trigger(
        &self,
        canonical_character_id: &str,
        name: &str,
        data: JsonObject,
        waits: bool,
    ) -> Result<u64, EdgeError> {
        self.ask(|reply| Command::Trigger {
            canonical_character_id: canonical_character_id.into(),
            name: name.into(),
            data,
            waits,
            reply,
        })
        .await?
    }

    /// Answers an [`EdgeEvent::OriginCall`] or [`EdgeEvent::TableLookup`]. Returns whether that visit
    /// still goes on, since a late answer is dropped.
    pub async fn answer(&self, call_id: u64, answer: Answer) -> Result<bool, EdgeError> {
        self.ask(|reply| Command::Answer {
            call_id,
            answer,
            reply,
        })
        .await
    }

    pub async fn state(
        &self,
        canonical_character_id: &str,
    ) -> Result<CharacterLifecycleState, EdgeError> {
        self.ask(|reply| Command::State {
            canonical_character_id: canonical_character_id.into(),
            reply,
        })
        .await
    }

    pub async fn stats(&self) -> Result<EdgeStats, EdgeError> {
        self.ask(|reply| Command::Stats { reply }).await
    }

    /// Kill switch: brings everyone home and refuses new entries until
    /// [`switch_on`](Self::switch_on).
    pub async fn switch_off(&self) -> Result<(), EdgeError> {
        self.ask(|reply| Command::SwitchOff { reply }).await
    }

    pub async fn switch_on(&self) -> Result<(), EdgeError> {
        self.ask(|reply| Command::SwitchOn { reply }).await
    }

    /// The next event, or `None` once the adapter has stopped.
    pub async fn next_event(&mut self) -> Option<EdgeEvent> {
        self.events.recv().await
    }

    /// Listens to what happens to this galaxy's visitors in their Shared Spaces, from now on.
    ///
    /// Nobody has to, and visits go on the same either way. One who falls behind misses the oldest.
    /// The galaxy decides alone what follows from a notification, if anything.
    pub fn notifications(&self) -> broadcast::Receiver<SpaceNotification> {
        self.notifications.resubscribe()
    }

    /// Brings everyone home and stops. Returns the events not yet taken.
    pub async fn shutdown(mut self) -> Vec<EdgeEvent> {
        let _ = self.ask(|reply| Command::Shutdown { reply }).await;
        let _ = (&mut self.task).await;
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    async fn ask<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, EdgeError> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(command(reply))
            .await
            .map_err(|_| EdgeError::Stopped)?;
        answer.await.map_err(|_| EdgeError::Stopped)
    }
}

impl Drop for EdgeAdapter {
    fn drop(&mut self) {
        self.task.abort();
    }
}
