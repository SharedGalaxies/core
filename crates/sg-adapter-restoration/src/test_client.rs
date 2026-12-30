//! A simulated game client for end-to-end tests.
//!
//! [`RestorationTestClient`] speaks SOE UDP v2 and `4.1.0.0` game messages over a real socket, and
//! keeps the [`ClientWorld`] a player would see. It reproduces the client behaviour an adapter must
//! respect: a scene change discards every object, a teleport must be acknowledged, and one unknown
//! wearable template ends the construction of an outfit. It reports a scene as loaded once its own
//! character is complete, and plays when the server has answered. Anything a real client could not
//! process is recorded in [`ClientWorld::faults`].
//!
//! [`SimulatedClient`] is generic over the [`ClientDialect`], so other client versions can be
//! simulated too.

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use sg_adapter_common::soe_udp::{
    swg_crc32_normalized, GameMessage, SoePacket, SoeSessionCodec, DEFAULT_MAX_PACKET_SIZE,
};
use sg_proto::{FlightPose, Posture, Rotation, SuiButton, Vector3};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::dialect::{ClientDialect, ClientPermissions, CreatureDetails, Gauges, Restoration};
use crate::session::ReliableSession;
use crate::social::{command_for_posture, emote_name, posture_from_wire, social_type};
use crate::sui_page::OpenPage;
use crate::wire::{
    command, BaselinesMessage, BuildingShared, BuildingSharedNp, CellShared, CellSharedNp,
    ChatSystemMessage, ClientIdMsg, ClientPermissionsMessage, CmdSceneReady, CmdStartScene,
    CommandQueueEnqueue, ControllerData, CreateProjectileMessage, Creo3, Creo6, DataTransform,
    DeltasMessage, ErrorMessage, GameWire, LogoutMessage, ObjControllerMessage, ObjectMenu,
    ObjectMenuItem, ObjectMenuSelectMessage, ObjectType, Package, PackedPosition, PackedRotation,
    PackedVelocity, Play3, Play6, Play8, Play9, PlayClientEffectLocMessage,
    PlayClientEffectObjectMessage, PlayMusicMessage, Quat, SceneCreateObjectByCrc,
    SceneDestroyObject, SceneEndBaselines, SelectCharacter, Ship1, Ship3, Ship4, Ship6,
    ShipUpdateTransformMessage, SuiCreatePageMessage, SuiForceClosePage, Tano3, Tano6,
    UpdateContainmentMessage, WeaponShared, WeaponSharedNp, WireError, FIRST_WEAPON_SLOT,
    NO_COMPONENT,
};

const TICK: Duration = Duration::from_millis(5);
const CONNECT_RETRY: Duration = Duration::from_millis(200);
/// Default patience of [`SimulatedClient::wait_until`].
const PATIENCE: Duration = Duration::from_secs(5);
/// Wire arrangement index of the `ghost` slot (`FIRST_TEMPLATE_ARRANGEMENT = 4`) where
/// `GroundScene::isFinishedLoading()` looks for the client's `PLAY` (`PlayerObject`).
const GHOST_SLOT_ARRANGEMENT: i32 = 4;
/// Wire arrangement index with which a player sits in the `ship_pilot` slot of a ship.
const PILOT_SEAT_ARRANGEMENT: i32 = 16;

/// A simulated SWG Restoration `4.1.0.0` client.
pub type RestorationTestClient = SimulatedClient<Restoration>;

/// How a simulated client logs in.
#[derive(Clone, Debug)]
pub struct ClientLogin {
    pub server: SocketAddr,
    pub token: Vec<u8>,
    /// The character's object id in its Origin Galaxy.
    pub character_oid: u64,
    /// CRCs of object templates this client has besides [`InstalledClient::TEMPLATES`].
    pub custom_templates: BTreeSet<u32>,
    /// Object id and number of cells in the client's world snapshot, which it loads by itself in
    /// scenes of its Origin Galaxy.
    pub snapshot_cells: BTreeMap<u64, u32>,
    /// Sent instead of the dialect's version if set.
    pub version: Option<String>,
    /// Whether the client keeps loading until [`SimulatedClient::finish_loading`].
    pub loads_slowly: bool,
    /// How many entries each record in [`ClientWorld`] of what happened keeps. All of them if not
    /// set, which is for tests: in company the records grow with every step anyone takes.
    pub history_limit: Option<usize>,
}

impl ClientLogin {
    /// A client as it was installed.
    pub fn new(server: SocketAddr, token: impl Into<Vec<u8>>, character_oid: u64) -> Self {
        Self {
            server,
            token: token.into(),
            character_oid,
            custom_templates: BTreeSet::new(),
            snapshot_cells: BTreeMap::new(),
            version: None,
            loads_slowly: false,
            history_limit: None,
        }
    }

    /// Adds a custom template to the client.
    pub fn with_template(mut self, path: &str) -> Self {
        self.custom_templates.insert(swg_crc32_normalized(path));
        self
    }

    /// Makes the client load scenes until [`SimulatedClient::finish_loading`].
    pub fn loading_slowly(mut self) -> Self {
        self.loads_slowly = true;
        self
    }

    /// Makes the client remember only the last `entries` of everything, so that it can run on.
    pub fn with_history_limit(mut self, entries: usize) -> Self {
        self.history_limit = Some(entries);
        self
    }

    /// Adds a cell to the client's world snapshot.
    pub fn with_snapshot_cell(mut self, oid: u64, number: u32) -> Self {
        self.snapshot_cells.insert(oid, number);
        self
    }
}

/// A client version together with the object templates it ships.
pub trait InstalledClient: ClientDialect {
    /// The client's own template table, as CRC and path. It holds literal CRCs and shares nothing
    /// with the adapters' content catalog, so an adapter that sends a wrong path or CRC meets a
    /// client that does not know it.
    const TEMPLATES: &'static [(u32, &'static str)];

    /// The CRC under which the client knows a template.
    ///
    /// # Panics
    ///
    /// If the client does not ship it.
    fn template(path: &str) -> u32 {
        let mut templates = Self::TEMPLATES.iter();
        match templates.find(|(_, known)| *known == path) {
            Some((crc, _)) => *crc,
            None => panic!("the client has no template {path}"),
        }
    }
}

/// What the SWG Restoration client has of the classic content.
impl InstalledClient for Restoration {
    const TEMPLATES: &'static [(u32, &'static str)] = &[
        (0xAF1D_C1A1, "object/creature/player/shared_human_male.iff"),
        (
            0xFFFF_BBE9,
            "object/creature/player/shared_human_female.iff",
        ),
        (0xF280_E27B, "object/creature/player/shared_twilek_male.iff"),
        (
            0x8497_52DC,
            "object/creature/player/shared_twilek_female.iff",
        ),
        (0xE204_A556, "object/creature/player/shared_zabrak_male.iff"),
        (0x0BF9_CD9C, "object/creature/player/shared_rodian_male.iff"),
        (
            0x0564_791D,
            "object/creature/player/shared_wookiee_male.iff",
        ),
        (
            0x1D52_730E,
            "object/creature/player/shared_bothan_female.iff",
        ),
        (
            0x7CD9_24F2,
            "object/tangible/wearables/shirt/shared_shirt_s03.iff",
        ),
        (
            0x2B7E_916A,
            "object/tangible/wearables/pants/shared_pants_s01.iff",
        ),
        (
            0xC357_CC35,
            "object/tangible/wearables/boots/shared_boots_s05.iff",
        ),
        (
            0x4CC6_4E08,
            "object/tangible/wearables/jacket/shared_jacket_s02.iff",
        ),
        (
            0x766A_BB5A,
            "object/tangible/wearables/robe/shared_robe_s01.iff",
        ),
        (
            0xE2A7_C8E0,
            "object/building/player/city/shared_cantina_tatooine.iff",
        ),
        (0x0C54_01EE, "object/cell/shared_cell.iff"),
        (0x619B_AE21, "object/player/shared_player.iff"),
    ];
}

