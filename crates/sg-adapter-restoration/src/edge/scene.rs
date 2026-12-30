//! The game messages that build a Shared Space on a client.

use std::collections::BTreeMap;
use std::time::Duration;

use sg_adapter_common::content_catalog::classic_templates::{
    BUILDING_TATOOINE_CANTINA, CELL_GENERIC, TERRAIN_TATOOINE,
};
use sg_adapter_common::entry::ReturnCheckpoint;
use sg_adapter_common::soe_udp::{swg_crc32_normalized, GameMessage};
use sg_collision::Placement;
use sg_modules::AssetPackId;
use sg_proto::{ClientSupport, Rotation, SceneDescriptor, ScenePerformance, Transform};

use crate::dialect::{
    CharacterSheet, ClientDialect, CreatureDetails, Gauges, ObjectTransform, SharedCreatureFields,
    SharedShipFields, SharedTangibleFields,
};
use crate::oid::{self, VisitorOids};
use crate::presentation::{ObjectForm, PresentedCharacter, PresentedObject, Presenter};
use crate::ship;
use crate::social::posture_to_wire;
use crate::wire::{
    BaselinesMessage, BuildingSharedNp, CellShared, CellSharedNp, CmdSceneReady, CmdStartScene,
    ControllerData, DataTransform, DeltaMap, GameWire, ObjControllerMessage, Package, Play3, Play6,
    Play8, Play9, PlayClientEffectLocMessage, PlayClientEffectObjectMessage, PlayMusicMessage,
    Quat, SceneCreateObjectByCrc, SceneEndBaselines, Ship1, Ship4, Ship6, Tano6,
    UpdateContainmentMessage, Vec3, WeaponSharedNp, WearableEntry, FIRST_WEAPON_SLOT,
};

const PLAYER_TEMPLATE: &str = "object/player/shared_player.iff";
/// Containment without a slot, as in a cell or a building.
const NO_SLOT: i32 = -1;
/// Every SWG object prepends the 4 `"anything"` slots from `slot_definitions.mif` (`anythingNoMod1`,
/// `anythingNoMod2`, `anythingCanMod1`, `anythingCanMod2`) before template-defined arrangements.
/// Thus `ghost` (`arrangement_player_object.mif`) and the first arrangement of single-arrangement
/// classic wearables occupy arrangement index `4`.
const FIRST_TEMPLATE_ARRANGEMENT: i32 = 4;
/// The arrangement that puts a player into the `ship_pilot` slot. It is the 13th in the template of
/// players, behind those for the back of a mount.
pub(crate) const PILOT_ARRANGEMENT: i32 = FIRST_TEMPLATE_ARRANGEMENT + 12;
/// How much of its speed a ship gains and loses in a second.
const ENGINE_ACCELERATION: f32 = 0.5;
const ENGINE_DECELERATION: f32 = 0.35;
/// How fast ships turn, in radians per second, and how fast they get there. These are the numbers of
/// the client's own test ship.
const TURN_RATE: f32 = 70.0 * (std::f32::consts::PI / 180.0);
const ROLL_RATE: f32 = 192.0 * (std::f32::consts::PI / 180.0);
const TURN_ACCELERATION: f32 = 133.0 * (std::f32::consts::PI / 180.0);
/// Seconds between two shots of a weapon, as the client itself keeps to it. Scripts can be stricter.
const REFIRE_SECONDS: f32 = 0.25;

/// A cell of a building.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneCell {
    /// The cell's number in the Shared Space.
    pub number: u32,
    pub label: String,
}

/// A building of a Shared Space.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildingLayout {
    /// The shared object template.
    pub template: String,
    /// Where it stands in the world.
    pub position: Vec3,
    pub yaw: f32,
    /// How much higher the numbers of its cells are in the Shared Space than in the building itself.
    /// It is 0 if there is no other building.
    pub cell_offset: u32,
    pub cells: Vec<SceneCell>,
}

impl BuildingLayout {
    fn placement(&self) -> Placement {
        let [x, y, z] = self.position;
        Placement {
            position: sg_collision::Vec3 { x, y, z },
            yaw: self.yaw,
        }
    }
}

