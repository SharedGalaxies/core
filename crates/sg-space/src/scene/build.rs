//! Checks a [`SceneDescription`] and builds the [`Scene`].

use std::collections::{BTreeMap, BTreeSet};

use sg_collision::{
    compile_building, floor_files, Aabb, Airspace, Area, Bounds, BuildingLayout, Ground, NoPlace,
    Outside, Placement, SceneCollision, SceneMetadata, Shape, Solid, SolidThing, SpawnPoint, Vec3,
};
use sg_modules::{
    AssetPackId, AssetPackRequirement, RequirementId, ASSETS_CLASSIC_BASE_V1,
    INSTALLED_WORLD_PREFIX, SYS_FLIGHT_V1, SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};
use sg_proto::{Rotation, SceneBuilding, SceneEntity, SceneWorld, Transform};

use super::catalogue::classic_files;
use super::formats::{self, NodeCell, Terrain};
use super::*;

/// Most buildings in one scene.
pub const MAX_BUILDINGS: usize = 20;
/// Most objects that a scene starts with.
pub const MAX_SCENE_OBJECTS: usize = 500;
const MAX_SOLIDS: usize = 2_000;
const MAX_CELLS: usize = 1_000;
/// The folders of templates that can stand in a scene by themselves.
const OBJECT_FOLDERS: [&str; 6] = [
    "object/creature/",
    "object/mobile/",
    "object/ship/",
    "object/static/",
    "object/tangible/",
    "object/weapon/",
];
/// Longest side of the area that visitors can go to.
const MAX_SIDE: f32 = 4_000.0;
/// The fastest that ships fly, in metres per second.
const MAX_FLIGHT_SPEED: f32 = 1_000.0;
/// How far from the origin clients can tell where a ship is, along each axis.
const MAX_FLIGHT_REACH: f32 = 8_000.0;
/// Most bytes of data and arguments that one object carries.
const MAX_DATA_BYTES: usize = 16 * 1024;

/// A scene that can be hosted, and what its visitors need.
#[derive(Clone, Debug)]
pub struct BuiltScene {
    pub scene_id: String,
    pub scene: Scene,
    pub requires: BTreeSet<RequirementId>,
    /// None of them can be streamed as they are here, since a scene does not say from where.
    pub asset_packs: Vec<AssetPackRequirement>,
    /// What the creator should look at, though the scene can be used.
    pub warnings: Vec<Problem>,
}

/// Checks a scene against the client files it uses and builds it.
pub fn build(
    description: &SceneDescription,
    files: &dyn ClientFiles,
) -> Result<BuiltScene, BrokenScene> {
    let mut builder = Builder {
        files,
        pack: description.pack.clone(),
        problems: Vec::new(),
        warnings: Vec::new(),
        // Visitors look like something in every scene, and this is what adapters fall back on.
        asset_packs: [ASSETS_CLASSIC_BASE_V1]
            .map(|pack| (pack.into(), AssetPackRequirement::local(pack)))
            .into(),
        unchecked: BTreeSet::new(),
    };
    let built = builder.build(description);
    match built {
        Some(built) if builder.problems.is_empty() => Ok(built),
        _ => Err(BrokenScene {
            scene: description.scene.clone(),
            problems: builder.problems,
        }),
    }
}

struct Builder<'a> {
    files: &'a dyn ClientFiles,
    pack: Option<String>,
    problems: Vec<Problem>,
    warnings: Vec<Problem>,
    asset_packs: BTreeMap<AssetPackId, AssetPackRequirement>,
    /// Templates that are neither among the files nor known to be in the classic asset pack.
    unchecked: BTreeSet<String>,
}

/// The parts of a scene that files can add to.
struct Parts {
    buildings: Vec<BuildingDescription>,
    objects: Vec<ObjectDescription>,
}

/// The solids of a scene: those that always stay, and those of objects.
type Solids = (Vec<Solid>, BTreeMap<u64, SolidThing>);

/// What clients have a world on. Whoever goes beyond it ends up elsewhere.
fn map_of(terrain: Option<&Terrain>) -> Area {
    let half = terrain.map_or(f32::INFINITY, |terrain| terrain.map_width / 2.0);
    Area {
        min: [-half, -half],
        max: [half, half],
    }
}