/// Where an object is, as the client understands it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    /// The number of the cell that `position` is relative to, or 0 for the world. The cells of a
    /// second building count on from those of the first, in the order of the buildings' object ids.
    pub cell: u32,
    pub position: [f32; 3],
    pub yaw: f32,
}

impl Place {
    pub fn new(cell: u32, x: f32, y: f32, z: f32) -> Self {
        Self {
            cell,
            position: [x, y, z],
            yaw: 0.0,
        }
    }

    /// Horizontal distance, ignoring cells.
    pub fn distance(&self, other: &Self) -> f32 {
        let [dx, _, dz] = [0, 1, 2].map(|axis| other.position[axis] - self.position[axis]);
        dx.hypot(dz)
    }
}

/// An item as the client drew it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WornItem {
    pub template_crc: u32,
    pub appearance: String,
}

/// An object in the client's scene.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClientObject {
    pub template_crc: u32,
    pub object_type: ObjectType,
    pub container: Option<u64>,
    pub arrangement: Option<i32>,
    position: [f32; 3],
    yaw: f32,
    /// How it is turned in space, where that is more than [`Place::yaw`].
    pub rotation: Quat,
    /// Of a ship, in metres per second.
    pub velocity: [f32; 3],
    /// The number by which messages about flight name a ship.
    pub ship_id: u16,
    pub gauges: Gauges,
    /// CRCs of a ship's components by chassis slot.
    pub components: BTreeMap<i32, u32>,
    /// How fast the client flies the ship itself. Only its own.
    pub engine_speed: f32,
    pub speed: f32,
    /// The object name as sent. Visitors from other galaxies have a badge on a second line.
    pub name: String,
    /// Customization in string form.
    pub appearance: String,
    pub scale: f32,
    pub posture: Option<Posture>,
    pub cell_number: Option<u32>,
    pub run_speed: f32,
    /// Whether the client finished setting the object up.
    pub complete: bool,
    /// The outfit the client built from the creature's baselines. The client's own character wears
    /// contained objects instead; see [`ClientWorld::outfit_of`].
    built_outfit: Vec<WornItem>,
    /// Set if an unknown template made the client abandon the outfit.
    pub outfit_abandoned: bool,
    details: CreatureDetails,
    /// The attributes that changed since the object was created, by their number.
    pub attributes: BTreeMap<u16, i32>,
    pub max_attributes: BTreeMap<u16, i32>,
    /// Changes of a field with attributes, by the index of the field.
    attribute_changes: BTreeMap<u16, u32>,
    /// Transform updates received from the server.
    pub moves: u32,
    pub moved_at: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HeardChat {
    pub at: Instant,
    pub source: u64,
    pub speaker: String,
    pub text: String,
}

/// A place at which the server showed another character.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sighting {
    pub oid: u64,
    pub place: Place,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SeenEmote {
    pub at: Instant,
    pub source: u64,
    pub target: u64,
    pub emote: String,
}

/// An animation action that an object played.
#[derive(Clone, Debug, PartialEq)]
pub struct SeenAnimation {
    pub at: Instant,
    pub source: u64,
    pub action: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HeardSound {
    pub at: Instant,
    /// The object it came from, or 0.
    pub source: u64,
    pub sound: String,
}

/// A shot that another ship fired.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeenShot {
    pub at: Instant,
    /// The object id of the ship.
    pub ship: u64,
    /// The CRC of the weapon that the client takes the looks from.
    pub weapon: u32,
    pub start: Vector3,
    pub direction: Vector3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SeenEffect {
    pub at: Instant,
    pub effect: String,
    /// The object at which it played, unless it was at a place of its own.
    pub source: Option<u64>,
    pub place: Place,
}

/// The server moved the client's own character.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Correction {
    pub at: Instant,
    pub place: Place,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClientScene {
    pub terrain: String,
    pub player_oid: u64,
    pub player_template: String,
    pub start_position: [f32; 3],
    pub start_yaw: f32,
    /// The clock of the scene, which decides on day or night.
    pub time_seconds: u32,
}

/// Everything the simulated client knows.
#[derive(Clone, Debug, Default)]
pub struct ClientWorld {
    /// What the server allowed at login.
    pub permissions: Option<ClientPermissions>,
    pub scene: Option<ClientScene>,
    /// Scenes loaded so far.
    pub scenes_started: u32,
    /// Whether the server confirmed that the client has loaded the scene.
    pub ready: bool,
    pub objects: BTreeMap<u64, ClientObject>,
    pub chat: Vec<HeardChat>,
    pub emotes: Vec<SeenEmote>,
    pub corrections: Vec<Correction>,
    /// Where the server put the client's own ship.
    pub placements: Vec<FlightPose>,
    pub shots: Vec<SeenShot>,
    /// Every place of every other character, in the order received. Scene changes do not clear it.
    pub sightings: Vec<Sighting>,
    pub pages: BTreeMap<i32, OpenPage>,
    pub system_messages: Vec<String>,
    pub animations: Vec<SeenAnimation>,
    pub sounds: Vec<HeardSound>,
    pub effects: Vec<SeenEffect>,
    /// The radial menus that the server answered, by object.
    pub menus: BTreeMap<u64, Vec<ObjectMenuItem>>,
    pub errors: Vec<String>,
    pub disconnected: bool,
    /// Messages a real client could not have processed.
    pub faults: Vec<String>,
    templates: BTreeSet<u32>,
    snapshot_cells: BTreeMap<u64, u32>,
    loads_slowly: bool,
    history_limit: Option<usize>,
    scene_ready_sent: bool,
    move_sequence: i32,
}

impl ClientWorld {
    /// The object id of the client's own character.
    pub fn own_oid(&self) -> u64 {
        self.scene.as_ref().map_or(0, |scene| scene.player_oid)
    }

    /// Other characters in the scene.
    pub fn others(&self) -> impl Iterator<Item = (u64, &ClientObject)> {
        let own = self.own_oid();
        self.objects
            .iter()
            .filter(move |(oid, object)| {
                **oid != own && object.object_type == ObjectType::CREATURE && object.complete
            })
            .map(|(oid, object)| (*oid, object))
    }

