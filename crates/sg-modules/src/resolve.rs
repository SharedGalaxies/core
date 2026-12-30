//! Works out what a Shared Space requires from what it is made of.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::{
    AssetPackId, AssetPackRequirement, RequirementId, SpaceRequirements, ASSETS_CLASSIC_BASE_V1,
    SYS_FLIGHT_V1, SYS_SPATIAL_V1,
};

/// Most requirements and asset packs that one Shared Space can come to.
pub const MAX_RESOLVED_REQUIREMENTS: usize = 1024;
/// Most entries of [`ResolvedSpace::needed_by`], counting each reason of each ID.
pub const MAX_PROVENANCE_ENTRIES: usize = 8 * 1024;
/// Most scripts, modules and references between them that [`resolve`] looks at.
pub const MAX_TRAVERSAL_STEPS: usize = 32 * 1024;

/// What a scene, script or Script Module uses directly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// Capabilities and Script Modules.
    pub requires: BTreeSet<RequirementId>,
    /// Capabilities and Script Modules that it uses for the visitors who have them, and does
    /// without for others.
    pub optional: BTreeSet<RequirementId>,
    /// Asset packs with files that it shows or plays.
    pub asset_packs: BTreeSet<AssetPackId>,
}

impl Needs {
    pub fn new<R: Into<RequirementId>, A: Into<AssetPackId>>(
        requires: impl IntoIterator<Item = R>,
        asset_packs: impl IntoIterator<Item = A>,
    ) -> Self {
        Self {
            requires: requires.into_iter().map(Into::into).collect(),
            optional: BTreeSet::new(),
            asset_packs: asset_packs.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Clone, Debug)]
struct Module {
    needs: Needs,
    /// It runs on the Shared Core alone, so no galaxy has to support it.
    is_portable: bool,
}

/// The Script Modules and asset packs that Shared Spaces can use.
///
/// The classic base pack is known from the start, as one that every client has installed.
#[derive(Clone, Debug)]
pub struct ModuleLibrary {
    modules: BTreeMap<RequirementId, Module>,
    asset_packs: BTreeMap<AssetPackId, AssetPackRequirement>,
    /// Whether nobody has added the classic base pack, so that it is still the one from the start.
    is_base_implied: bool,
}

/// Why something cannot be added to a [`ModuleLibrary`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LibraryError {
    #[error("`{0}` is a capability of the platform, not a Script Module")]
    NotAScriptModule(RequirementId),
    #[error("the Script Module `{0}` is defined twice")]
    DuplicateModule(RequirementId),
    #[error("the asset pack `{0}` is defined twice")]
    DuplicateAssetPack(AssetPackId),
}

impl Default for ModuleLibrary {
    fn default() -> Self {
        let base = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
        Self {
            modules: BTreeMap::new(),
            asset_packs: [(base.id.clone(), base)].into(),
            is_base_implied: true,
        }
    }
}

impl ModuleLibrary {
    /// Adds a module that takes the support of a visitor's galaxy, such as one that is bound to the
    /// mechanics of its publisher.
    pub fn add_module(&mut self, id: RequirementId, needs: Needs) -> Result<(), LibraryError> {
        self.add(id, needs, false)
    }

    /// Adds a module that runs on the Shared Core alone. What it uses is required of visitors, and
    /// the module itself is not.
    pub fn add_portable_module(
        &mut self,
        id: RequirementId,
        needs: Needs,
    ) -> Result<(), LibraryError> {
        self.add(id, needs, true)
    }

    fn add(
        &mut self,
        id: RequirementId,
        needs: Needs,
        is_portable: bool,
    ) -> Result<(), LibraryError> {
        if id.is_capability() {
            return Err(LibraryError::NotAScriptModule(id));
        }
        if self.modules.contains_key(&id) {
            return Err(LibraryError::DuplicateModule(id));
        }
        self.modules.insert(id, Module { needs, is_portable });
        Ok(())
    }

