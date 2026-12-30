//! Who enters a Shared Space, and as what.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    AssetPackId, AssetPackRequirement, ClientSupport, EntryRejection, GalaxySupport, RequirementId,
    SpaceRequirements, SYS_ASSETS_STREAM_V1, SYS_SPATIAL_V1,
};

/// How a visitor takes part in a Shared Space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Has everything the space requires.
    #[default]
    Participant,
    /// Lacks some of it, and watches.
    Spectator,
}

/// How a visitor enters a Shared Space.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Admission {
    pub role: Role,
    /// The optional modules and Capabilities that it has everything for. A spectator has none.
    pub modules: BTreeSet<RequirementId>,
    /// What a spectator lacks to be a participant. Empty for a participant.
    pub missing: EntryRejection,
}

/// Admits a visitor whose Origin Galaxy and client support everything the Shared Space requires, or
/// else, if the space has spectators, everything it requires of those. A refusal names what a
/// participant lacks.
///
/// What is named `*.server.*`, as every Script Module and some Capabilities are, needs only the
/// galaxy's support. The rest needs that of the client as well. An asset pack is covered in one of
/// three ways:
///
/// - The client has it installed as part of its galaxy's files, with the pinned fingerprint if there
///   is one.
/// - The client has the published pack installed as a mod, with the pinned fingerprint. The galaxy
///   need not know it: its signed manifest says what is in it.
/// - Both can stream, and the pack is published.
///
/// Without `client`, the visitor's client is one that is [undeclared](ClientSupport::undeclared). It
/// never gets a Capability from its galaxy.
pub fn admit(
    galaxy: &GalaxySupport,
    client: Option<&ClientSupport>,
    space: &SpaceRequirements,
) -> Result<Admission, EntryRejection> {
    admit_lacking(galaxy, client, space, &BTreeSet::new())
}

/// Like [`admit`], for a client that has to do without some of what the scene shows from the asset packs
/// `lacking`, even if it has some version of them. It can only watch, in a space with spectators, and is
/// told that it lacks them.
pub fn admit_lacking(
    galaxy: &GalaxySupport,
    client: Option<&ClientSupport>,
    space: &SpaceRequirements,
    lacking: &BTreeSet<AssetPackId>,
) -> Result<Admission, EntryRejection> {
    let undeclared;
    let client = match client {
        Some(client) => client,
        None => {
            undeclared = ClientSupport::undeclared(galaxy);
            &undeclared
        }
    };
    in_some_role(galaxy, Some(client), space, lacking)
}

/// How players of an Origin Galaxy could enter with a client that has everything their galaxy
/// supports. This is for lists of Shared Spaces, where no client is known yet. It admits nobody:
/// that takes [`admit`].
///
/// A pinned pack that cannot be streamed is missing from the client, since nobody vouches for its
/// files. A published one can be installed as a mod, so it is missing from the client only, whether
/// or not the galaxy has it.
///
/// If only the packs of a client stand between a galaxy's players and watching, the refusal names
/// those and not what participants lack.
pub fn admit_galaxy(
    galaxy: &GalaxySupport,
    space: &SpaceRequirements,
) -> Result<Admission, EntryRejection> {
    in_some_role(galaxy, None, space, &BTreeSet::new())
}

/// Whether [`admit`] lets the visitor in, in whichever role.
pub fn check_entry(
    galaxy: &GalaxySupport,
    client: Option<&ClientSupport>,
    space: &SpaceRequirements,
) -> Result<(), EntryRejection> {
    admit(galaxy, client, space).map(drop)
}

/// Whether [`admit_galaxy`] lets the galaxy's players in, in whichever role.
pub fn check_galaxy(
    galaxy: &GalaxySupport,
    space: &SpaceRequirements,
) -> Result<(), EntryRejection> {
    admit_galaxy(galaxy, space).map(drop)
}

fn in_some_role(
    galaxy: &GalaxySupport,
    client: Option<&ClientSupport>,
    space: &SpaceRequirements,
    lacking: &BTreeSet<AssetPackId>,
) -> Result<Admission, EntryRejection> {
    let packs = &space.asset_packs;
    let mut missing = compare(galaxy, client, &space.requires, packs);
    for pack in lacking {
        if !missing.client.asset_packs.contains(pack) {
            missing.client.asset_packs.push(pack.clone());
        }
    }
    if missing.is_empty() {
        let covered = |takes| compare(galaxy, client, takes, &[]).is_empty();
        let optional = space.optional.iter().filter(|(_, takes)| covered(takes));
        return Ok(Admission {
            role: Role::Participant,
            modules: optional.map(|(id, _)| id.clone()).collect(),
            missing,
        });
    }
    let Some(spectators) = &space.spectators else {
        return Err(missing);
    };
    let to_watch = compare(galaxy, client, spectators, packs);
    if to_watch.is_empty() {
        return Ok(Admission {
            role: Role::Spectator,
            modules: BTreeSet::new(),
            missing,
        });
    }
    if client.is_none() && to_watch.galaxy.is_empty() {
        return Err(to_watch);
    }
    Err(missing)
}

/// Without `client`, what its galaxy supports counts for it.
fn compare(
    galaxy: &GalaxySupport,
    client: Option<&ClientSupport>,
    requires: &BTreeSet<RequirementId>,
    asset_packs: &[AssetPackRequirement],
) -> EntryRejection {
    let spatial = RequirementId::from(SYS_SPATIAL_V1);
    let stream = RequirementId::from(SYS_ASSETS_STREAM_V1);
    let listed = requires.iter().filter(|id| **id != spatial);
    let mut rejection = EntryRejection::default();
    for id in [&spatial].into_iter().chain(listed) {
        if !galaxy.supports.contains(id) {
            rejection.galaxy.requirements.push(id.clone());
        }
        if client.is_some_and(|client| id.needs_client() && !client.capabilities.contains(id)) {
            rejection.client.requirements.push(id.clone());
        }
    }

    for pack in asset_packs {
        let published = pack.stream_manifest.is_some();
        let galaxy_has = galaxy.asset_packs.contains(&pack.id);
        let galaxy_streams = published && galaxy.supports.contains(&stream);
        // A player can have it as a mod, and prove which one, whatever the galaxy has.
        let mod_counts = published && pack.pinned_hash().is_some();
        let galaxy_accepts = galaxy_has || mod_counts;
        let (client_has, client_streams) = match client {
            Some(client) => (
                client.asset_packs.iter().any(|claim| claim.satisfies(pack)),
                published && client.capabilities.contains(&stream),
            ),
            None => (galaxy_has && pack.pinned_hash().is_none(), galaxy_streams),
        };
        if (galaxy_accepts && client_has) || (galaxy_streams && client_streams) {
            continue;
        }
        let galaxy_lacks = !galaxy_accepts && !galaxy_streams;
        // Where each could take the pack in a way that the other cannot, the one without the files
        // has to change.
        if galaxy_lacks || (client_has && !galaxy_accepts) {
            rejection.galaxy.asset_packs.push(pack.id.clone());
        }
        let client_lacks = !client_has && !client_streams;
        if (client.is_some() && client_lacks) || (galaxy_accepts && !client_has) {
            rejection.client.asset_packs.push(pack.id.clone());
        }
    }
    rejection
}