    /// The other character called `name`, whatever badge it has.
    pub fn other(&self, name: &str) -> Option<(u64, &ClientObject)> {
        self.others()
            .find(|(_, object)| object.character_name() == name)
    }

    /// The object called `name` that is not a character.
    pub fn thing(&self, name: &str) -> Option<(u64, &ClientObject)> {
        let mut objects = self.objects.iter();
        let (oid, object) = objects.find(|(_, object)| {
            let kinds = [ObjectType::TANGIBLE, ObjectType::WEAPON, ObjectType::SHIP];
            kinds.contains(&object.object_type) && object.complete && object.name == name
        })?;
        Some((*oid, object))
    }

    /// The ship that a character flies.
    pub fn ship_of(&self, pilot: u64) -> Option<(u64, &ClientObject)> {
        let pilot = self.objects.get(&pilot)?;
        let oid = pilot.container?;
        let ship = self.objects.get(&oid)?;
        let flies = ship.object_type == ObjectType::SHIP
            && ship.complete
            && pilot.arrangement == Some(PILOT_SEAT_ARRANGEMENT);
        flies.then_some((oid, ship))
    }

    pub fn own_ship(&self) -> Option<(u64, &ClientObject)> {
        self.ship_of(self.own_oid())
    }

    /// The ship that the other character called `name` flies.
    pub fn others_ship(&self, name: &str) -> Option<(u64, &ClientObject)> {
        self.ship_of(self.other(name)?.0)
    }

    fn ship_by_id(&mut self, ship_id: u16) -> Result<(u64, &mut ClientObject), String> {
        let mut ships = self.objects.iter_mut();
        let ship = ships.find(|(_, ship)| ship_id != 0 && ship.ship_id == ship_id);
        let (oid, ship) = ship.ok_or_else(|| format!("no ship has the id {ship_id}"))?;
        Ok((*oid, ship))
    }

    /// Where an object is.
    pub fn place_of(&self, oid: u64) -> Option<Place> {
        let object = self.objects.get(&oid)?;
        let cell = object.container.and_then(|cell| self.cell_of(cell));
        Some(Place {
            cell: cell.unwrap_or(0),
            position: object.position,
            yaw: object.yaw,
        })
    }

    pub fn own_place(&self) -> Option<Place> {
        self.place_of(self.own_oid())
    }

    /// Whether a completed `PLAY` (`PlayerObject`) occupies the client's own creature's `ghost`
    /// slot (`arrangement == 4`), matching `GroundScene::isFinishedLoading()`.
    pub fn has_player_object(&self) -> bool {
        let own = self.own_oid();
        own != 0
            && self.objects.values().any(|object| {
                object.container == Some(own)
                    && object.arrangement == Some(GHOST_SLOT_ARRANGEMENT)
                    && object.object_type == ObjectType::PLAYER
                    && object.complete
            })
    }

    /// Whether the player could play now: the scene is loaded and the client's own character
    /// stands in it, complete with the player object in its `ghost` slot.
    pub fn is_playable(&self) -> bool {
        self.ready && self.has_own_character()
    }

    /// Whether the client has everything it needs to report the scene as loaded: its own
    /// completed creature and a completed `PLAY` object contained in its `ghost` slot (slot 4).
    pub fn has_own_character(&self) -> bool {
        let character = self.objects.get(&self.own_oid());
        character.is_some_and(|character| character.complete) && self.has_player_object()
    }

    fn maybe_send_scene_ready(&mut self, replies: &mut Vec<GameMessage>) {
        if !self.loads_slowly && !self.scene_ready_sent && self.has_own_character() {
            self.scene_ready_sent = true;
            replies.push(CmdSceneReady {}.to_message());
        }
    }

    /// Objects that are neither the client's own character nor part of it nor from its snapshot.
    pub fn foreign_objects(&self) -> usize {
        let own = self.own_oid();
        self.objects
            .iter()
            .filter(|(oid, object)| {
                **oid != own
                    && object.container != Some(own)
                    && !self.snapshot_cells.contains_key(oid)
            })
            .count()
    }

    fn sight(&mut self, oid: u64) {
        if oid == self.own_oid() {
            return;
        }
        if let Some(place) = self.place_of(oid) {
            self.sightings.push(Sighting { oid, place });
        }
    }

    /// What a character visibly wears.
    pub fn outfit_of(&self, oid: u64) -> Vec<WornItem> {
        if oid != self.own_oid() {
            return self
                .objects
                .get(&oid)
                .map(|object| object.built_outfit.clone())
                .unwrap_or_default();
        }
        self.objects
            .values()
            .filter(|object| {
                object.container == Some(oid) && object.object_type == ObjectType::TANGIBLE
            })
            .map(|object| WornItem {
                template_crc: object.template_crc,
                appearance: object.appearance.clone(),
            })
            .collect()
    }

    /// The number of a cell as in [`Place`].
    fn cell_of(&self, oid: u64) -> Option<u32> {
        let cell = self.objects.get(&oid)?;
        let number = cell.cell_number?;
        let cells = self.objects.values().filter(|o| o.cell_number.is_some());
        let earlier = cells.filter(|other| other.container < cell.container);
        Some(number + earlier.count() as u32)
    }

    fn cell_oid(&self, number: u32) -> Option<u64> {
        let mut oids = self.objects.keys().copied();
        oids.find(|oid| self.cell_of(*oid) == Some(number))
    }

    fn object(&mut self, oid: u64) -> Result<&mut ClientObject, String> {
        self.objects
            .get_mut(&oid)
            .ok_or_else(|| format!("object {oid:#x} does not exist"))
    }

    fn destroy(&mut self, oid: u64) {
        self.objects.remove(&oid);
        let contents: Vec<u64> = self
            .objects
            .iter()
            .filter(|(_, object)| object.container == Some(oid))
            .map(|(oid, _)| *oid)
            .collect();
        for oid in contents {
            self.destroy(oid);
        }
    }

    /// Processes a message from the server and returns the client's replies.
    fn receive<D: ClientDialect>(&mut self, message: &GameMessage) -> Vec<GameMessage> {
        let mut replies = Vec::new();
        if let Err(fault) = self.process::<D>(message, &mut replies) {
            self.faults.push(fault);
        }
        self.forget_history();
        replies
    }

    fn forget_history(&mut self) {
        fn keep_last<T>(history: &mut Vec<T>, limit: usize) {
            history.drain(..history.len().saturating_sub(limit));
        }
        let Some(limit) = self.history_limit else {
            return;
        };
        keep_last(&mut self.chat, limit);
        keep_last(&mut self.emotes, limit);
        keep_last(&mut self.corrections, limit);
        keep_last(&mut self.placements, limit);
        keep_last(&mut self.shots, limit);
        keep_last(&mut self.sightings, limit);
        keep_last(&mut self.system_messages, limit);
        keep_last(&mut self.errors, limit);
        keep_last(&mut self.animations, limit);
        keep_last(&mut self.sounds, limit);
        keep_last(&mut self.effects, limit);
        keep_last(&mut self.faults, limit);
    }