    pub fn asset_pack(&self, id: &AssetPackId) -> Option<&AssetPackRequirement> {
        self.asset_packs.get(id)
    }

    /// Adds an asset pack, once. The classic base pack can be added as well, in place of the one that is
    /// known from the start, and also counts as added if it is the same.
    pub fn add_asset_pack(&mut self, pack: AssetPackRequirement) -> Result<(), LibraryError> {
        let is_base = pack.id.as_str() == ASSETS_CLASSIC_BASE_V1;
        let is_implied = is_base && std::mem::take(&mut self.is_base_implied);
        if !is_implied && self.asset_packs.contains_key(&pack.id) {
            return Err(LibraryError::DuplicateAssetPack(pack.id));
        }
        self.asset_packs.insert(pack.id.clone(), pack);
        Ok(())
    }
}

/// A script that belongs to one Shared Space and comes with it. What it uses is required of
/// visitors, and the script itself is not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpaceScript {
    pub name: String,
    pub needs: Needs,
}

/// What a Shared Space is made of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpaceDefinition {
    pub scene: Needs,
    /// The Script Modules that the space loads, and the Capabilities it turns on.
    pub uses: BTreeSet<RequirementId>,
    /// Those that it uses for the visitors who have them.
    pub uses_optional: BTreeSet<RequirementId>,
    pub scripts: Vec<SpaceScript>,
    /// What a spectator needs besides what the scene uses, and everything that this uses in turn.
    /// Without it, the space has none.
    pub spectators: Option<BTreeSet<RequirementId>>,
}

/// The part of a Shared Space that a requirement comes from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Needer {
    /// Every Shared Space needs it.
    EverySpace,
    /// The space itself uses it.
    Space,
    Scene,
    /// A script of the space, by name.
    Script(String),
    Module(RequirementId),
}

impl fmt::Display for Needer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EverySpace => f.write_str("every space"),
            Self::Space => f.write_str("the space"),
            Self::Scene => f.write_str("its scene"),
            Self::Script(name) => write!(f, "its script `{name}`"),
            Self::Module(id) => write!(f, "`{id}`"),
        }
    }
}

/// One thing that a Shared Space requires. A requirement and an asset pack with the same name are two.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Required {
    /// A Capability or Script Module.
    Requirement(RequirementId),
    AssetPack(AssetPackId),
}

impl fmt::Display for Required {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Requirement(id) => id.fmt(f),
            Self::AssetPack(id) => id.fmt(f),
        }
    }
}

/// The requirements of a Shared Space, and what each of them comes from.
///
/// It is a copy: later changes to the library do not reach a space that is already running.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedSpace {
    pub requirements: SpaceRequirements,
    /// Every Script Module that the space loads, required, optional or portable.
    pub modules: BTreeSet<RequirementId>,
    /// Those of [`modules`](Self::modules) that are not for everyone, and the entries of
    /// [`SpaceRequirements::optional`] that each is loaded for. It is there for the visitors who have
    /// one of these.
    pub optional_modules: BTreeMap<RequirementId, BTreeSet<RequirementId>>,
    /// Leaves out portable modules and what only an optional one requires.
    pub needed_by: BTreeMap<Required, BTreeSet<Needer>>,
}

/// Why the requirements of a Shared Space cannot be worked out.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("{needed_by} needs the Script Module `{id}`, which is not defined")]
    UnknownModule {
        id: RequirementId,
        needed_by: Needer,
    },
    #[error("{needed_by} uses the asset pack `{id}`, which is not defined")]
    UnknownAssetPack { id: AssetPackId, needed_by: Needer },
    #[error("the Shared Space is too large: it takes more than {} {limit}", .limit.max())]
    TooLarge { limit: ResolveLimit },
}

/// The bound that a Shared Space goes over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveLimit {
    /// [`MAX_RESOLVED_REQUIREMENTS`]
    Requirements,
    /// [`MAX_PROVENANCE_ENTRIES`]
    Provenance,
    /// [`MAX_TRAVERSAL_STEPS`]
    Steps,
}