/// A piece of scenery that stands in a cell and never moves, such as a table.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneProp {
    /// The shared object template of a tangible object. Every client must ship it.
    pub template: String,
    pub cell: u32,
    pub position: Vec3,
    pub yaw: f32,
}

/// A ship as a client gets it.
pub(super) struct ShipView {
    pub oid: u64,
    pub ship_id: u16,
    pub looks: PresentedObject,
    /// CRCs of components by chassis slot.
    pub components: Vec<(i32, u32)>,
    pub gauges: Gauges,
    pub position: Vec3,
    pub rotation: Rotation,
    /// The fastest it flies, in metres per second.
    pub speed: f32,
}

impl ShipView {
    /// How many weapons the client shows on it.
    pub fn weapons(&self) -> u32 {
        let slots = self.components.iter().map(|(slot, _)| *slot);
        slots.filter(|slot| *slot >= FIRST_WEAPON_SLOT).count() as u32
    }
}

/// The scene a client loads for a Shared Space.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneLayout {
    pub terrain: String,
    /// What positions in cell 0, which is the world itself, are relative to.
    pub origin: Vec3,
    /// None for a Shared Space in the open.
    pub buildings: Vec<BuildingLayout>,
    /// Whether the client loads the buildings of its own world around the Shared Space.
    pub world_snapshot: bool,
    /// The scene's clock as the client enters. It decides on day or night.
    pub time_seconds: u32,
    pub props: Vec<SceneProp>,
    /// Effects that play once, such as fireworks. They are launched in turn, over and over.
    pub effects: Vec<SceneProp>,
    pub effect_interval: Duration,
    /// Animation moods of characters by display name, as in "npc_sitting_chair".
    pub moods: BTreeMap<String, String>,
    /// What characters know, by display name.
    pub sheets: BTreeMap<String, CharacterSheet>,
    /// Run speed the client predicts with. It must not exceed the Shared Core's limit, or every
    /// run would be corrected.
    pub run_speed: f32,
}

impl SceneLayout {
    /// The Tatooine cantina of `sg.shared.assets.classic_base.v1`.
    pub fn classic_cantina() -> Self {
        let cell = |number, label: &str| SceneCell {
            number,
            label: label.into(),
        };
        Self {
            terrain: TERRAIN_TATOOINE.into(),
            origin: [0.0; 3],
            buildings: vec![BuildingLayout {
                template: BUILDING_TATOOINE_CANTINA.into(),
                cells: vec![cell(1, "foyer"), cell(2, "cantina")],
                ..Default::default()
            }],
            world_snapshot: false,
            time_seconds: 0,
            props: Vec::new(),
            effects: Vec::new(),
            effect_interval: Duration::from_secs(1),
            moods: BTreeMap::new(),
            sheets: BTreeMap::new(),
            run_speed: 5.876,
        }
    }

    /// The scene of a Shared Space that brings its own world, on clients that `presenter` speaks for
    /// and that support what `client` says.
    /// What a Shared Core does not know, such as the moods of characters, is as in `self`. `None` if
    /// the Shared Space is as the galaxy has configured it. The error says what clients lack.
    pub(super) fn for_scene(
        &self,
        scene: &SceneDescriptor,
        presenter: &Presenter,
        client: &ClientSupport,
    ) -> Result<Option<Self>, String> {
        let Some(world) = &scene.world else {
            return Ok(None);
        };
        let terrain = presenter.present_terrain(world, client);
        let terrain = terrain.ok_or_else(|| {
            let (path, pack) = (&world.terrain_path, &world.asset_pack_id);
            format!("the game client does not have the terrain `{path}` of `{pack}`")
        })?;
        let mut buildings = Vec::new();
        for building in &scene.buildings {
            let pack = AssetPackId::from(building.asset_pack_id.as_str());
            let template = presenter.present_building(&pack, &building.template_path);
            let template = template.ok_or_else(|| {
                let path = &building.template_path;
                format!("the game client does not have the building `{path}` of `{pack}`")
            })?;
            let numbers = building.first_cell..building.first_cell + building.cell_count;
            let cells: Vec<SceneCell> = scene
                .cells
                .iter()
                .filter(|cell| numbers.contains(&cell.cell_id))
                .map(|cell| SceneCell {
                    number: cell.cell_id,
                    label: cell.name.clone(),
                })
                .collect();
            if cells.len() != numbers.len() || building.first_cell == 0 {
                return Err("the Shared Space does not name the cells of its buildings".into());
            }
            let place = building.transform.unwrap_or_default();
            buildings.push(BuildingLayout {
                template: template.path,
                position: [place.x, place.y, place.z],
                yaw: place.yaw,
                cell_offset: building.first_cell - 1,
                cells,
            });
        }
        Ok(Some(Self {
            terrain,
            origin: [0.0; 3],
            buildings,
            // The scene says what is in its world, whatever clients would load by themselves.
            world_snapshot: false,
            time_seconds: world.clock_seconds(),
            props: Vec::new(),
            effects: Vec::new(),
            ..self.clone()
        }))
    }