    fn process<D: ClientDialect>(
        &mut self,
        message: &GameMessage,
        replies: &mut Vec<GameMessage>,
    ) -> Result<(), String> {
        let wire = |error: WireError| error.to_string();
        if let Some(moved) = D::decode_transform(message).map_err(wire)? {
            let object = self.object(moved.oid)?;
            object.container = moved.cell_oid;
            object.position = moved.position;
            object.yaw = moved.yaw;
            object.speed = moved.speed;
            object.moves += 1;
            object.moved_at = Some(Instant::now());
            self.sight(moved.oid);
            return Ok(());
        }
        match message.cmd_crc {
            CmdStartScene::CRC => {
                let start = CmdStartScene::from_message(message).map_err(wire)?;
                self.objects.clear();
                self.pages.clear();
                self.menus.clear();
                self.ready = false;
                self.scene_ready_sent = false;
                self.scenes_started += 1;
                if !start.disable_world_snapshot {
                    let cells = self.snapshot_cells.iter().map(|(&oid, &number)| {
                        let cell = ClientObject {
                            object_type: ObjectType::CELL,
                            cell_number: Some(number),
                            complete: true,
                            ..Default::default()
                        };
                        (oid, cell)
                    });
                    self.objects.extend(cells);
                }
                self.scene = Some(ClientScene {
                    terrain: start.scene_name,
                    player_oid: start.player_oid,
                    player_template: start.player_template,
                    start_position: start.start_position,
                    start_yaw: start.start_yaw,
                    time_seconds: start.time_seconds as u32,
                });
            }
            CmdSceneReady::CRC => {
                if !self.has_own_character() {
                    return Err("the server considers an unfinished scene loaded".into());
                }
                self.ready = true;
            }
            SceneCreateObjectByCrc::CRC => {
                let create = SceneCreateObjectByCrc::from_message(message).map_err(wire)?;
                if !self.templates.contains(&create.template_crc) {
                    return Err(format!("unknown template {:#010x}", create.template_crc));
                }
                let object = ClientObject {
                    template_crc: create.template_crc,
                    position: create.position,
                    yaw: create.rotation.yaw(),
                    rotation: create.rotation,
                    ..Default::default()
                };
                if self.objects.insert(create.oid, object).is_some() {
                    return Err(format!("object {:#x} created twice", create.oid));
                }
            }
            UpdateContainmentMessage::CRC => {
                let contain = UpdateContainmentMessage::from_message(message).map_err(wire)?;
                self.object(contain.container)?;
                let object = self.object(contain.oid)?;
                object.container = Some(contain.container);
                object.arrangement = Some(contain.arrangement);
                self.maybe_send_scene_ready(replies);
            }
            BaselinesMessage::CRC => {
                let baseline = BaselinesMessage::from_message(message).map_err(wire)?;
                let object = self.object(baseline.oid)?;
                object.apply_baseline::<D>(&baseline).map_err(wire)?;
            }
            DeltasMessage::CRC => {
                let delta = DeltasMessage::from_message(message).map_err(wire)?;
                let object = self.object(delta.oid)?;
                if let Some((field, changes, item, value)) = delta.item_of::<Creo6, i32>() {
                    return object.set_attribute::<D>(field, changes, item, value);
                }
                if object.set_gauge(&delta) {
                    return Ok(());
                }
                match delta.value_of::<Creo3, u8>(Creo3::POSTURE) {
                    Some(posture) => object.posture = posture_from_wire(posture),
                    None => return Err("unexpected delta".into()),
                }
            }
            SceneEndBaselines::CRC => {
                let oid = SceneEndBaselines::from_message(message).map_err(wire)?.oid;
                let own = oid == self.own_oid();
                let templates = std::mem::take(&mut self.templates);
                let result = self.object(oid).map(|object| {
                    object.complete = true;
                    if !own {
                        object.build_outfit(&templates);
                    }
                });
                self.templates = templates;
                result?;
                if self.objects[&oid].object_type == ObjectType::CREATURE {
                    self.sight(oid);
                }
                self.maybe_send_scene_ready(replies);
            }
            SceneDestroyObject::CRC => {
                let oid = SceneDestroyObject::from_message(message).map_err(wire)?.oid;
                self.object(oid)?;
                self.destroy(oid);
            }
            ShipUpdateTransformMessage::CRC => {
                let moved = ShipUpdateTransformMessage::from_message(message).map_err(wire)?;
                let own = self.own_ship().map(|(oid, _)| oid);
                let (oid, ship) = self.ship_by_id(moved.ship_id)?;
                if own == Some(oid) {
                    return Err("the client does not let the server fly its own ship".into());
                }
                let rotation = moved.rotation.unpack().ok_or("a ship without a rotation")?;
                let Vector3 { x, y, z } = moved.position.unpack();
                ship.position = [x, y, z];
                ship.yaw = Quat::from(rotation).yaw();
                ship.rotation = rotation.into();
                let Vector3 { x, y, z } = moved.velocity.unpack();
                ship.velocity = [x, y, z];
                ship.moves += 1;
                ship.moved_at = Some(Instant::now());
            }
            CreateProjectileMessage::CRC => {
                let shot = CreateProjectileMessage::from_message(message).map_err(wire)?;
                let (oid, ship) = self.ship_by_id(shot.ship_id)?;
                let slot = FIRST_WEAPON_SLOT + i32::from(shot.weapon_index);
                let weapon = *ship
                    .components
                    .get(&slot)
                    .ok_or("a shot without a weapon")?;
                let direction = shot.direction.unpack().normalized();
                self.shots.push(SeenShot {
                    at: Instant::now(),
                    ship: oid,
                    weapon,
                    start: shot.start.unpack(),
                    direction: direction.ok_or("a shot without a direction")?,
                });
            }
            ObjControllerMessage::CRC => {
                let message = ObjControllerMessage::from_message(message).map_err(wire)?;
                self.control::<D>(message, replies)?;
            }
            SuiCreatePageMessage::CRC => {
                let page = SuiCreatePageMessage::from_message(message).map_err(wire)?;
                self.pages.insert(page.page_id, OpenPage::build(&page));
            }
            SuiForceClosePage::CRC => {
                let close = SuiForceClosePage::from_message(message).map_err(wire)?;
                self.pages.remove(&close.page_id);
            }
            ChatSystemMessage::CRC => {
                let system = ChatSystemMessage::from_message(message).map_err(wire)?;
                self.system_messages.push(system.message.0);
            }
            PlayMusicMessage::CRC => {
                let played = PlayMusicMessage::from_message(message).map_err(wire)?;
                if played.source != 0 {
                    self.object(played.source)?;
                }
                self.sounds.push(HeardSound {
                    at: Instant::now(),
                    source: played.source,
                    sound: played.sound,
                });
            }
            PlayClientEffectObjectMessage::CRC => {
                let played = PlayClientEffectObjectMessage::from_message(message).map_err(wire)?;
                self.object(played.oid)?;
                self.effects.push(SeenEffect {
                    at: Instant::now(),
                    effect: played.effect,
                    source: Some(played.oid),
                    place: self.place_of(played.oid).unwrap_or_default(),
                });
            }
            PlayClientEffectLocMessage::CRC => {
                let played = PlayClientEffectLocMessage::from_message(message).map_err(wire)?;
                let terrain = self.scene.as_ref().map(|scene| scene.terrain.as_str());
                if terrain != Some(format!("terrain/{}.trn", played.planet).as_str()) {
                    return Err(format!("an effect on another planet, {}", played.planet));
                }
                let cell = match played.cell {
                    0 => 0,
                    oid => {
                        self.object(oid)?;
                        let cell = self.cell_of(oid);
                        cell.ok_or("an effect in an object that is not a cell")?
                    }
                };
                self.effects.push(SeenEffect {
                    at: Instant::now(),
                    effect: played.effect,
                    source: None,
                    place: Place::new(cell, played.x, played.y, played.z),
                });
            }
            ErrorMessage::CRC => {
                let error = ErrorMessage::from_message(message).map_err(wire)?;
                self.errors.push(error.description);
            }
            other => return Err(format!("unknown message {other:#010x}")),
        }
        Ok(())
    }