impl ResolveLimit {
    pub fn max(self) -> usize {
        match self {
            Self::Requirements => MAX_RESOLVED_REQUIREMENTS,
            Self::Provenance => MAX_PROVENANCE_ENTRIES,
            Self::Steps => MAX_TRAVERSAL_STEPS,
        }
    }

    /// Whether `count` is still within the bound.
    fn check(self, count: usize) -> Result<(), ResolveError> {
        if count > self.max() {
            return Err(ResolveError::TooLarge { limit: self });
        }
        Ok(())
    }
}

impl fmt::Display for ResolveLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Requirements => "requirements and asset packs",
            Self::Provenance => "reasons for them",
            Self::Steps => "steps to work out what it requires",
        })
    }
}

/// What is known so far of a [`ResolvedSpace`], within its bounds.
#[derive(Default)]
struct Provenance {
    needed_by: BTreeMap<Required, BTreeSet<Needer>>,
    entries: usize,
}

impl Provenance {
    fn add(&mut self, required: Required, needer: Needer) -> Result<(), ResolveError> {
        if self.needed_by.entry(required).or_default().insert(needer) {
            self.entries += 1;
        }
        ResolveLimit::Requirements.check(self.needed_by.len())?;
        ResolveLimit::Provenance.check(self.entries)
    }
}

/// Follows everything that `space` uses to the end. Modules may depend on each other in a circle. A
/// space or library that is too large for the [`ResolveLimit`]s is refused as soon as that shows.
pub fn resolve(
    space: &SpaceDefinition,
    library: &ModuleLibrary,
) -> Result<ResolvedSpace, ResolveError> {
    let mut walk = Walk {
        library,
        steps: space.scripts.len(),
        provenance: Provenance::default(),
        packs: BTreeMap::new(),
        modules: BTreeSet::new(),
        optional: Vec::new(),
        bindings: 0,
    };
    ResolveLimit::Steps.check(walk.steps)?;
    let itself = Needs {
        requires: space.uses.clone(),
        optional: space.uses_optional.clone(),
        asset_packs: BTreeSet::new(),
    };
    let scripts = space.scripts.iter();
    let open = scripts
        .map(|script| (Needer::Script(script.name.clone()), &script.needs))
        .chain([(Needer::Scene, &space.scene), (Needer::Space, &itself)])
        .collect();

    let spatial = RequirementId::from(SYS_SPATIAL_V1);
    let everywhere = Required::Requirement(spatial.clone());
    walk.provenance.add(everywhere, Needer::EverySpace)?;
    let requires = walk.follow(open, BTreeSet::from([spatial.clone()]), true)?;

    // With the portable modules, which `requires` leaves out.
    let loaded_for_everyone = walk.modules.clone();

    let mut optional: BTreeMap<RequirementId, BTreeSet<RequirementId>> = BTreeMap::new();
    let mut optional_modules: BTreeMap<RequirementId, BTreeSet<RequirementId>> = BTreeMap::new();
    while let Some((id, needer)) = walk.optional.pop() {
        if requires.contains(&id) || loaded_for_everyone.contains(&id) || optional.contains_key(&id)
        {
            continue;
        }
        let needs = Needs::new([id.clone()], [""; 0]);
        let loaded = std::mem::take(&mut walk.modules);
        let takes = walk.follow(vec![(needer, &needs)], BTreeSet::new(), false)?;
        for module in walk.modules.difference(&loaded_for_everyone) {
            let brought_by = optional_modules.entry(module.clone()).or_default();
            brought_by.insert(id.clone());
        }
        walk.modules.extend(loaded);
        ResolveLimit::Requirements.check(walk.modules.len())?;
        let takes: BTreeSet<_> = takes.difference(&requires).cloned().collect();
        walk.bindings += takes.len() + 1;
        ResolveLimit::Requirements.check(walk.bindings)?;
        optional.insert(id, takes);
    }
    // What only spectators need is neither loaded nor needed by the space.
    let packs = std::mem::take(&mut walk.packs);
    let modules = std::mem::take(&mut walk.modules);
    let needed_by = std::mem::take(&mut walk.provenance).needed_by;
    let mut spectators = None;
    if let Some(listed) = &space.spectators {
        // Whoever only watches need not fly.
        let to_watch = space
            .scene
            .requires
            .iter()
            .filter(|id| *id != &RequirementId::from(SYS_FLIGHT_V1));
        let needs = Needs::new(listed.iter().chain(to_watch).cloned(), [""; 0]);
        let open = vec![(Needer::Space, &needs)];
        let requires = walk.follow(open, BTreeSet::from([spatial]), false)?;
        walk.bindings += requires.len();
        ResolveLimit::Requirements.check(walk.bindings)?;
        spectators = Some(requires);
    }
    Ok(ResolvedSpace {
        requirements: SpaceRequirements {
            requires,
            asset_packs: packs.into_values().collect(),
            optional,
            spectators,
        },
        modules,
        optional_modules,
        needed_by,
    })
}

