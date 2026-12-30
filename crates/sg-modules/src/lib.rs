//! What Shared Spaces require, what Origin Galaxies and their players' clients support, and whether
//! the one covers the other (ADR-0008).
//!
//! A Shared Space is a [`SpaceDefinition`]: its scene, its own scripts, and the Script Modules it
//! loads. [`resolve`] works out the [`SpaceRequirements`] from it, through every dependency.
//! [`admit`] compares them with the [`GalaxySupport`] of a visitor's Origin Galaxy and the
//! [`ClientSupport`] of its client, and says in which [`Role`] the visitor enters and which optional
//! modules it brings. Whoever lacks something that every role needs is refused. [`admit_galaxy`] says
//! what is known before there is a client.

mod admission;
mod manifest_ref;
mod naming;
mod resolve;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

pub use admission::{
    admit, admit_galaxy, admit_lacking, check_entry, check_galaxy, Admission, Role,
};
pub use manifest_ref::{is_valid_manifest_url, ManifestRefError, SignedManifestRef};
pub use naming::{is_galaxy_id, Name, Owner, Where};
pub use resolve::{
    resolve, LibraryError, ModuleLibrary, Needer, Needs, Required, ResolveError, ResolveLimit,
    ResolvedSpace, SpaceDefinition, SpaceScript, MAX_PROVENANCE_ENTRIES, MAX_RESOLVED_REQUIREMENTS,
    MAX_TRAVERSAL_STEPS,
};

/// Presence, movement, spatial chat, emotes, postures and SUI. Every Shared Space requires it.
pub const SYS_SPATIAL_V1: &str = "sg.shared.capability.spatial.v1";
/// Streams the asset packs that a Shared Space uses to clients that do not have them installed.
pub const SYS_ASSETS_STREAM_V1: &str = "sg.client.capability.assets_stream.v1";
/// Shows buffs that the client files do not have, from the definitions of the asset packs that the client
/// has. Without it, a client knows only the buffs of its own galaxy.
pub const SYS_SUPPLEMENTAL_BUFFS_V1: &str = "sg.client.capability.supplemental_buffs.v1";
/// Objects, animations, sounds, effects and notices that come from the Shared Space itself.
pub const SYS_SCENE_V1: &str = "sg.shared.capability.scene.v1";
/// Loads the world that a scene describes, with its terrain and any number of buildings, instead of
/// one that the Origin Galaxy has. The Shared Core checks how visitors move in it.
pub const SYS_WORLD_V1: &str = "sg.shared.capability.world.v1";
/// Passes events of an Origin Galaxy on to the Shared Spaces that its players visit.
pub const SYS_EVENTS_V1: &str = "sg.server.capability.events.v1";
/// Runs the abilities and mechanics of an Origin Galaxy for a Shared Space, on the unsaved doubles of
/// its players: commands, triggers, rules, calls and tables.
pub const SYS_DOUBLE_HOOKS_V1: &str = "sg.server.capability.double_hooks.v1";
/// Shows what the scripts of a Shared Space make up: attribute bars, states, floating text, acts.
pub const SYS_GAMEPLAY_DISPLAY_V1: &str = "sg.shared.capability.gameplay_display.v1";
/// Ships that turn and move in every direction, and what they fire. It has no rules of combat: who is
/// hit, and what that means, is up to scripts.
pub const SYS_FLIGHT_V1: &str = "sg.shared.capability.flight.v1";
/// The asset pack with the species, wearables and interiors shared by every SWG lineage.
pub const ASSETS_CLASSIC_BASE_V1: &str = "sg.shared.assets.classic_base.v1";
/// What the names of the asset packs begin with that each stand for one world of the game client.
pub const INSTALLED_WORLD_PREFIX: &str = "sg.shared.assets.world.";