    /// Whether clients take the scene for one in space, which goes by its name.
    pub(super) fn is_space(&self) -> bool {
        planet_of(&self.terrain).starts_with("space_")
    }

    fn building_of(&self, cell: u32) -> Option<&BuildingLayout> {
        let mut buildings = self.buildings.iter();
        buildings.find(|building| building.cells.iter().any(|known| known.number == cell))
    }

    /// Where a transform is in the world, and what it faces there.
    fn in_world(&self, transform: &Transform) -> (Vec3, f32) {
        let Transform { x, y, z, yaw, .. } = *transform;
        match self.building_of(transform.cell_id) {
            Some(building) => {
                let place = building.placement();
                let position = place.to_map(sg_collision::Vec3 { x, y, z });
                ([position.x, position.y, position.z], place.yaw + yaw)
            }
            None => {
                let [origin_x, origin_y, origin_z] = self.origin;
                ([origin_x + x, origin_y + y, origin_z + z], yaw)
            }
        }
    }

    /// Where a client places an object: inside a cell, or in the world for cells it lacks.
    fn placement(&self, transform: &Transform) -> (Option<u64>, Vec3) {
        if self.building_of(transform.cell_id).is_some() {
            let position = [transform.x, transform.y, transform.z];
            (Some(oid::cell(transform.cell_id)), position)
        } else {
            (None, self.in_world(transform).0)
        }
    }

    /// Translates a client's own movement. `None` if it names an object that is not a cell here.
    pub(super) fn from_client(&self, moved: &DataTransform) -> Option<Transform> {
        let (cell_id, [x, y, z]) = match moved.parent {
            Some(parent) => {
                let mut cells = self.buildings.iter().flat_map(|building| &building.cells);
                let cell = cells.find(|cell| oid::cell(cell.number) == parent)?;
                (cell.number, moved.position)
            }
            None => {
                let [x, y, z] = moved.position;
                let [origin_x, origin_y, origin_z] = self.origin;
                (0, [x - origin_x, y - origin_y, z - origin_z])
            }
        };
        Some(Transform {
            cell_id,
            x,
            y,
            z,
            yaw: moved.rotation.yaw(),
        })
    }

    /// Moves the client's own character, which it otherwise controls itself.
    pub(super) fn teleport(&self, transform: &Transform, sequence: i32) -> DataTransform {
        let (parent, position) = self.placement(transform);
        DataTransform {
            sequence,
            parent,
            rotation: Quat::from_yaw(transform.yaw),
            position,
            ..Default::default()
        }
    }

    pub(super) fn moved<D: ClientDialect>(
        &self,
        oid: u64,
        transform: &Transform,
        speed: f32,
        sequence: i32,
    ) -> GameMessage {
        let (cell_oid, position) = self.placement(transform);
        D::encode_transform(&ObjectTransform {
            oid,
            cell_oid,
            position,
            yaw: transform.yaw,
            speed,
            sequence,
        })
    }