    fn control<D: ClientDialect>(
        &mut self,
        message: ObjControllerMessage,
        replies: &mut Vec<GameMessage>,
    ) -> Result<(), String> {
        let at = Instant::now();
        let own = self.own_oid();
        let own_ship = self.own_ship().map(|(oid, _)| oid);
        let object = self.object(message.oid)?;
        match message.data {
            ControllerData::Transform(teleport) if message.oid == own => {
                object.container = teleport.parent;
                object.position = teleport.position;
                object.yaw = teleport.rotation.yaw();
                let place = self.own_place().unwrap_or_default();
                self.corrections.push(Correction { at, place });
                let ack = ControllerData::TeleportAck {
                    sequence: teleport.sequence,
                };
                replies.push(ObjControllerMessage::from_client(own, ack).to_message());
            }
            ControllerData::Transform(teleport) if own_ship == Some(message.oid) => {
                // As the game client does: whichever way it flew, the ship stands still.
                object.position = teleport.position;
                object.rotation = teleport.rotation;
                object.yaw = teleport.rotation.yaw();
                object.velocity = [0.0; 3];
                let pose = object.pose();
                self.placements.push(pose);
                let ack = ControllerData::TeleportAck {
                    sequence: teleport.sequence,
                };
                replies.push(ObjControllerMessage::from_client(message.oid, ack).to_message());
            }
            ControllerData::SetPosture { posture, .. } => {
                object.posture = posture_from_wire(posture);
            }
            ControllerData::SpatialChatReceive(chat) => {
                self.object(chat.source)?;
                self.chat.push(HeardChat {
                    at,
                    source: chat.source,
                    speaker: chat.source_name.0,
                    text: chat.text.0,
                });
            }
            ControllerData::SocialReceive(social) => {
                self.object(social.source)?;
                let emote = emote_name(D::EMOTES, social.social_type)
                    .ok_or_else(|| format!("unknown emote {}", social.social_type))?;
                self.emotes.push(SeenEmote {
                    at,
                    source: social.source,
                    target: social.target,
                    emote: emote.into(),
                });
            }
            ControllerData::Animate(action) => self.animations.push(SeenAnimation {
                at,
                source: message.oid,
                action,
            }),
            ControllerData::ObjectMenuResponse(menu) if message.oid == own => {
                self.object(menu.target)?;
                self.menus.insert(menu.target, menu.items);
            }
            ControllerData::CommandQueueRemove(_) => {}
            other => return Err(format!("unexpected controller message {other:?}")),
        }
        Ok(())
    }
}

impl ClientObject {
    /// The first line of the object name.
    pub fn character_name(&self) -> &str {
        self.name.lines().next().unwrap_or_default()
    }

    /// The rotation and the velocity of a ship as `sg.shared.capability.flight.v1` has them.
    pub fn pose(&self) -> FlightPose {
        let vector = |[x, y, z]: [f32; 3]| Some(Vector3 { x, y, z });
        FlightPose {
            position: vector(self.position),
            rotation: Some(self.rotation.into()),
            velocity: vector(self.velocity),
            throttle: 0.0,
        }
    }

    /// Takes in a change of what a ship shows of its state. Returns whether it was one.
    fn set_gauge(&mut self, delta: &DeltasMessage) -> bool {
        let Gauges {
            hull,
            shield_front,
            shield_back,
        } = &mut self.gauges;
        let shared = [
            ("hull", &mut hull.0),
            ("hull_max", &mut hull.1),
            ("shield_front_max", &mut shield_front.1),
            ("shield_back_max", &mut shield_back.1),
        ];
        for (field, gauge) in shared {
            let index = Ship3::index_of(field).expect("a field of ships");
            if let Some(value) = delta.value_of::<Ship3, f32>(index) {
                *gauge = value;
                return true;
            }
        }
        let current = [
            ("shield_front", &mut shield_front.0),
            ("shield_back", &mut shield_back.0),
        ];
        for (field, gauge) in current {
            let index = Ship6::index_of(field).expect("a field of ships");
            if let Some(value) = delta.value_of::<Ship6, f32>(index) {
                *gauge = value;
                return true;
            }
        }
        false
    }

    fn set_attribute<D: ClientDialect>(
        &mut self,
        field: u16,
        changes: u32,
        item: u16,
        value: i32,
    ) -> Result<(), String> {
        let seen = self.attribute_changes.entry(field).or_default();
        *seen += 1;
        if *seen != changes {
            return Err(format!(
                "change {changes} of an attribute instead of {seen}"
            ));
        }
        let (current, maximum) = D::attribute_fields().ok_or("the client has no attributes")?;
        let attributes = match field {
            _ if field == current => &mut self.attributes,
            _ if field == maximum => &mut self.max_attributes,
            _ => return Err(format!("field {field} has no attributes")),
        };
        attributes.insert(item, value);
        Ok(())
    }