macro_rules! versioned_id {
    ($(#[$meta:meta])* $name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        $(#[$meta])*
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<&str> for $name {
            fn from(id: &str) -> Self {
                Self(id.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(id: String) -> Self {
                Self(id)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

versioned_id! {
    /// Identifies something a Shared Space can require: a Capability,
    /// `<owner>.<where>.capability.<name>.v<N>`, or a Script Module,
    /// `<owner>.server.script.<name>.v<N>` (ADR-0013). The version is part of the identity, so
    /// `sg.shared.capability.mail.v1` and `sg.shared.capability.mail.v2` are unrelated.
    ///
    /// Deserializing one validates it. Use [`parse`](Self::parse) for other input from outside.
    #[serde(try_from = "UncheckedRequirementId")]
    RequirementId
}

versioned_id! {
    /// Identifies a versioned asset pack, `<owner>.shared.assets.<name>.v<N>`: a set of real client
    /// files (ADR-0010). Packs follow from the scene, scripts and modules that use them.
    #[serde(transparent)]
    AssetPackId
}

/// Why something cannot be a [`RequirementId`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub struct InvalidRequirementId(pub String);

impl fmt::Display for InvalidRequirementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(id) = self;
        if let Ok(current) = RequirementId::parse_legacy(id) {
            return write!(f, "`{id}` is an old name: it is `{current}` now");
        }
        write!(
            f,
            "`{id}` is not a requirement: expected `<owner>.<where>.capability.<name>.v<N>` or \
             `<owner>.server.script.<name>.v<N>` in lowercase, where the owner is `sg`, `space`, \
             `community.<author>` or a galaxy"
        )
    }
}

/// Why something cannot be the name of an asset pack.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub struct InvalidAssetPackId(pub String);

impl fmt::Display for InvalidAssetPackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(id) = self;
        let current = AssetPackId::from_legacy(id);
        if current.as_str() != id {
            return write!(f, "`{id}` is an old name: it is `{current}` now");
        }
        write!(
            f,
            "`{id}` is not an asset pack: expected `<owner>.shared.assets.<name>.v<N>` in lowercase"
        )
    }
}

impl RequirementId {
    pub fn parse(id: &str) -> Result<Self, InvalidRequirementId> {
        let known = Name::parse(id).is_some_and(|name| match name.kind {
            "capability" => true,
            // Script Modules run on the Shared Core, and nowhere else.
            "script" => name.place == Where::Server,
            _ => false,
        });
        match known {
            true => Ok(Self(id.to_owned())),
            false => Err(InvalidRequirementId(id.to_owned())),
        }
    }

    /// Reads a name from before ADR-0013: `cap.*`, `core.*` or `sys.*` for a Capability, and
    /// `script.*` for a Script Module.
    pub fn parse_legacy(id: &str) -> Result<Self, InvalidRequirementId> {
        naming::current_requirement(id)
            .and_then(|current| Self::parse(&current).ok())
            .ok_or_else(|| InvalidRequirementId(id.to_owned()))
    }

    /// The parts of the name, or nothing if it is no valid one.
    pub fn name(&self) -> Option<Name<'_>> {
        Name::parse(&self.0)
    }

    /// Whether this is a Capability and not a Script Module.
    pub fn is_capability(&self) -> bool {
        self.name().is_some_and(|name| name.kind == "capability")
    }

    /// Whether the player's client has to support it as well as the galaxy. What runs on servers
    /// alone, such as every Script Module, takes only the galaxy; the Capabilities that a module
    /// uses are requirements too.
    pub fn needs_client(&self) -> bool {
        !matches!(self.name(), Some(name) if name.place == Where::Server)
    }

    /// Whether only one Origin Galaxy can publish it, and be the one that supports it.
    pub fn is_first_party(&self) -> bool {
        self.publisher().is_some()
    }

    /// The Origin Galaxy that publishes it, `<galaxy>.<where>.<kind>.<name>.v<N>`.
    pub fn publisher(&self) -> Option<&str> {
        match self.name()?.owner {
            Owner::Galaxy(galaxy) => Some(galaxy),
            _ => None,
        }
    }

    /// Whether `galaxy` can say that it supports this. For what a galaxy publishes, that takes its
    /// publisher.
    pub fn can_be_supported_by(&self, galaxy: &str) -> bool {
        self.publisher().is_none_or(|publisher| publisher == galaxy)
    }
}

impl AssetPackId {
    pub fn parse(id: &str) -> Result<Self, InvalidAssetPackId> {
        match Name::parse(id) {
            Some(name) if name.kind == "assets" && name.place == Where::Shared => {
                Ok(Self(id.to_owned()))
            }
            _ => Err(InvalidAssetPackId(id.to_owned())),
        }
    }

    /// Reads an ID that may date from before ADR-0013, when packs were named `content.*` or
    /// `assets.*`.
    pub fn from_legacy(id: &str) -> Self {
        Self::parse_legacy(id).unwrap_or_else(|_| Self(id.to_owned()))
    }

    /// Like [`from_legacy`](Self::from_legacy), but fails for an old name that has no valid one today,
    /// such as one that is too long now. Any other text stays as it is.
    pub fn parse_legacy(id: &str) -> Result<Self, InvalidAssetPackId> {
        match naming::current_asset_pack(id) {
            Some(current) => Self::parse(&current).map_err(|_| InvalidAssetPackId(id.to_owned())),
            None => Ok(Self(id.to_owned())),
        }
    }

    /// The parts of the name, or nothing if it is no valid one.
    pub fn name(&self) -> Option<Name<'_>> {
        Name::parse(&self.0)
    }

    /// Whoever publishes it, if that is a galaxy or somebody from the community.
    pub fn publisher(&self) -> Option<&str> {
        match self.name()?.owner {
            Owner::Galaxy(publisher) | Owner::Community(publisher) => Some(publisher),
            Owner::Platform | Owner::Space => None,
        }
    }
}

#[derive(Deserialize)]
struct UncheckedRequirementId(String);

impl TryFrom<UncheckedRequirementId> for RequirementId {
    type Error = InvalidRequirementId;

    fn try_from(UncheckedRequirementId(id): UncheckedRequirementId) -> Result<Self, Self::Error> {
        Self::parse(&id)
    }
}

/// An asset pack that a Shared Space uses, and where it can be streamed from, if anywhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPackRequirement {
    pub id: AssetPackId,
    /// The pack's stream manifest. Without one, the pack must be installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_manifest: Option<SignedManifestRef>,
    /// Optional fingerprint that an installed pack must match exactly: of its list of templates, or
    /// of all its files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_hash: Option<String>,
}