    /// Loads the scene and creates its buildings and the client's own character, who sits in `ship` if
    /// there is one.
    pub(super) fn enter<D: ClientDialect>(
        &self,
        oids: VisitorOids,
        character: &PresentedCharacter,
        transform: &Transform,
        ship: Option<&ShipView>,
        unix_time: u64,
    ) -> Vec<GameMessage> {
        let (start_position, start_yaw) = self.in_world(transform);
        let start = CmdStartScene {
            disable_world_snapshot: !self.world_snapshot,
            player_oid: oids.creature(),
            scene_name: self.terrain.clone(),
            start_position,
            start_yaw,
            player_template: character.species_path.clone(),
            time_seconds: self.time_seconds as _,
            server_epoch: unix_time as i32,
        };
        let mut messages = vec![start.to_message()];
        for (number, building) in (1..).zip(&self.buildings) {
            create_building::<D>(&mut messages, oid::building(number), building);
        }
        for (number, prop) in self.props.iter().enumerate() {
            self.prop::<D>(&mut messages, oid::prop(number as u32), prop);
        }
        let (cell, position) = self.placement(transform);
        let creature = oids.creature();
        match ship {
            Some(ship) => {
                create_ship::<D>(&mut messages, ship, true);
                create_pilot(&mut messages, creature, character, ship.oid);
            }
            None => create_creature(
                &mut messages,
                creature,
                character,
                position,
                transform.yaw,
                cell,
            ),
        }
        self.own_character::<D>(&mut messages, creature, oids, character);
        messages
    }

    /// Brings a client back to where its character left its Origin Galaxy.
    ///
    /// The character gets its own object id `home_oid` back, and `parts` for what belongs to it. A
    /// cell must be known to the client from its world snapshot; cells of buildings that players
    /// placed must be sent by the Origin Galaxy first.
    pub(super) fn return_home<D: ClientDialect>(
        &self,
        home_oid: u64,
        parts: VisitorOids,
        character: &PresentedCharacter,
        checkpoint: &ReturnCheckpoint,
        unix_time: u64,
    ) -> Vec<GameMessage> {
        let start = CmdStartScene {
            disable_world_snapshot: false,
            player_oid: home_oid,
            scene_name: terrain_of(&checkpoint.scene),
            start_position: checkpoint.world_pos,
            start_yaw: checkpoint.yaw,
            player_template: character.species_path.clone(),
            time_seconds: 0,
            server_epoch: unix_time as i32,
        };
        let mut messages = vec![start.to_message()];
        let cell = (checkpoint.cell_id != 0).then_some(checkpoint.cell_id);
        let (position, yaw) = (checkpoint.pos, checkpoint.yaw);
        create_creature(&mut messages, home_oid, character, position, yaw, cell);
        self.own_character::<D>(&mut messages, home_oid, parts, character);
        messages
    }

    /// Completes the client's own character, whose creature was just created.
    fn own_character<D: ClientDialect>(
        &self,
        messages: &mut Vec<GameMessage>,
        creature: u64,
        oids: VisitorOids,
        character: &PresentedCharacter,
    ) {
        messages.push(creature_shared::<D>(creature, character, 0));
        let details = self.details::<D>(oids, character);
        for baseline in D::owner_baselines(creature, &details) {
            messages.push(baseline.to_message());
        }
        messages.push(D::observer_baseline(creature, &details).to_message());

        // The client builds other creatures' outfits from CREO 6, but its own from real objects.
        for (index, item) in character.wearables.iter().enumerate() {
            let oid = oids.wearable(index as u8);
            create(messages, oid, item.template_crc, [0.0; 3], Quat::default());
            contain(messages, oid, creature, FIRST_TEMPLATE_ARRANGEMENT);
            let fields = SharedTangibleFields::plain(&item.appearance);
            if let Some(both) = weapon::<D>(oid, &item.template_path, &fields) {
                messages.extend(both.iter().map(GameWire::to_message));
            } else {
                messages.push(D::tangible_shared_baseline(oid, &fields).to_message());
                messages.push(Tano6::default().baseline(oid).to_message());
            }
            messages.push(SceneEndBaselines { oid }.to_message());
        }

        let player = oids.player();
        create_player(messages, creature, player, &details.sheet);
        messages.push(Play8::default().baseline(player).to_message());
        messages.push(Play9::default().baseline(player).to_message());
        messages.push(SceneEndBaselines { oid: player }.to_message());
        messages.push(SceneEndBaselines { oid: creature }.to_message());
    }