    fn apply_baseline<D: ClientDialect>(
        &mut self,
        baseline: &BaselinesMessage,
    ) -> Result<(), WireError> {
        self.object_type = baseline.object_type;
        match (baseline.object_type, baseline.package_id) {
            (ObjectType::CREATURE, Creo3::PACKAGE_ID) => {
                let shared = D::read_creature_shared(baseline)?;
                self.name = shared.name;
                self.appearance = shared.appearance;
                self.scale = shared.scale;
                self.posture = posture_from_wire(shared.posture);
            }
            (ObjectType::CREATURE, _) => {
                D::read_creature_baseline(baseline, &mut self.details)?;
                self.run_speed = self.details.run_speed;
            }
            (ObjectType::TANGIBLE, Tano3::PACKAGE_ID) => {
                let shared = D::read_tangible_shared(baseline)?;
                self.name = shared.name;
                self.appearance = shared.appearance;
            }
            (ObjectType::WEAPON, WeaponShared::PACKAGE_ID) => {
                let shared = D::read_weapon_shared(baseline)?;
                self.name = shared.name;
                self.appearance = shared.appearance;
            }
            (ObjectType::CELL, CellShared::PACKAGE_ID) => {
                let number = baseline.decode::<CellShared>()?.cell_number;
                self.cell_number = u32::try_from(number).ok();
            }
            (ObjectType::SHIP, Ship3::PACKAGE_ID) => {
                let shared = D::read_ship_shared(baseline)?;
                self.name = shared.name;
                self.gauges.hull = shared.gauges.hull;
                self.gauges.shield_front.1 = shared.gauges.shield_front.1;
                self.gauges.shield_back.1 = shared.gauges.shield_back.1;
            }
            (ObjectType::SHIP, Ship6::PACKAGE_ID) => {
                let shared = baseline.decode::<Ship6>()?;
                self.ship_id = shared.ship_id;
                self.components = shared.component_names.0.into_iter().collect();
                self.gauges.shield_front.0 = shared.shield_front;
                self.gauges.shield_back.0 = shared.shield_back;
            }
            (ObjectType::SHIP, Ship1::PACKAGE_ID) => {
                self.engine_speed = baseline.decode::<Ship1>()?.engine_speed;
            }
            (ObjectType::SHIP, _) => drop(baseline.decode::<Ship4>()?),
            (ObjectType::TANGIBLE, _) => drop(baseline.decode::<Tano6>()?),
            (ObjectType::WEAPON, _) => drop(baseline.decode::<WeaponSharedNp>()?),
            (ObjectType::CELL, _) => drop(baseline.decode::<CellSharedNp>()?),
            (ObjectType::BUILDING, BuildingShared::PACKAGE_ID) => {
                D::read_building_shared(baseline)?;
            }
            (ObjectType::BUILDING, _) => drop(baseline.decode::<BuildingSharedNp>()?),
            (ObjectType::PLAYER, Play3::PACKAGE_ID) => drop(baseline.decode::<Play3>()?),
            (ObjectType::PLAYER, Play6::PACKAGE_ID) => drop(baseline.decode::<Play6>()?),
            (ObjectType::PLAYER, Play8::PACKAGE_ID) => drop(baseline.decode::<Play8>()?),
            (ObjectType::PLAYER, _) => drop(baseline.decode::<Play9>()?),
            _ => return Err(WireError::Invalid("object type")),
        }
        Ok(())
    }

    /// `CreatureObject::endBaselines`: an unknown template ends the loop, so that item and all
    /// later ones are missing.
    fn build_outfit(&mut self, templates: &BTreeSet<u32>) {
        for item in &self.details.wearables {
            if !templates.contains(&item.template_crc) {
                self.outfit_abandoned = true;
                return;
            }
            self.built_outfit.push(WornItem {
                template_crc: item.template_crc,
                appearance: item.appearance.clone(),
            });
        }
    }
}

enum Action {
    Send(GameMessage),
    Disconnect,
}

/// A simulated game client. Dropping it makes the client vanish without a word, like a crash.
pub struct SimulatedClient<D> {
    actions: mpsc::UnboundedSender<Action>,
    world: watch::Sender<ClientWorld>,
    task: JoinHandle<()>,
    dialect: PhantomData<fn() -> D>,
}

impl<D: InstalledClient> SimulatedClient<D> {
    /// Starts logging in. Use [`wait_until`](Self::wait_until) to observe the outcome.
    pub async fn connect(login: ClientLogin) -> std::io::Result<Self> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        socket.connect(login.server).await?;
        let world = watch::Sender::new(ClientWorld {
            templates: D::TEMPLATES
                .iter()
                .map(|(crc, _)| *crc)
                .chain(login.custom_templates.iter().copied())
                .collect(),
            snapshot_cells: login.snapshot_cells.clone(),
            loads_slowly: login.loads_slowly,
            history_limit: login.history_limit,
            ..Default::default()
        });
        let (actions, queue) = mpsc::unbounded_channel();
        let task = tokio::spawn(run::<D>(socket, login, world.clone(), queue));
        Ok(Self {
            actions,
            world,
            task,
            dialect: PhantomData,
        })
    }

    /// Reports the scene as loaded, for a client that [loads slowly](ClientLogin::loading_slowly).
    ///
    /// # Panics
    ///
    /// If the server has not sent the client's own character yet.
    pub fn finish_loading(&self) {
        assert!(
            self.world().has_own_character(),
            "nothing to report as loaded"
        );
        self.send(CmdSceneReady {}.to_message());
    }

    /// Logs in and waits until the Shared Space is loaded.
    ///
    /// # Panics
    ///
    /// If that does not happen within a few seconds.
    pub async fn enter(login: ClientLogin) -> Self {
        let client = Self::connect(login).await.expect("a local UDP socket");
        client
            .wait_until("the scene is loaded", |world| world.ready)
            .await;
        client
    }