impl AssetPackRequirement {
    /// An asset pack that every visitor must have installed.
    pub fn local(id: impl Into<AssetPackId>) -> Self {
        Self {
            id: id.into(),
            stream_manifest: None,
            catalog_hash: None,
        }
    }

    /// An asset pack that clients can also fetch on entry.
    pub fn streamable(id: impl Into<AssetPackId>, manifest: SignedManifestRef) -> Self {
        Self {
            id: id.into(),
            stream_manifest: Some(manifest),
            catalog_hash: None,
        }
    }

    /// Requires a matching fingerprint of an installed pack. An empty string clears it.
    pub fn with_catalog_hash(mut self, catalog_hash: impl Into<String>) -> Self {
        let hash = catalog_hash.into();
        self.catalog_hash = (!hash.is_empty()).then_some(hash);
        self
    }
}

/// Everything a visitor of a Shared Space needs. [`resolve`] works it out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceRequirements {
    /// Capabilities and Script Modules. [`SYS_SPATIAL_V1`] is required whether listed or not.
    pub requires: BTreeSet<RequirementId>,
    /// The asset packs that the space uses, whatever the role of a visitor.
    #[serde(default)]
    pub asset_packs: Vec<AssetPackRequirement>,
    /// Modules and Capabilities that the space uses for those who have them, and what each one takes
    /// beyond `requires`. Nobody is refused for one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub optional: BTreeMap<RequirementId, BTreeSet<RequirementId>>,
    /// What it takes instead of `requires` to enter as a spectator. Without it, the space has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectators: Option<BTreeSet<RequirementId>>,
}

impl SpaceRequirements {
    /// [`SYS_SPATIAL_V1`] and the given requirements.
    pub fn new<R: Into<RequirementId>>(
        requires: impl IntoIterator<Item = R>,
        asset_packs: impl IntoIterator<Item = AssetPackRequirement>,
    ) -> Self {
        let spatial = RequirementId::from(SYS_SPATIAL_V1);
        Self {
            requires: requires
                .into_iter()
                .map(Into::into)
                .chain([spatial])
                .collect(),
            asset_packs: asset_packs.into_iter().collect(),
            ..Self::default()
        }
    }
}