    /// Creates another visitor, and the ship that the visitor flies.
    pub(super) fn appear<D: ClientDialect>(
        &self,
        oids: VisitorOids,
        character: &PresentedCharacter,
        transform: &Transform,
        ship: Option<&ShipView>,
        posture: i32,
    ) -> Vec<GameMessage> {
        let creature = oids.creature();
        let mut messages = Vec::new();
        let (cell, position) = self.placement(transform);
        match ship {
            Some(ship) => {
                create_ship::<D>(&mut messages, ship, false);
                create_pilot(&mut messages, creature, character, ship.oid);
            }
            None => create_creature(
                &mut messages,
                creature,
                character,
                position,
                transform.yaw,
                cell,
            ),
        }
        messages.push(creature_shared::<D>(
            creature,
            character,
            posture_to_wire(posture),
        ));
        let details = self.details::<D>(oids, character);
        messages.push(D::observer_baseline(creature, &details).to_message());
        create_player(&mut messages, creature, oids.player(), &details.sheet);
        messages.push(SceneEndBaselines { oid: oids.player() }.to_message());
        messages.push(SceneEndBaselines { oid: creature }.to_message());
        messages
    }

    /// Lets a client that reported its scene as loaded start to play. The client reports first: the
    /// server's answer ends its loading screen.
    pub(super) fn ready() -> GameMessage {
        CmdSceneReady {}.to_message()
    }

    /// Creates a piece of scenery or an effect.
    pub(super) fn prop<D: ClientDialect>(
        &self,
        messages: &mut Vec<GameMessage>,
        oid: u64,
        prop: &SceneProp,
    ) {
        let [x, y, z] = prop.position;
        let (cell, position) = self.placement(&Transform {
            cell_id: prop.cell,
            x,
            y,
            z,
            yaw: prop.yaw,
        });
        create(
            messages,
            oid,
            swg_crc32_normalized(&prop.template),
            position,
            Quat::from_yaw(prop.yaw),
        );
        if let Some(cell) = cell {
            contain(messages, oid, cell, NO_SLOT);
        }
        // Static objects have no state beyond their template.
        if !without_publisher(&prop.template).starts_with("object/static/") {
            let fields = SharedTangibleFields::default();
            messages.push(D::tangible_shared_baseline(oid, &fields).to_message());
            messages.push(Tano6::default().baseline(oid).to_message());
        }
        messages.push(SceneEndBaselines { oid }.to_message());
    }

    /// Creates an object that a Shared Space shows, other than a ship.
    pub(super) fn object<D: ClientDialect>(
        &self,
        oid: u64,
        object: &PresentedObject,
        transform: &Transform,
        rotation: Rotation,
    ) -> Vec<GameMessage> {
        let mut messages = Vec::new();
        let (cell, position) = self.placement(transform);
        create(
            &mut messages,
            oid,
            object.template_crc,
            position,
            rotation.into(),
        );
        if let Some(cell) = cell {
            contain(&mut messages, oid, cell, NO_SLOT);
        }
        let fields = SharedTangibleFields {
            name: object.name.clone(),
            appearance: String::new(),
        };
        match object.form {
            ObjectForm::Creature => {
                let shared = SharedCreatureFields {
                    name: fields.name,
                    appearance: fields.appearance,
                    posture: 0,
                    scale: 1.0,
                };
                messages.push(D::creature_shared_baseline(oid, &shared).to_message());
                let details = CreatureDetails {
                    run_speed: self.run_speed,
                    ..Default::default()
                };
                messages.push(D::observer_baseline(oid, &details).to_message());
            }
            ObjectForm::Tangible => {
                messages.push(D::tangible_shared_baseline(oid, &fields).to_message());
                messages.push(Tano6::default().baseline(oid).to_message());
            }
            ObjectForm::Weapon => {
                let both = weapon::<D>(oid, &object.template_path, &fields).into_iter();
                messages.extend(both.flatten().map(|baseline| baseline.to_message()));
            }
            ObjectForm::Static | ObjectForm::Ship => {}
        }
        messages.push(SceneEndBaselines { oid }.to_message());
        messages
    }