    /// The current state. Do not hold the guard across an `await`.
    pub fn world(&self) -> watch::Ref<'_, ClientWorld> {
        self.world.borrow()
    }

    /// Waits until `condition` holds and returns the state in which it did.
    ///
    /// # Panics
    ///
    /// If it does not hold within a few seconds.
    #[track_caller]
    pub fn wait_until(
        &self,
        what: &str,
        condition: impl Fn(&ClientWorld) -> bool,
    ) -> impl std::future::Future<Output = ClientWorld> {
        let mut updates = self.world.subscribe();
        let world = self.world.clone();
        let what = what.to_owned();
        let caller = std::panic::Location::caller();
        async move {
            let waited = tokio::time::timeout(PATIENCE, updates.wait_for(condition)).await;
            match waited {
                Ok(Ok(world)) => world.clone(),
                Ok(Err(_)) => panic!("{caller}: the client stopped before {what}"),
                Err(_) => panic!(
                    "{caller}: waited in vain until {what}; client state: {:#?}",
                    *world.borrow()
                ),
            }
        }
    }

    pub fn send(&self, message: GameMessage) {
        let _ = self.actions.send(Action::Send(message));
    }

    /// Says something in spatial chat.
    pub fn say(&self, text: &str) {
        self.enqueue(command::spatial_chat(text));
    }

    /// Performs an emote, at the character with object id `target` if given.
    ///
    /// # Panics
    ///
    /// If the client has no such emote.
    pub fn emote(&self, emote: &str, target: Option<u64>) {
        let number = social_type(D::EMOTES, emote).expect("a known emote");
        self.enqueue(command::social(target.unwrap_or(0), number));
    }

    /// # Panics
    ///
    /// If players cannot take `posture` on their own.
    pub fn take_posture(&self, posture: Posture) {
        let command = command_for_posture(posture).expect("a posture with a command");
        self.enqueue(command::posture(command));
    }

    /// Moves the character. As in the real client, the move shows at once and is corrected later.
    ///
    /// # Panics
    ///
    /// If the client's scene has no such cell.
    pub fn move_to(&self, place: Place, speed: f32) {
        let mut moved = None;
        self.world.send_modify(|world| {
            let own = world.own_oid();
            let parent = match place.cell {
                0 => None,
                number => Some(world.cell_oid(number).expect("a cell of the scene")),
            };
            world.move_sequence += 1;
            let transform = DataTransform {
                sequence: world.move_sequence,
                parent,
                rotation: Quat::from_yaw(place.yaw),
                position: place.position,
                speed,
                ..Default::default()
            };
            if let Some(object) = world.objects.get_mut(&own) {
                object.container = parent;
                object.position = place.position;
                object.yaw = place.yaw;
            }
            moved = Some((own, transform));
        });
        if let Some((own, transform)) = moved {
            self.control(own, ControllerData::Transform(transform));
        }
    }

    /// Flies the client's own ship. As in the real client, that shows at once and is corrected later.
    ///
    /// # Panics
    ///
    /// If the client has no ship.
    pub fn fly(&self, position: Vector3, rotation: Rotation, velocity: Vector3) {
        self.world.send_modify(|world| {
            let (oid, _) = world.own_ship().expect("a ship to fly");
            let ship = world.objects.get_mut(&oid).expect("found above");
            ship.position = [position.x, position.y, position.z];
            ship.rotation = rotation.into();
            ship.yaw = ship.rotation.yaw();
            ship.velocity = [velocity.x, velocity.y, velocity.z];
        });
        let moved = ShipUpdateTransformMessage {
            rotation: PackedRotation::pack(rotation),
            position: PackedPosition::pack(position),
            velocity: PackedVelocity::pack(velocity),
            ..Default::default()
        };
        self.send(moved.to_message());
    }

    /// Fires a weapon of the client's own ship.
    ///
    /// # Panics
    ///
    /// If the client has no ship with such a weapon.
    pub fn fire(&self, weapon_index: i8, direction: Vector3) {
        let start = {
            let world = self.world();
            let (_, ship) = world.own_ship().expect("a ship to fire from");
            let slot = FIRST_WEAPON_SLOT + i32::from(weapon_index);
            assert!(ship.components.contains_key(&slot), "no such weapon");
            let [x, y, z] = ship.position;
            Vector3 { x, y, z }
        };
        let shot = CreateProjectileMessage {
            weapon_index,
            targeted_component: NO_COMPONENT,
            start: PackedPosition::pack(start),
            direction: CreateProjectileMessage::pack_direction(direction),
            ..Default::default()
        };
        self.send(shot.to_message());
    }

    /// Walks along `path` at `speed`, sending an update every `interval`.
    ///
    /// The character changes cell when it reaches a waypoint, so a portal needs a waypoint close by
    /// on each side.
    pub async fn walk(&self, path: &[Place], speed: f32, interval: Duration) {
        let mut ticks = tokio::time::interval(interval);
        ticks.tick().await;
        let stride = speed * interval.as_secs_f32();
        for goal in path {
            let from = self.world().own_place().expect("a character in a scene");
            let steps = (from.distance(goal) / stride).ceil().max(1.0) as u32;
            let [dx, _, dz] = [0, 1, 2].map(|axis| goal.position[axis] - from.position[axis]);
            let yaw = dx.atan2(dz);
            for step in 1..=steps {
                let place = if step == steps {
                    Place { yaw, ..*goal }
                } else {
                    let part = step as f32 / steps as f32;
                    Place {
                        cell: from.cell,
                        position: [0, 1, 2].map(|axis| {
                            let start = from.position[axis];
                            start + (goal.position[axis] - start) * part
                        }),
                        yaw,
                    }
                };
                self.move_to(place, speed);
                ticks.tick().await;
            }
        }
    }

    /// Answers an open page and closes it.
    ///
    /// # Panics
    ///
    /// If the page is not open or did not subscribe to `button`.
    pub fn answer_page(&self, page_id: i32, button: SuiButton, selected: Option<u32>, text: &str) {
        let mut answer = None;
        self.world.send_modify(|world| {
            answer = world
                .pages
                .remove(&page_id)
                .and_then(|page| page.answer(button, selected, text));
        });
        self.send(
            answer
                .expect("an open page that expects an answer")
                .to_message(),
        );
    }

    /// Uses an object as a double click does: asks the server for its radial menu, chooses the first
    /// item to use it, and returns what that is called.
    ///
    /// # Panics
    ///
    /// If the server does not offer to use it.
    #[track_caller]
    pub fn use_object(&self, oid: u64) -> impl std::future::Future<Output = String> + '_ {
        let mut own = 0;
        self.world.send_modify(|world| {
            own = world.own_oid();
            world.menus.remove(&oid);
        });
        let request = ObjectMenu {
            target: oid,
            requestor: own,
            items: Vec::new(),
            sequence: 1,
        };
        self.control(own, ControllerData::ObjectMenuRequest(request));
        let answered = self.wait_until("the server answers the radial menu", move |world| {
            world.menus.contains_key(&oid)
        });
        async move {
            let world = answered.await;
            let mut items = world.menus[&oid].iter();
            let item = items
                .find(|item| item.item_type == ObjectMenuItem::USE)
                .expect("an object that can be used");
            let chosen = ObjectMenuSelectMessage {
                target: oid,
                item_type: item.item_type,
            };
            self.send(chosen.to_message());
            item.label.0.clone()
        }
    }

    /// Leaves the game in an orderly way.
    pub fn log_out(&self) {
        self.send(LogoutMessage {}.to_message());
    }

    /// Closes the connection, as the client does on exit.
    pub fn disconnect(&self) {
        let _ = self.actions.send(Action::Disconnect);
    }

    /// Uses a command of the galaxy at an object, or at nothing with 0. `params` is what the player
    /// typed after it.
    pub fn use_command(&self, command: &str, target: u64, params: &str) {
        self.enqueue(CommandQueueEnqueue {
            command: swg_crc32_normalized(command),
            target,
            params: params.into(),
            ..Default::default()
        });
    }

    fn enqueue(&self, command: CommandQueueEnqueue) {
        let own = self.world().own_oid();
        self.control(own, ControllerData::CommandQueueEnqueue(command));
    }

    fn control(&self, oid: u64, data: ControllerData) {
        self.send(ObjControllerMessage::from_client(oid, data).to_message());
    }
}

impl<D> Drop for SimulatedClient<D> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run<D: InstalledClient>(
    socket: UdpSocket,
    login: ClientLogin,
    world: watch::Sender<ClientWorld>,
    mut actions: mpsc::UnboundedReceiver<Action>,
) {
    let mut buffer = vec![0; 2048];
    let Some(codec) = handshake(&socket, &mut buffer).await else {
        world.send_modify(|world| world.disconnected = true);
        return;
    };
    let mut session = ReliableSession::new(codec, Instant::now());
    let hello = ClientIdMsg {
        token: login.token,
        version: login
            .version
            .unwrap_or_else(|| D::NETWORK_VERSION_ID.to_owned()),
        ..Default::default()
    };
    session.send(&hello.to_message());

    let mut tick = tokio::time::interval(TICK);
    while !session.is_closed() {
        for datagram in session.poll(Instant::now()) {
            let _ = socket.send(&datagram).await;
        }
        tokio::select! {
            received = socket.recv(&mut buffer) => {
                let Ok(len) = received else {
                    continue;
                };
                for message in session.receive(&buffer[..len], Instant::now()) {
                    if message.cmd_crc == ClientPermissionsMessage::CRC {
                        let permissions = read_permissions::<D>(&message);
                        if permissions.as_ref().is_ok_and(|allowed| allowed.can_login) {
                            let select = SelectCharacter {
                                character_oid: login.character_oid,
                            };
                            session.send(&select.to_message());
                        }
                        world.send_modify(|world| match permissions {
                            Ok(permissions) => world.permissions = Some(permissions),
                            Err(fault) => world.faults.push(fault),
                        });
                        continue;
                    }
                    let mut replies = Vec::new();
                    world.send_modify(|world| replies = world.receive::<D>(&message));
                    for reply in replies {
                        session.send(&reply);
                    }
                }
            }
            action = actions.recv() => match action {
                Some(Action::Send(message)) => session.send(&message),
                Some(Action::Disconnect) => {
                    for datagram in session.disconnect() {
                        let _ = socket.send(&datagram).await;
                    }
                }
                None => return,
            },
            _ = tick.tick() => {}
        }
    }
    world.send_modify(|world| {
        world.disconnected = true;
        world.scene = None;
        world.objects.clear();
        world.pages.clear();
    });
}