impl Builder<'_> {
    fn problem(&mut self, part: impl Into<String>, message: impl Into<String>) {
        self.problems.push(Problem {
            part: part.into(),
            message: message.into(),
        });
    }

    fn warn(&mut self, part: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(Problem {
            part: part.into(),
            message: message.into(),
        });
    }

    /// The value, or `None` after noting what is wrong with it.
    fn check<T, E: ToString>(&mut self, part: &str, result: Result<T, E>) -> Option<T> {
        result
            .map_err(|error| self.problem(part, error.to_string()))
            .ok()
    }

    /// The pack of a part, which every visitor then needs.
    fn need_pack(&mut self, part: &str, named: Option<&str>) -> String {
        let Some(pack) = named.map(str::to_owned).or_else(|| self.pack.clone()) else {
            self.problem(
                part,
                "say in which asset `pack` it is, or name one for the whole scene",
            );
            return String::new();
        };
        if let Some(id) = self.check(part, AssetPackId::parse(&pack)) {
            let requirement = AssetPackRequirement::local(id.clone());
            self.asset_packs.entry(id).or_insert(requirement);
        }
        pack
    }

    fn build(&mut self, description: &SceneDescription) -> Option<BuiltScene> {
        if !is_name(&description.scene) {
            let message = "a scene is named in letters, digits and `_-/.`, without spaces";
            self.problem("the scene", message);
        }
        let (world, terrain) = self.world(description);
        let outside = self.outside(description, terrain.as_ref());
        let parts = self.parts(description);

        let mut placed = Vec::new();
        let mut told = Vec::new();
        let (buildings, ground) = (&parts.buildings, outside.as_ref());
        self.buildings(buildings, terrain.as_ref(), ground, &mut placed, &mut told);
        let (solids, things) = self.solids(description, &parts.objects, outside.as_ref());

        let movement = &description.movement;
        let flight = description.flight.as_ref();
        for (name, value, highest) in [
            ("run_speed", movement.run_speed, 30.0),
            ("step_height", movement.step_height, 5.0),
        ] {
            if !(value > 0.0 && value <= highest) {
                let message = format!("`{name}` is between 0 and {highest}, not {value}");
                self.problem("movement", message);
            }
        }
        // What stands in it needs a scene with everything else in place.
        let all_built = placed.len() == parts.buildings.len();
        let metadata = SceneMetadata {
            scene_id: description.scene.clone(),
            max_run_speed: flight.map_or(movement.run_speed, |flight| flight.speed),
            step_height: movement.step_height,
            ..SceneMetadata::default()
        };
        let mut collision = SceneCollision::new(metadata, outside?, placed, solids, Vec::new());
        collision.things = things;
        let map = map_of(terrain.as_ref());
        for (building, told) in collision.buildings.iter().zip(&mut told) {
            told.first_cell = building.first_cell + 1;
            told.cell_count = building.cell_names.len() as u32;
        }
        if all_built {
            self.doors(&collision);
            collision.spawns = self.spawns(description, &collision, &map);
        }
        for building in &collision.buildings {
            let footprint = building.footprint();
            if footprint.is_some_and(|footprint| !map.contains_area(&footprint)) {
                let message = format!("it reaches beyond the {}", edges("map", &map));
                self.problem(format!("building `{}`", building.id), message);
            }
        }
        let objects = self.objects(&parts.objects, &collision, &map, all_built);
        if !self.unchecked.is_empty() {
            let some: Vec<&str> = self.unchecked.iter().take(5).map(String::as_str).collect();
            let message = format!(
                "{} among neither the files nor the starter list of \
                 `{ASSETS_CLASSIC_BASE_V1}`, so nobody checked that they exist: {}{}",
                match self.unchecked.len() {
                    1 => "1 template is".to_owned(),
                    count => format!("{count} templates are"),
                },
                some.join(", "),
                if self.unchecked.len() > 5 {
                    ", ..."
                } else {
                    ""
                }
            );
            self.warn("the scene", message);
        }

        let requires = [SYS_SPATIAL_V1, SYS_WORLD_V1].into_iter();
        let requires = requires.chain((!objects.is_empty()).then_some(SYS_SCENE_V1));
        let requires = requires.chain(flight.map(|_| SYS_FLIGHT_V1));
        Some(BuiltScene {
            scene_id: description.scene.clone(),
            requires: requires.map(RequirementId::from).collect(),
            scene: Scene {
                collision,
                world: Some(world?),
                buildings: told,
                objects,
            },
            asset_packs: std::mem::take(&mut self.asset_packs)
                .into_values()
                .collect(),
            warnings: std::mem::take(&mut self.warnings),
        })
    }

    /// Checks that clients survive loading the terrain.
    fn world(&mut self, description: &SceneDescription) -> (Option<SceneWorld>, Option<Terrain>) {
        const PART: &str = "world";
        let WorldDescription {
            terrain: path,
            pack,
            time,
        } = &description.world;
        let time = minutes_of(time);
        if time.is_none() {
            self.problem(PART, "`time` is a time of day, as in `18:30`");
        }
        let Some(name) = formats::world_name(path) else {
            let message =
                format!("`{path}` is not a terrain, which is named as in `terrain/x.trn`");
            self.problem(PART, message);
            return (None, None);
        };
        let Some(file) = self.files.read(path) else {
            let message = format!(
                "`{path}` is not among the files. A client without its terrain closes, so put the \
                 file that clients have into one of the folders in `files`"
            );
            self.problem(PART, message);
            return (None, None);
        };

        let part = format!("world, `{path}`");
        let terrain = self.check(&part, Terrain::read_as(name, &file));
        let is_space = terrain.as_ref().is_some_and(|terrain| terrain.is_space);
        if terrain.is_some() && is_space != description.flight.is_some() {
            let message = if is_space {
                "it is space, where visitors can only fly. Describe the `flight`"
            } else {
                "ships need a world of their own kind for `flight`, whose name starts with `space_`"
            };
            self.problem(&part, message);
        }

        let environment = formats::environment_path(name);
        match self.files.read(&environment) {
            // The sky of space is part of its terrain.
            _ if is_space => {}
            None => {
                let message = format!(
                    "`{environment}` is not among the files. Without this table, some clients show \
                     no sky"
                );
                self.problem(PART, message);
            }
            Some(table) => {
                if let Err(error) = formats::check_environment(&table) {
                    self.problem(PART, format!("`{environment}`: {error}"));
                }
            }
        }

        if let Some(terrain) = &terrain {
            if !terrain.is_common() {
                let version = terrain.version;
                let message = format!(
                    "version {version:04} of the terrain format is unknown to older clients, which \
                     cannot load it"
                );
                self.warn(&part, message);
            }
            if terrain.scatters_flora {
                let message = "it has rocks and trees of its own, which clients do not all put in \
                               the same places, and which do not stop anyone here";
                if pack.is_some() {
                    let message = format!("{message}. Remove its flora and add them as objects");
                    self.problem(&part, message);
                } else {
                    let message = format!("{message}. Prefer a terrain without them");
                    self.warn(&part, message);
                }
            }
        }

        let asset_pack_id = if let Some(pack) = pack {
            if pack == ASSETS_CLASSIC_BASE_V1 || pack.starts_with(INSTALLED_WORLD_PREFIX) {
                let message = format!(
                    "`{pack}` does not say which terrain a client has, and one without it closes. \
                     For a terrain that comes with the game, leave out `pack`: then only clients \
                     with exactly this one get in"
                );
                self.problem(PART, message);
            }
            self.need_pack(PART, Some(pack))
        } else {
            let requirement = installed_world(name, &file);
            let id = requirement.id.clone();
            self.asset_packs.insert(id.clone(), requirement);
            id.to_string()
        };
        let world = SceneWorld {
            terrain_path: path.clone(),
            asset_pack_id,
            terrain_sha256: hex_sha256(&file),
            time_of_day_minutes: time.unwrap_or_default(),
            day_length_seconds: terrain.as_ref().map_or(0, |terrain| terrain.day_length),
        };
        (Some(world), terrain)
    }

    fn outside(
        &mut self,
        description: &SceneDescription,
        terrain: Option<&Terrain>,
    ) -> Option<Outside> {
        let map = map_of(terrain);
        if let Some(flight) = &description.flight {
            if description.ground.is_some() || description.open.is_some() {
                let message = "a scene with `flight` has neither `ground` nor is it `open`";
                self.problem("the scene", message);
            }
            if !description.buildings.is_empty() || !description.includes.is_empty() {
                let message = "a scene with `flight` has no buildings and includes no files. A \
                               station that nobody enters is an object";
                self.problem("the scene", message);
            }
            return self.airspace(flight, &map).map(Outside::Space);
        }
        match (&description.ground, &description.open) {
            (Some(_), Some(_)) => {
                let message = "a scene has either `ground` or is `open`, not both";
                self.problem("the scene", message);
                None
            }
            (None, None) => Some(Outside::Closed),
            (None, Some(open)) => {
                let area = self.area("open", open.area, ("map", &map))?;
                let high_enough = open.high > open.low && open.high - open.low <= MAX_SIDE;
                if !high_enough || !open.low.is_finite() {
                    let message = format!("`high` is above `low` by at most {MAX_SIDE} m");
                    self.problem("open", message);
                    return None;
                }
                Some(Outside::Open(Aabb {
                    min: Vec3::new(area.min[0], open.low, area.min[1]),
                    max: Vec3::new(area.max[0], open.high, area.max[1]),
                }))
            }
            (Some(ground), None) => self.ground(ground, &map, terrain).map(Outside::Ground),
        }
    }

    fn airspace(&mut self, flight: &FlightDescription, map: &Area) -> Option<Airspace> {
        const PART: &str = "flight";
        let FlightDescription {
            speed, clearance, ..
        } = *flight;
        if !(speed > 0.0 && speed <= MAX_FLIGHT_SPEED) {
            let message = format!("`speed` is between 0 and {MAX_FLIGHT_SPEED}, not {speed}");
            self.problem(PART, message);
        }
        if !(0.0..=500.0).contains(&clearance) {
            let message = format!("`clearance` is between 0 and 500 m, not {clearance}");
            self.problem(PART, message);
        }
        let around = (flight.area, flight.low, flight.high);
        let bounds = match (flight.radius, around) {
            (Some(radius), (None, None, None)) => {
                let [x, y, z] = flight.center;
                let center = Vec3::new(x, y, z);
                (radius > 0.0).then_some(Bounds::Sphere { center, radius })
            }
            (None, (Some([x0, z0, x1, z1]), Some(low), Some(high))) => {
                let (min, max) = (Vec3::new(x0, low, z0), Vec3::new(x1, high, z1));
                let is_box = min.x < max.x && min.y < max.y && min.z < max.z;
                is_box.then_some(Bounds::Box(Aabb { min, max }))
            }
            _ => None,
        };
        let Some(bounds) = bounds else {
            let message = "it ends either at a `radius` or at an `area` of the lowest x and z and \
                           the highest x and z, with a `low` below a `high`";
            self.problem(PART, message);
            return None;
        };
        let (min, max) = match bounds {
            Bounds::Box(Aabb { min, max }) => (min, max),
            Bounds::Sphere { center, radius } => {
                let Vec3 { x, y, z } = center;
                let corner = |r: f32| Vec3::new(x + r, y + r, z + r);
                (corner(-radius), corner(radius))
            }
        };
        let reach = map.max[0].min(MAX_FLIGHT_REACH);
        let sides = [min.x, min.y, min.z, max.x, max.y, max.z];
        // Not a number is not within reach either.
        if !sides.iter().all(|side| side.abs() <= reach) {
            let message = format!("it reaches further than {reach} m from the middle of the map");
            self.problem(PART, message);
            return None;
        }
        Some(Airspace { bounds, clearance })
    }

    /// `whole` is what the area has to be a part of, and its name.
    fn area(&mut self, part: &str, area: [f32; 4], whole: (&str, &Area)) -> Option<Area> {
        let [x0, z0, x1, z1] = area;
        let area = Area {
            min: [x0, z0],
            max: [x1, z1],
        };
        let sides = [x1 - x0, z1 - z0];
        if !sides.iter().all(|side| *side > 0.0 && *side <= MAX_SIDE) {
            let message = format!(
                "an `area` is the lowest x and z and then the highest x and z, at most {MAX_SIDE} m \
                 apart"
            );
            self.problem(part, message);
            return None;
        }
        let (name, within) = whole;
        if !within.contains_area(&area) {
            let message = format!("the area goes beyond the {}", edges(name, within));
            self.problem(part, message);
            return None;
        }
        Some(area)
    }

    fn ground(
        &mut self,
        description: &GroundDescription,
        map: &Area,
        terrain: Option<&Terrain>,
    ) -> Option<Ground> {
        const PART: &str = "ground";
        let mut ground = match (&description.heights, description.flat, description.area) {
            (Some(path), None, _) => {
                let Some(file) = self.files.read(path) else {
                    self.problem(PART, format!("`{path}` is not among the files"));
                    return None;
                };
                let part = format!("ground, `{path}`");
                self.check(&part, Ground::from_bytes(&file))?
            }
            (None, Some(height), Some(area)) => {
                let area = self.area(PART, area, ("map", map))?;
                self.check(PART, Ground::flat(area, height))?
            }
            (None, Some(_), None) => {
                let message = "`flat` ground needs the `area` that visitors can go to";
                self.problem(PART, message);
                return None;
            }
            _ => {
                let message = "it needs either `heights`, a file that `shared-core scene ground` \
                               makes from samples of the terrain, or the height of `flat` ground. \
                               Without them, nobody could check where visitors walk";
                self.problem(PART, message);
                return None;
            }
        };
        let samples = ground.area;
        if let Some(area) = description.area {
            ground.area = self.area(PART, area, ("heights", &samples))?;
        }
        let Area { min, max } = ground.area;
        self.area(PART, [min[0], min[1], max[0], max[1]], ("map", map))?;
        ground.water = description.water.or(terrain.and_then(|t| t.water));
        if ground.water.is_some_and(|water| !water.is_finite()) {
            self.problem(PART, "the height of the `water` is a number");
        }
        if let Some(slope) = description.max_slope {
            if !(slope > 0.0 && slope < 90.0) {
                self.problem(PART, "`max_slope` is between 0 and 90 degrees");
            }
            ground.max_slope = Some(slope.to_radians().tan());
        }
        Some(ground)
    }

    /// The buildings and objects of the scene, with those of the files it includes.
    fn parts(&mut self, description: &SceneDescription) -> Parts {
        let mut parts = Parts {
            buildings: description.buildings.clone(),
            objects: description.objects.clone(),
        };
        for include in &description.includes {
            let part = format!("include `{}`", include.file);
            let Some(file) = self.files.read(&include.file) else {
                self.problem(part, "it is not among the files");
                continue;
            };
            let nodes = match include.file.rsplit('.').next() {
                Some("ws") if include.building.is_none() => formats::read_snapshot(&file),
                Some("ilf") if include.building.is_some() => formats::read_interior(&file),
                Some("ws") => Err("a world snapshot is not for a `building`".into()),
                Some("ilf") => Err("say for which `building` the interior layout is".into()),
                _ => {
                    Err("it is neither a world snapshot (.ws) nor an interior layout (.ilf)".into())
                }
            };
            if let Some(nodes) = self.check(&part, nodes) {
                self.include(&part, include, nodes, &mut parts);
            }
        }
        for (what, count, limit) in [
            ("buildings", parts.buildings.len(), MAX_BUILDINGS),
            ("objects", parts.objects.len(), MAX_SCENE_OBJECTS),
        ] {
            if count > limit {
                let message = format!("it has {count} {what}, and at most {limit} are possible");
                self.problem("the scene", message);
            }
        }
        parts.buildings.truncate(MAX_BUILDINGS);
        parts.objects.truncate(MAX_SCENE_OBJECTS);
        parts
    }

    fn include(
        &mut self,
        part: &str,
        include: &IncludeDescription,
        nodes: Vec<formats::Node>,
        parts: &mut Parts,
    ) {
        let taken = |position: Vec3| {
            include.area.is_none_or(|[x0, z0, x1, z1]| {
                (x0..=x1).contains(&position.x) && (z0..=z1).contains(&position.z)
            })
        };
        let mut tilted = 0;
        let mut left_out = BTreeSet::new();
        // Buildings of the snapshot and the ids they get. What is in others is left out as well.
        let mut buildings = BTreeMap::new();
        for node in nodes {
            let at = At::Exactly([node.position.x, node.position.y, node.position.z]);
            let yaw = node.yaw.to_degrees();
            if node.cell == NodeCell::Outdoors {
                if !taken(node.position) {
                    continue;
                }
                if node.template.starts_with("object/building/") {
                    let layout = formats::layout_of_template(self.files, &node.template);
                    let Some(layout) = self.check(part, layout) else {
                        continue;
                    };
                    if layout.is_none() {
                        left_out.insert(node.template);
                        continue;
                    }
                    let id = format!("building_{}", node.id);
                    buildings.insert(node.id, id.clone());
                    parts.buildings.push(BuildingDescription {
                        id,
                        template: node.template,
                        pack: include.pack.clone(),
                        layout,
                        at,
                        yaw,
                    });
                    tilted += usize::from(node.tilted);
                    continue;
                }
            }
            let (building, cell) = match node.cell {
                NodeCell::Outdoors => (None, None),
                NodeCell::Of(id, cell) => match buildings.get(&id) {
                    Some(id) => (Some(id.clone()), Some(CellDescription::Number(cell))),
                    None => continue,
                },
                NodeCell::Named(name) => {
                    (include.building.clone(), Some(CellDescription::Name(name)))
                }
            };
            if !stands_alone(&node.template) {
                left_out.insert(node.template);
                continue;
            }
            tilted += usize::from(node.tilted);
            parts.objects.push(ObjectDescription {
                id: None,
                template: node.template,
                pack: include.pack.clone(),
                name: String::new(),
                use_label: String::new(),
                use_range: None,
                at,
                building,
                cell,
                yaw,
                pitch: 0.0,
                roll: 0.0,
                solid: None,
                scripts: Vec::new(),
                data: Map::new(),
            });
        }
        if tilted > 0 {
            let message = format!("{tilted} of its objects are tilted, and will stand upright");
            self.warn(part, message);
        }
        if !left_out.is_empty() {
            let left_out: Vec<String> = left_out.into_iter().collect();
            let message = format!(
                "it has things that cannot be in a scene and are left out: {}",
                left_out.join(", ")
            );
            self.warn(part, message);
        }
    }

    /// Checks a template from an asset pack.
    fn template(&mut self, part: &str, template: &str, kind: &str, pack: &str) {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"/_-.".contains(&b);
        let file = template.rsplit('/').next().unwrap_or_default();
        let fits = template.starts_with(kind)
            && template.bytes().all(plain)
            && !template.contains("..")
            && template.len() <= crate::MAX_TEMPLATE_PATH_BYTES
            && file.starts_with("shared_")
            && file.ends_with(".iff");
        if !fits {
            let message = format!(
                "`{template}` is not a shared template, which is named as in `{kind}.../shared_x.iff`"
            );
            self.problem(part, message);
            return;
        }
        let is_classic = || pack == ASSETS_CLASSIC_BASE_V1 && classic_files().contains(template);
        if self.files.read(template).is_none() && !is_classic() {
            self.unchecked.insert(template.to_owned());
        }
    }

    /// Where something on the map is.
    fn on_map(&mut self, part: &str, at: At, outside: Option<&Outside>) -> Option<Vec3> {
        let position = match (at, outside) {
            (At::Exactly([x, y, z]), _) => Vec3::new(x, y, z),
            (At::OnFloor([x, z]), Some(Outside::Ground(ground))) => {
                let height = ground.height(x, z).ok_or(NoPlace::BeyondEdge);
                Vec3::new(x, self.check(part, height)?, z)
            }
            // The ground has a problem of its own.
            (At::OnFloor(_), None) => return None,
            (At::OnFloor(_), Some(_)) => {
                let message = "without ground, `at` needs all three coordinates";
                self.problem(part, message);
                return None;
            }
        };
        if !position.is_finite() {
            self.problem(part, NoPlace::NotFinite.to_string());
            return None;
        }
        Some(position)
    }

    fn yaw(&mut self, part: &str, degrees: f32) -> f32 {
        if !degrees.is_finite() {
            self.problem(part, "`yaw` is a number of degrees");
        }
        degrees.to_radians()
    }

    fn buildings(
        &mut self,
        buildings: &[BuildingDescription],
        terrain: Option<&Terrain>,
        outside: Option<&Outside>,
        placed: &mut Vec<(String, Placement, BuildingLayout)>,
        told: &mut Vec<SceneBuilding>,
    ) {
        let mut ids = BTreeSet::new();
        let mut layouts: BTreeMap<String, BuildingLayout> = BTreeMap::new();
        for building in buildings {
            let part = format!("building `{}`", building.id);
            if !is_name(&building.id) {
                self.problem(
                    &part,
                    "its `id` needs letters, digits and `_-/.`, without spaces",
                );
            }
            if !ids.insert(&building.id) {
                self.problem(&part, "another building has the same `id`");
            }
            let asset_pack_id = self.need_pack(&part, building.pack.as_deref());
            let template = &building.template;
            self.template(&part, template, "object/building/", &asset_pack_id);
            let position = self.on_map(&part, building.at, outside);
            let yaw = self.yaw(&part, building.yaw);
            let ground = position.zip(terrain);
            if ground.is_some_and(|(at, terrain)| !terrain.has_ground_for_building(at.x, at.z)) {
                let message = "clients do not find the height of a road or river of the terrain \
                               there. Move it a little";
                self.problem(&part, message);
            }

            let Some(path) = self.layout_path(&part, building) else {
                continue;
            };
            let layout = match layouts.get(&path) {
                Some(layout) => layout.clone(),
                None => {
                    let Some(layout) = self.layout(&part, &path) else {
                        continue;
                    };
                    layouts.insert(path, layout.clone());
                    layout
                }
            };
            let Some(position) = position else {
                continue;
            };
            let placement = Placement { position, yaw };
            placed.push((building.id.clone(), placement, layout));
            told.push(SceneBuilding {
                building_id: building.id.clone(),
                template_path: building.template.clone(),
                asset_pack_id,
                transform: Some(Transform {
                    cell_id: 0,
                    x: position.x,
                    y: position.y,
                    z: position.z,
                    yaw,
                }),
                ..SceneBuilding::default()
            });
        }
        let cells: usize = placed
            .iter()
            .map(|(.., layout)| layout.cell_names.len())
            .sum();
        if cells > MAX_CELLS {
            let message = format!("its buildings have {cells} cells, and at most {MAX_CELLS} work");
            self.problem("the scene", message);
        }
    }

    fn layout_path(&mut self, part: &str, building: &BuildingDescription) -> Option<String> {
        if let Some(path) = &building.layout {
            return Some(path.clone());
        }
        let message = match formats::layout_of_template(self.files, &building.template) {
            Ok(Some(path)) => return Some(path),
            Ok(None) => {
                "the template has no cells. Use scenery from `object/static/` instead".to_owned()
            }
            Err(error) => format!("{error}. Its floors follow from it, or name its `layout`"),
        };
        self.problem(part, message);
        None
    }

    fn layout(&mut self, part: &str, path: &str) -> Option<BuildingLayout> {
        let Some(pob) = self.files.read(path) else {
            self.problem(part, format!("its layout `{path}` is not among the files"));
            return None;
        };
        let part = format!("{part}, `{path}`");
        let mut floors = BTreeMap::new();
        let mut missing = false;
        for name in self.check(&part, floor_files(&pob))? {
            match self.files.read(&name.replace('\\', "/")) {
                Some(file) => {
                    floors.insert(name, file);
                }
                None => {
                    let message = format!("its floor `{name}` is not among the files");
                    self.problem(&part, message);
                    missing = true;
                }
            }
        }
        if missing {
            return None;
        }
        // The limits of the scene replace these.
        let limits = SceneMetadata::default();
        self.check(&part, compile_building(&pob, &floors, limits))
    }

    /// Looks for buildings that nobody gets into.
    fn doors(&mut self, collision: &SceneCollision) {
        if collision.outside == Outside::Closed {
            return;
        }
        for building in &collision.buildings {
            let part = format!("building `{}`", building.id);
            if !building.has_door() {
                let message = "it has no door to the outside, so only scripts get anyone in or out";
                self.warn(&part, message);
            }
            let Outside::Ground(ground) = &collision.outside else {
                continue;
            };
            let entrances = building.entrances().map(|at| {
                let ground = ground.height(at.x, at.z);
                ground.map(|ground| at.y - ground)
            });
            let steps: Vec<Option<f32>> = entrances.collect();
            let highest = 2.0 * collision.metadata.step_height.max(1.0);
            let usable = |step: &Option<f32>| step.is_some_and(|step| step.abs() <= highest);
            if !steps.is_empty() && !steps.iter().any(usable) {
                let message = match steps.iter().flatten().next() {
                    Some(step) if *step > 0.0 => {
                        format!("its entrance is {step:.1} m above the ground. Move it down")
                    }
                    Some(step) => format!("its entrance is {:.1} m below the ground", -step),
                    None => "its entrance is beyond the edge of the scene".to_owned(),
                };
                self.problem(&part, message);
            }
        }
    }

    fn shape(&mut self, part: &str, shape: ShapeDescription) -> Option<Shape> {
        let ShapeDescription {
            radius,
            size,
            sphere,
            height,
        } = shape;
        if let Some(ball) = sphere {
            let is_alone = radius.is_none() && size.is_none() && height == 0.0;
            if is_alone && ball > 0.0 && ball <= 500.0 {
                return Some(Shape::Sphere { radius: ball });
            }
            let message = "a `sphere` is a radius between 0 and 500 m, and has no other shape";
            self.problem(part, message);
            return None;
        }
        let found = match (radius, size) {
            (Some(radius), None) => Some((Shape::Circle { radius }, [radius, radius])),
            (None, Some([width, depth])) => Some((Shape::Box { width, depth }, [width, depth])),
            _ => None,
        };
        let fits = |side: &f32| *side > 0.0 && *side <= 500.0;
        match found {
            Some((shape, sides)) if sides.iter().chain([&height]).all(fits) => Some(shape),
            _ => {
                let message =
                    "something solid has a `height` and either a `radius` or a `size` of \
                               width and depth, all between 0 and 500 m";
                self.problem(part, message);
                None
            }
        }
    }

    fn solids(
        &mut self,
        description: &SceneDescription,
        objects: &[ObjectDescription],
        outside: Option<&Outside>,
    ) -> Solids {
        let mut solids = Vec::new();
        let mut things = BTreeMap::new();
        let own = description.solids.iter().enumerate();
        let own = own.map(|(index, solid)| {
            let shape = ShapeDescription {
                radius: solid.radius,
                size: solid.size,
                sphere: solid.sphere,
                height: solid.height,
            };
            let part = format!("solid {}", index + 1);
            (None, part, shape, solid.at, solid.yaw)
        });
        let mut wanted: Vec<_> = own.collect();
        for (index, object) in objects.iter().enumerate() {
            let Some(shape) = object.solid else {
                continue;
            };
            let part = object_part(index, object);
            if object.building.is_some() {
                let message =
                    "only objects outdoors can be `solid`. Inside, floors end at what is \
                               in the way";
                self.problem(part, message);
                continue;
            }
            // The Shared Space numbers what it starts with in the same way.
            let id = index as u64 + 1;
            wanted.push((Some(id), part, shape, object.at, object.yaw));
        }
        if wanted.len() > MAX_SOLIDS {
            let message = format!("at most {MAX_SOLIDS} things can be solid");
            self.problem("the scene", message);
            wanted.truncate(MAX_SOLIDS);
        }
        if !wanted.is_empty() && outside == Some(&Outside::Closed) {
            let message = "nothing can be solid outdoors without `ground`, `open` or `flight`";
            self.problem("the scene", message);
            return (solids, things);
        }
        for (thing, part, shape, at, yaw) in wanted {
            let height = shape.height;
            let shape = self.shape(&part, shape);
            let is_sphere = matches!(shape, Some(Shape::Sphere { .. }));
            if is_sphere && !matches!(outside, Some(Outside::Space(_)) | None) {
                self.problem(
                    &part,
                    "only a scene with `flight` has anything `sphere` in it",
                );
            }
            let position = self.on_map(&part, at, outside);
            let yaw = self.yaw(&part, yaw);
            if let (Some(shape), Some(position)) = (shape, position) {
                let solid = Solid {
                    placement: Placement { position, yaw },
                    shape,
                    height,
                };
                match thing {
                    Some(id) => {
                        things.insert(id, SolidThing { cell_id: 0, solid });
                    }
                    None => solids.push(solid),
                }
            }
        }
        (solids, things)
    }

    /// The number of a cell in the scene. 0 for something outdoors.
    fn cell(
        &mut self,
        part: &str,
        building: Option<&str>,
        cell: Option<&CellDescription>,
        collision: &SceneCollision,
    ) -> Option<u32> {
        let (building, cell) = match (building, cell) {
            (None, None) => return Some(0),
            (Some(building), Some(cell)) => (building, cell),
            _ => {
                self.problem(
                    part,
                    "something inside needs both its `building` and its `cell`",
                );
                return None;
            }
        };
        let Some(building) = collision.building(building) else {
            self.problem(part, format!("there is no building `{building}`"));
            return None;
        };
        let count = building.cell_names.len() as u32;
        let found = match cell {
            CellDescription::Number(cell) if (1..=count).contains(cell) => {
                Some(building.first_cell + cell)
            }
            CellDescription::Number(_) => None,
            CellDescription::Name(name) => building.cell_named(name),
        };
        if found.is_none() {
            let cell = match cell {
                CellDescription::Number(cell) => cell.to_string(),
                CellDescription::Name(name) => format!("`{name}`"),
            };
            let names: Vec<&str> = building.cell_names.values().map(String::as_str).collect();
            let message = format!(
                "the building `{}` has no cell {cell}. It has {count}: {}",
                building.id,
                names.join(", ")
            );
            self.problem(part, message);
        }
        found
    }

    /// The position of something in a cell, on the floor if it says no height.
    fn in_cell(
        &mut self,
        part: &str,
        at: At,
        cell_id: u32,
        collision: &SceneCollision,
    ) -> Option<Vec3> {
        match at {
            At::OnFloor([x, z]) if cell_id != 0 => {
                let floor = collision.floor(cell_id, x, z).ok_or(NoPlace::NoFloor);
                Some(Vec3::new(x, self.check(part, floor)?, z))
            }
            at => self.on_map(part, at, Some(&collision.outside)),
        }
    }

    /// Checks that something is on the map, also if it is in a building.
    fn check_on_map(
        &mut self,
        part: &str,
        collision: &SceneCollision,
        cell_id: u32,
        position: Vec3,
        map: &Area,
    ) {
        let place = collision.on_map(cell_id, position);
        if let Some(Vec3 { x, z, .. }) = place.filter(|place| !map.contains(place.x, place.z)) {
            let message = format!("it is at {x:.1}, {z:.1}, beyond the {}", edges("map", map));
            self.problem(part, message);
        }
    }

    fn spawns(
        &mut self,
        description: &SceneDescription,
        collision: &SceneCollision,
        map: &Area,
    ) -> Vec<SpawnPoint> {
        let mut spawns: Vec<SpawnPoint> = Vec::new();
        if description.spawns.is_empty() {
            self.problem("the scene", "it needs a `spawn`, where visitors arrive");
        }
        for spawn in &description.spawns {
            let part = format!("spawn `{}`", spawn.name);
            if spawns.iter().any(|known| known.name == spawn.name) {
                self.problem(&part, "another spawn has the same `name`");
            }
            let yaw = self.yaw(&part, spawn.yaw);
            let (building, cell) = (spawn.building.as_deref(), spawn.cell.as_ref());
            let Some(cell_id) = self.cell(&part, building, cell, collision) else {
                continue;
            };
            let Some(position) = self.in_cell(&part, spawn.at, cell_id, collision) else {
                continue;
            };
            let place = collision.stand(cell_id, position);
            let place = place.map_err(|error| format!("nobody can stand there: {error}"));
            self.check_on_map(&part, collision, cell_id, position, map);
            if let Some(pos) = self.check(&part, place) {
                spawns.push(SpawnPoint {
                    name: spawn.name.clone(),
                    cell_id,
                    pos,
                    yaw,
                });
            }
        }
        spawns
    }

    /// How an object is turned, in a scene where that is more than its yaw.
    fn orientation(
        &mut self,
        part: &str,
        object: &ObjectDescription,
        collision: &SceneCollision,
    ) -> Option<Rotation> {
        let angles = [object.yaw, object.pitch, object.roll].map(f32::to_radians);
        if !matches!(collision.outside, Outside::Space(_)) {
            if object.pitch != 0.0 || object.roll != 0.0 {
                let message = "only in a scene with `flight` does anything have `pitch` or `roll`";
                self.problem(part, message);
            }
            return None;
        }
        let [yaw, pitch, roll] = angles;
        let rotation = Rotation::from_angles(yaw, pitch, roll).normalized();
        if rotation.is_none() && object.yaw.is_finite() {
            self.problem(part, "`pitch` and `roll` are numbers of degrees");
        }
        rotation
    }

    fn objects(
        &mut self,
        objects: &[ObjectDescription],
        collision: &SceneCollision,
        map: &Area,
        all_built: bool,
    ) -> Vec<SceneObject> {
        let mut ids = BTreeSet::new();
        let mut found = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            let part = object_part(index, object);
            if let Some(id) = &object.id {
                if !is_name(id) {
                    let message = "its `id` needs letters, digits and `_-/.`, without spaces";
                    self.problem(&part, message);
                }
                if !ids.insert(id) {
                    self.problem(&part, "another object has the same `id`");
                }
            }
            let asset_pack_id = self.need_pack(&part, object.pack.as_deref());
            self.template(&part, &object.template, "object/", &asset_pack_id);
            if !stands_alone(&object.template) {
                let folders = OBJECT_FOLDERS.join("`, `");
                self.problem(&part, format!("objects have templates from `{folders}`"));
            }
            let yaw = self.yaw(&part, object.yaw);
            let orientation = self.orientation(&part, object, collision);
            if let Err(error) = crate::space::check_labels(&object.name, &object.use_label) {
                self.problem(&part, error.message);
            }
            if let Some(range) = object.use_range {
                if let Err(error) = crate::space::check_use_range(range) {
                    self.problem(&part, error.message);
                }
                if object.use_label.is_empty() {
                    let message =
                        "it has a `use_range`, but only something with a `use_label` can \
                                   be used";
                    self.warn(&part, message);
                }
            }
            let data = serde_json::to_vec(&object.data).map_or(0, |data| data.len());
            let scripts = object.scripts.iter();
            let args = scripts.map(|s| serde_json::to_vec(&s.args).map_or(0, |args| args.len()));
            if data + args.sum::<usize>() > MAX_DATA_BYTES {
                let message = format!("its `data` and `args` are more than {MAX_DATA_BYTES} bytes");
                self.problem(&part, message);
            }
            // Its building may only be missing for another reason, which is known already.
            if !all_built && object.building.is_some() {
                continue;
            }
            let (building, cell) = (object.building.as_deref(), object.cell.as_ref());
            let Some(cell_id) = self.cell(&part, building, cell, collision) else {
                continue;
            };
            let Some(position) = self.in_cell(&part, object.at, cell_id, collision) else {
                continue;
            };
            if self
                .check(&part, collision.check(cell_id, position))
                .is_none()
            {
                continue;
            }
            self.check_on_map(&part, collision, cell_id, position, map);
            found.push(SceneObject {
                id: object.id.clone(),
                entity: SceneEntity {
                    template_path: object.template.clone(),
                    transform: Some(Transform {
                        cell_id,
                        x: position.x,
                        y: position.y,
                        z: position.z,
                        yaw,
                    }),
                    asset_pack_id,
                    name: object.name.clone(),
                    use_label: object.use_label.clone(),
                    orientation,
                    ..SceneEntity::default()
                },
                use_range: object.use_range,
                scripts: object.scripts.clone(),
                data: object.data.clone(),
            });
        }
        found
    }
}

/// Something with its edges, for messages.
fn edges(name: &str, area: &Area) -> String {
    let ([x0, z0], [x1, z1]) = (area.min, area.max);
    format!("{name}, from {x0}, {z0} to {x1}, {z1}")
}

fn object_part(index: usize, object: &ObjectDescription) -> String {
    match &object.id {
        Some(id) => format!("object `{id}`"),
        None => format!("object {} (`{}`)", index + 1, object.template),
    }
}

fn stands_alone(template: &str) -> bool {
    let mut folders = OBJECT_FOLDERS.iter();
    folders.any(|folder| template.starts_with(folder))
}

fn is_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"_-/.".contains(&b);
    (1..=64).contains(&name.len()) && name.bytes().all(plain)
}

/// The minutes after midnight of a time as in `18:30`.
fn minutes_of(time: &str) -> Option<u32> {
    let (hours, minutes) = time.split_once(':')?;
    let digits = |part: &str| (1..=2).contains(&part.len()).then(|| part.parse().ok())?;
    let (hours, minutes): (u32, u32) = (digits(hours)?, digits(minutes)?);
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}