    /// Plays what a performance has for the eyes and ears but not the speech. `performer` is the object that
    /// performs, if the client has it, and `place` where it is.
    pub(super) fn perform(
        &self,
        performance: &ScenePerformance,
        performer: Option<u64>,
        place: Option<&Transform>,
    ) -> Vec<GameMessage> {
        let mut messages = Vec::new();
        if let Some(oid) = performer.filter(|_| !performance.animation.is_empty()) {
            let animate = ControllerData::Animate(performance.animation.clone());
            messages.push(ObjControllerMessage::to_client(oid, animate).to_message());
        }
        if !performance.sound.is_empty() {
            let sound = PlayMusicMessage {
                sound: performance.sound.clone(),
                source: performer.unwrap_or(0),
                ..Default::default()
            };
            messages.push(sound.to_message());
        }
        if !performance.effect.is_empty() {
            let effect = performance.effect.clone();
            if let Some(oid) = performer {
                let effect = PlayClientEffectObjectMessage {
                    effect,
                    oid,
                    ..Default::default()
                };
                messages.push(effect.to_message());
            } else if let Some(place) = place {
                let (cell, [x, y, z]) = self.placement(place);
                let effect = PlayClientEffectLocMessage {
                    effect,
                    planet: planet_of(&self.terrain),
                    x,
                    y,
                    z,
                    cell: cell.unwrap_or(0),
                    ..Default::default()
                };
                messages.push(effect.to_message());
            }
        }
        messages
    }

    fn details<D: ClientDialect>(
        &self,
        oids: VisitorOids,
        character: &PresentedCharacter,
    ) -> CreatureDetails {
        let held = character.wearables.iter();
        let held = held
            .enumerate()
            .find(|(_, item)| weapon_type(&item.template_path).is_some());
        let wearables = character.wearables.iter().enumerate();
        CreatureDetails {
            wearables: wearables
                .map(|(index, item)| WearableEntry {
                    appearance: item.appearance.clone(),
                    arrangement: FIRST_TEMPLATE_ARRANGEMENT,
                    oid: oids.wearable(index as u8),
                    template_crc: item.template_crc,
                    weapon: weapon::<D>(
                        oids.wearable(index as u8),
                        &item.template_path,
                        &SharedTangibleFields::plain(&item.appearance),
                    )
                    .map(Box::new),
                })
                .collect(),
            run_speed: self.run_speed,
            weapon: held.map_or(0, |(index, _)| oids.wearable(index as u8)),
            mood: self
                .moods
                .get(&character.display_name)
                .cloned()
                .unwrap_or_default(),
            sheet: self
                .sheets
                .get(&character.display_name)
                .cloned()
                .unwrap_or_default(),
        }
    }
}

/// The path of a template of an asset pack without the folder of its publisher, below which the
/// client mounts it, or any other path as it is.
fn without_publisher(template: &str) -> &str {
    let shared = template.strip_prefix("shared/");
    let canonical = shared.and_then(|rest| rest.split_once('/'));
    canonical.map_or(template, |(_, path)| path)
}

fn create_building<D: ClientDialect>(
    messages: &mut Vec<GameMessage>,
    oid: u64,
    building: &BuildingLayout,
) {
    let template = swg_crc32_normalized(&building.template);
    let rotation = Quat::from_yaw(building.yaw);
    create(messages, oid, template, building.position, rotation);
    messages.push(D::building_shared_baseline(oid).to_message());
    messages.push(BuildingSharedNp::default().baseline(oid).to_message());
    let cell_template = swg_crc32_normalized(CELL_GENERIC);
    for cell in &building.cells {
        let cell_oid = oid::cell(cell.number);
        create(messages, cell_oid, cell_template, [0.0; 3], Quat::default());
        contain(messages, cell_oid, oid, NO_SLOT);
        let shared = CellShared {
            is_public: true,
            cell_number: (cell.number - building.cell_offset) as i32,
            ..Default::default()
        };
        let shared_np = CellSharedNp {
            label: cell.label.as_str().into(),
            ..Default::default()
        };
        messages.push(shared.baseline(cell_oid).to_message());
        messages.push(shared_np.baseline(cell_oid).to_message());
        messages.push(SceneEndBaselines { oid: cell_oid }.to_message());
    }
    messages.push(SceneEndBaselines { oid }.to_message());
}