/// What following the uses of a Shared Space has found so far.
struct Walk<'l> {
    library: &'l ModuleLibrary,
    steps: usize,
    provenance: Provenance,
    packs: BTreeMap<AssetPackId, AssetPackRequirement>,
    modules: BTreeSet<RequirementId>,
    /// What something uses for those who have it, and has yet to be followed.
    optional: Vec<(RequirementId, Needer)>,
    /// The IDs in all optional parts and in what spectators need together.
    bindings: usize,
}

impl<'l> Walk<'l> {
    /// Adds what `open` requires, through every dependency, to `requires`. Portable modules are
    /// followed and left out.
    fn follow<'n>(
        &mut self,
        mut open: Vec<(Needer, &'n Needs)>,
        mut requires: BTreeSet<RequirementId>,
        for_everyone: bool,
    ) -> Result<BTreeSet<RequirementId>, ResolveError>
    where
        'l: 'n,
    {
        let library = self.library;
        let mut portable = BTreeSet::new();
        while let Some((needer, needs)) = open.pop() {
            self.steps += needs.requires.len() + needs.optional.len() + needs.asset_packs.len();
            ResolveLimit::Steps.check(self.steps)?;
            for id in &needs.requires {
                if requires.contains(id) || portable.contains(id) {
                    if for_everyone && requires.contains(id) {
                        let required = Required::Requirement(id.clone());
                        self.provenance.add(required, needer.clone())?;
                    }
                    continue;
                }
                let mut is_portable = false;
                if !id.is_capability() {
                    let Some(module) = library.modules.get(id) else {
                        return Err(ResolveError::UnknownModule {
                            id: id.clone(),
                            needed_by: needer,
                        });
                    };
                    self.modules.insert(id.clone());
                    ResolveLimit::Requirements.check(self.modules.len())?;
                    is_portable = module.is_portable;
                    open.push((Needer::Module(id.clone()), &module.needs));
                }
                if is_portable {
                    portable.insert(id.clone());
                    continue;
                }
                requires.insert(id.clone());
                if for_everyone {
                    let required = Required::Requirement(id.clone());
                    self.provenance.add(required, needer.clone())?;
                }
            }
            let optional = needs.optional.iter();
            let optional = optional.map(|id| (id.clone(), needer.clone()));
            self.optional.extend(optional);
            for id in &needs.asset_packs {
                let Some(pack) = library.asset_packs.get(id) else {
                    return Err(ResolveError::UnknownAssetPack {
                        id: id.clone(),
                        needed_by: needer,
                    });
                };
                self.packs.insert(id.clone(), pack.clone());
                let required = Required::AssetPack(id.clone());
                self.provenance.add(required, needer.clone())?;
            }
        }
        Ok(requires)
    }
}