/// Reads the answer to the login, which must be exactly what this client version expects.
fn read_permissions<D: ClientDialect>(message: &GameMessage) -> Result<ClientPermissions, String> {
    let permissions = D::decode_permissions(message).map_err(|error| error.to_string())?;
    if D::encode_permissions(&permissions) != *message {
        return Err(format!("irregular permissions message {message:?}"));
    }
    Ok(permissions)
}

/// Opens the SOE session, repeating the request until the server confirms it.
async fn handshake(socket: &UdpSocket, buffer: &mut [u8]) -> Option<SoeSessionCodec> {
    let conn_id = u32::from(socket.local_addr().ok()?.port());
    let connect = SoePacket::connect(conn_id).encode_inner().ok()?;
    for _ in 0..PATIENCE.as_millis() / CONNECT_RETRY.as_millis() {
        let _ = socket.send(&connect).await;
        let received = tokio::time::timeout(CONNECT_RETRY, socket.recv(buffer)).await;
        if let Ok(Ok(len)) = received {
            let confirm = SoePacket::decode_inner(&buffer[..len]).ok()?;
            let codec = SoeSessionCodec::from_confirm(&confirm).ok()?;
            debug_assert!(codec.max_packet_size <= DEFAULT_MAX_PACKET_SIZE);
            return (codec.conn_id == conn_id).then_some(codec);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::{ObjectTransform, SharedCreatureFields};

    fn fresh_world() -> ClientWorld {
        ClientWorld {
            templates: Restoration::TEMPLATES.iter().map(|(crc, _)| *crc).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_history_limit_keeps_the_latest_sightings_and_no_more() {
        const PROXIES: u64 = 48;
        const STEPS: u16 = 50;
        let sightings_with = |history_limit| {
            let mut world = ClientWorld {
                history_limit,
                ..fresh_world()
            };
            let proxies = (1..=PROXIES).map(|oid| (oid, ClientObject::default()));
            world.objects.extend(proxies);
            for step in 1..=STEPS {
                for oid in 1..=PROXIES {
                    let moved = Restoration::encode_transform(&ObjectTransform {
                        oid,
                        cell_oid: None,
                        position: [step.into(), 0.0, 0.0],
                        yaw: 0.0,
                        speed: 1.0,
                        sequence: step.into(),
                    });
                    world.receive::<Restoration>(&moved);
                }
            }
            assert!(world.faults.is_empty());
            world.sightings
        };
        let all = sightings_with(None);
        assert_eq!(all.len(), PROXIES as usize * STEPS as usize);
        assert_eq!(sightings_with(Some(10)), all[all.len() - 10..]);
        assert!(sightings_with(Some(0)).is_empty());
    }

    #[test]
    fn scene_ready_waits_for_completed_play_object_in_ghost_slot_4() {
        let mut world = fresh_world();
        let creature_oid = 100;
        let player_oid = 101;
        let species = "object/creature/player/shared_human_male.iff";
        let player_tpl = "object/player/shared_player.iff";

        assert!(world
            .receive::<Restoration>(
                &CmdStartScene {
                    disable_world_snapshot: true,
                    player_oid: creature_oid,
                    scene_name: "terrain/tatooine.trn".into(),
                    player_template: species.into(),
                    ..Default::default()
                }
                .to_message()
            )
            .is_empty());

        // Create and complete the creature alone (no PLAY object yet).
        assert!(world
            .receive::<Restoration>(
                &SceneCreateObjectByCrc {
                    oid: creature_oid,
                    template_crc: Restoration::template(species),
                    ..Default::default()
                }
                .to_message()
            )
            .is_empty());
        assert!(world
            .receive::<Restoration>(
                &Restoration::creature_shared_baseline(
                    creature_oid,
                    &SharedCreatureFields {
                        name: "HAN".into(),
                        appearance: String::new(),
                        posture: 0,
                        scale: 1.0,
                    },
                )
                .to_message()
            )
            .is_empty());
        let replies =
            world.receive::<Restoration>(&SceneEndBaselines { oid: creature_oid }.to_message());
        assert!(
            replies.is_empty(),
            "must not send CmdSceneReady without PLAY"
        );
        assert!(!world.has_player_object());
        assert!(!world.has_own_character());

        // Create PLAY in wrong arrangement slots (0 and -1) and end its baselines.
        assert!(world
            .receive::<Restoration>(
                &SceneCreateObjectByCrc {
                    oid: player_oid,
                    template_crc: Restoration::template(player_tpl),
                    ..Default::default()
                }
                .to_message()
            )
            .is_empty());
        assert!(world
            .receive::<Restoration>(&Play3::default().baseline(player_oid).to_message())
            .is_empty());
        for wrong_slot in [-1, 0, 3] {
            let replies = world.receive::<Restoration>(
                &UpdateContainmentMessage {
                    oid: player_oid,
                    container: creature_oid,
                    arrangement: wrong_slot,
                }
                .to_message(),
            );
            assert!(
                replies.is_empty(),
                "must not send CmdSceneReady for wrong slot {wrong_slot}"
            );
        }
        let replies =
            world.receive::<Restoration>(&SceneEndBaselines { oid: player_oid }.to_message());
        assert!(
            replies.is_empty(),
            "completed PLAY in wrong slot must not trigger CmdSceneReady"
        );
        assert!(!world.has_player_object());
        assert!(!world.has_own_character());

        // Placing the completed PLAY into slot 4 (ghost) triggers CmdSceneReady exactly once.
        let replies = world.receive::<Restoration>(
            &UpdateContainmentMessage {
                oid: player_oid,
                container: creature_oid,
                arrangement: GHOST_SLOT_ARRANGEMENT,
            }
            .to_message(),
        );
        assert_eq!(replies, [CmdSceneReady {}.to_message()]);
        assert!(world.has_player_object());
        assert!(world.has_own_character());
        assert!(world.faults.is_empty());

        // Redundant containment update does not send a duplicate CmdSceneReady.
        let again = world.receive::<Restoration>(
            &UpdateContainmentMessage {
                oid: player_oid,
                container: creature_oid,
                arrangement: GHOST_SLOT_ARRANGEMENT,
            }
            .to_message(),
        );
        assert!(again.is_empty());
    }
}