/// The engine's `WeaponType` of a weapon template. `None` for anything else.
fn weapon_type(template: &str) -> Option<i32> {
    let name = without_publisher(template).strip_prefix("object/weapon/")?;
    let types = [
        ("lightsaber_one_handed", 9),
        ("lightsaber_two_handed", 10),
        ("lightsaber_polearm", 11),
        ("ranged/rifle", 0),
        ("ranged/carbine", 1),
        ("ranged/pistol", 2),
        ("ranged/heavy", 3),
        ("melee/2h_sword", 5),
        ("melee/polearm", 7),
    ];
    let known = types.iter().find(|(part, _)| name.contains(part));
    Some(known.map_or(4, |&(_, number)| number))
}

/// The baselines of an item if it is a weapon.
fn weapon<D: ClientDialect>(
    oid: u64,
    template_path: &str,
    fields: &SharedTangibleFields,
) -> Option<[BaselinesMessage; 2]> {
    let shared_np = WeaponSharedNp {
        weapon_type: weapon_type(template_path)?,
        ..Default::default()
    };
    Some([
        D::weapon_shared_baseline(oid, fields),
        shared_np.baseline(oid),
    ])
}

fn create(
    messages: &mut Vec<GameMessage>,
    oid: u64,
    template_crc: u32,
    position: Vec3,
    rotation: Quat,
) {
    let object = SceneCreateObjectByCrc {
        oid,
        rotation,
        position,
        template_crc,
        hyperspace: false,
    };
    messages.push(object.to_message());
}

fn contain(messages: &mut Vec<GameMessage>, oid: u64, container: u64, arrangement: i32) {
    let containment = UpdateContainmentMessage {
        oid,
        container,
        arrangement,
    };
    messages.push(containment.to_message());
}

/// Creates a creature at `position`, which is relative to `cell` if given.
fn create_creature(
    messages: &mut Vec<GameMessage>,
    creature: u64,
    character: &PresentedCharacter,
    position: Vec3,
    yaw: f32,
    cell: Option<u64>,
) {
    let rotation = Quat::from_yaw(yaw);
    create(
        messages,
        creature,
        character.species_crc,
        position,
        rotation,
    );
    if let Some(cell) = cell {
        contain(messages, creature, cell, NO_SLOT);
    }
}

/// Creates a creature in the pilot's seat of a ship.
fn create_pilot(
    messages: &mut Vec<GameMessage>,
    creature: u64,
    character: &PresentedCharacter,
    ship: u64,
) {
    create_creature(messages, creature, character, [0.0; 3], 0.0, None);
    contain(messages, creature, ship, PILOT_ARRANGEMENT);
}