/// What an Origin Galaxy supports. Its players' clients cannot exceed it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GalaxySupport {
    /// Capabilities and Script Modules.
    pub supports: BTreeSet<RequirementId>,
    /// The asset packs that the galaxy's own client files include.
    #[serde(default)]
    pub asset_packs: BTreeSet<AssetPackId>,
}

impl GalaxySupport {
    pub fn new<R: Into<RequirementId>, A: Into<AssetPackId>>(
        supports: impl IntoIterator<Item = R>,
        asset_packs: impl IntoIterator<Item = A>,
    ) -> Self {
        Self {
            supports: supports.into_iter().map(Into::into).collect(),
            asset_packs: asset_packs.into_iter().map(Into::into).collect(),
        }
    }
}

/// An asset pack that a player's client has installed, as part of its galaxy's files or as a mod.
///
/// A client may claim a pack more than once, with each fingerprint that its files have.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPackClaim {
    pub id: AssetPackId,
    /// Optional fingerprint of the installed files, of either kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_hash: Option<String>,
}

impl AssetPackClaim {
    pub fn new(id: impl Into<AssetPackId>, catalog_hash: Option<String>) -> Self {
        Self {
            id: id.into(),
            catalog_hash: catalog_hash.filter(|hash| !hash.is_empty()),
        }
    }

    /// Whether an installed pack is the one that a space requires, as far as that says which.
    pub fn satisfies(&self, pack: &AssetPackRequirement) -> bool {
        self.id == pack.id
            && (pack.pinned_hash().is_none() || self.catalog_hash.as_deref() == pack.pinned_hash())
    }
}

impl AssetPackRequirement {
    fn pinned_hash(&self) -> Option<&str> {
        self.catalog_hash.as_deref().filter(|hash| !hash.is_empty())
    }
}

/// What one player's client supports. Two players of the same Origin Galaxy can differ.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientSupport {
    pub capabilities: BTreeSet<RequirementId>,
    #[serde(default)]
    pub asset_packs: Vec<AssetPackClaim>,
}

impl ClientSupport {
    pub fn new<R: Into<RequirementId>>(
        capabilities: impl IntoIterator<Item = R>,
        asset_packs: impl IntoIterator<Item = AssetPackClaim>,
    ) -> Self {
        Self {
            capabilities: capabilities.into_iter().map(Into::into).collect(),
            asset_packs: asset_packs.into_iter().collect(),
        }
    }

    /// The support of a client that nobody said anything about. It has the files that its galaxy's
    /// client files include, in no known version, and no Capability but [`SYS_SPATIAL_V1`]. So it
    /// streams nothing.
    pub fn undeclared(galaxy: &GalaxySupport) -> Self {
        let packs = galaxy.asset_packs.iter();
        Self::new(
            [SYS_SPATIAL_V1],
            packs.map(|id| AssetPackClaim::new(id.clone(), None)),
        )
    }
}

/// What one party lacks for a Shared Space.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingSupport {
    #[serde(default)]
    pub requirements: Vec<RequirementId>,
    #[serde(default)]
    pub asset_packs: Vec<AssetPackId>,
}

impl MissingSupport {
    pub fn is_empty(&self) -> bool {
        self.requirements.is_empty() && self.asset_packs.is_empty()
    }
}

/// The names of everything missing, or `nothing`.
impl fmt::Display for MissingSupport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let requirements = self.requirements.iter().map(RequirementId::as_str);
        let packs = self.asset_packs.iter().map(AssetPackId::as_str);
        let names: Vec<&str> = requirements.chain(packs).collect();
        if names.is_empty() {
            return f.write_str("nothing");
        }
        f.write_str(&names.join(", "))
    }
}

/// Why a visitor cannot enter a Shared Space, or not as a participant. Names everything that is
/// missing at once, and whether the Origin Galaxy or the player's own client would have to change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error(
    "this Shared Space has requirements that are not supported: \
     the Origin Galaxy lacks {galaxy}, the player's client lacks {client}"
)]
pub struct EntryRejection {
    pub galaxy: MissingSupport,
    pub client: MissingSupport,
}

impl EntryRejection {
    pub fn is_empty(&self) -> bool {
        self.galaxy.is_empty() && self.client.is_empty()
    }
}