/// Creates a ship. Its own pilot is told more of it, which the client flies it by.
pub(super) fn create_ship<D: ClientDialect>(
    messages: &mut Vec<GameMessage>,
    ship: &ShipView,
    is_own: bool,
) {
    let ShipView {
        oid, gauges, speed, ..
    } = *ship;
    let looks = &ship.looks;
    let rotation = ship.rotation.into();
    create(messages, oid, looks.template_crc, ship.position, rotation);
    let slots: Vec<i32> = ship.components.iter().map(|(slot, _)| *slot).collect();
    let each = |value: f32| DeltaMap(slots.iter().map(|slot| (*slot, value)).collect());
    if is_own {
        let weapons = slots.iter().filter(|slot| **slot >= FIRST_WEAPON_SLOT);
        let refire = weapons.map(|slot| (*slot, REFIRE_SECONDS)).collect();
        let private = Ship1 {
            efficiency_general: each(1.0),
            efficiency_energy: each(1.0),
            weapon_refire_rate: DeltaMap(refire),
            capacitor_max: 100.0,
            capacitor_recharge: 100.0,
            engine_acceleration: speed * ENGINE_ACCELERATION,
            engine_deceleration: speed * ENGINE_DECELERATION,
            engine_pitch_acceleration: TURN_ACCELERATION,
            engine_yaw_acceleration: TURN_ACCELERATION,
            engine_roll_acceleration: TURN_ACCELERATION,
            engine_pitch_rate: TURN_RATE,
            engine_yaw_rate: TURN_RATE,
            engine_roll_rate: ROLL_RATE,
            engine_speed: speed,
            ..Default::default()
        };
        messages.push(private.baseline(oid).to_message());
        let private = Ship4 {
            chassis_speed_modifier: 1.0,
            capacitor: 100.0,
            weapon_refire_efficiency: each(1.0),
            ..Default::default()
        };
        messages.push(private.baseline(oid).to_message());
    }
    let shared = SharedShipFields {
        name: looks.name.clone(),
        chassis: ship::chassis(&looks.template_path),
        gauges,
        slots,
    };
    messages.push(D::ship_shared_baseline(oid, &shared).to_message());
    let shared = Ship6 {
        ship_id: ship.ship_id,
        acceleration: speed * ENGINE_ACCELERATION,
        deceleration: speed * ENGINE_DECELERATION,
        pitch_acceleration: TURN_ACCELERATION,
        yaw_acceleration: TURN_ACCELERATION,
        roll_acceleration: TURN_ACCELERATION,
        pitch_rate: TURN_RATE,
        yaw_rate: TURN_RATE,
        roll_rate: ROLL_RATE,
        speed,
        component_names: DeltaMap(ship.components.clone()),
        shield_front: gauges.shield_front.0,
        shield_back: gauges.shield_back.0,
        ..Default::default()
    };
    messages.push(shared.baseline(oid).to_message());
    messages.push(SceneEndBaselines { oid }.to_message());
}

/// Creates the player object that marks a creature as a player character.
fn create_player(
    messages: &mut Vec<GameMessage>,
    creature: u64,
    player: u64,
    sheet: &CharacterSheet,
) {
    let template = swg_crc32_normalized(PLAYER_TEMPLATE);
    create(messages, player, template, [0.0; 3], Quat::default());
    contain(messages, player, creature, FIRST_TEMPLATE_ARRANGEMENT);
    let shared = Play3 {
        skill_title: sheet.title.clone(),
        role_icon: sheet.role_icon,
        skill_template: sheet.skill_template.clone(),
        show_backpack: true,
        show_helmet: true,
        ..Default::default()
    };
    messages.push(shared.baseline(player).to_message());
    messages.push(Play6::default().baseline(player).to_message());
}

/// The terrain file of a planet given by name, as in "tatooine".
fn terrain_of(scene: &str) -> String {
    if scene.contains('/') {
        scene.into()
    } else {
        format!("terrain/{scene}.trn")
    }
}

/// The planet of a terrain file, the reverse of [`terrain_of`].
fn planet_of(terrain: &str) -> String {
    let file = terrain.rsplit('/').next().unwrap_or_default();
    file.strip_suffix(".trn").unwrap_or(file).to_owned()
}

fn creature_shared<D: ClientDialect>(
    oid: u64,
    character: &PresentedCharacter,
    posture: u8,
) -> GameMessage {
    D::creature_shared_baseline(
        oid,
        &SharedCreatureFields {
            name: character.overhead_name.clone(),
            appearance: character.appearance.clone(),
            posture,
            scale: character.scale,
        },
    )
    .to_message()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_weapon_of_an_asset_pack_is_held_like_any_other() {
        for folder in ["", "shared/lowlight/"] {
            let type_of = |path: &str| weapon_type(&format!("{folder}{path}"));
            let pistol = "object/weapon/ranged/pistol/shared_festival.iff";
            assert_eq!(type_of(pistol), Some(2), "{folder}");
            assert_eq!(type_of("object/weapon/melee/shared_fan.iff"), Some(4));
            assert_eq!(type_of("object/tangible/hair/shared_braid.iff"), None);
        }
    }
}
