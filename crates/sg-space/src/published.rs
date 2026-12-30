//! Asset packs that Origin Galaxies publish so that players of other galaxies can see their
//! characters as they are. The Shared Core only passes on where to get them. Entry never depends
//! on one.

use std::collections::{BTreeMap, BTreeSet};

use sg_assets::manifest::parse_ed25519_signature;
use sg_modules::{is_valid_manifest_url, AssetPackId, Owner};
use sg_proto::{ErrorCode, ErrorResponse, StreamManifestDescriptor};

/// How many packs one Origin Galaxy may publish.
pub const MAX_PUBLISHED_PACKS: usize = 8;

/// How many packs one visitor is told of.
pub const MAX_OPTIONAL_PACKS: usize = 16;

/// Bounds what one connection can make every visitor receive.
const MAX_DESCRIPTOR_BYTES: usize = 1024;

#[derive(Debug, Default)]
pub(crate) struct PublishedPacks {
    allow_loopback_http: bool,
    by_origin: BTreeMap<String, Vec<StreamManifestDescriptor>>,
}

/// Whether an asset pack has a name that belongs to this Origin Galaxy.
fn is_from(origin: &str, pack: &str) -> bool {
    let pack = AssetPackId::parse(pack);
    pack.is_ok_and(|pack| {
        pack.name()
            .is_some_and(|name| name.owner == Owner::Galaxy(origin))
    })
}

impl PublishedPacks {
    pub fn allow_loopback_http(&mut self, allow: bool) {
        self.allow_loopback_http = allow;
    }

    /// Replaces what an Origin Galaxy publishes, and binds it to that galaxy, which has to be the
    /// one that signs it.
    pub fn set(
        &mut self,
        origin: &str,
        published: &[StreamManifestDescriptor],
    ) -> Result<(), ErrorResponse> {
        let refused =
            |reason: String| Err(ErrorResponse::new(ErrorCode::InvalidPublishedPack, reason));
        if published.len() > MAX_PUBLISHED_PACKS {
            return refused(format!(
                "an Origin Galaxy may publish at most {MAX_PUBLISHED_PACKS} asset packs"
            ));
        }
        let own_name = format!("{origin}.shared.assets.");
        let mut seen = BTreeSet::new();
        let mut packs = Vec::with_capacity(published.len());
        for pack in published {
            let id = &pack.pack_id;
            let length = [id, &pack.manifest_url, &pack.signature, &pack.catalog_hash];
            if length.iter().map(|field| field.len()).sum::<usize>() > MAX_DESCRIPTOR_BYTES {
                return refused("the description of a published asset pack is too long".into());
            }
            // Otherwise a galaxy could take the name of another's pack.
            if !id.starts_with(&own_name) || !is_from(origin, id) {
                return refused(format!(
                    "published asset pack `{id}` must be named `{own_name}<name>.v<N>`"
                ));
            }
            if !seen.insert(id) {
                return refused(format!("asset pack `{id}` is published twice"));
            }
            if !pack.origin_galaxy_id.is_empty() && pack.origin_galaxy_id != origin {
                return refused(format!(
                    "published asset pack `{id}` must be signed by `{origin}`"
                ));
            }
            if !is_valid_manifest_url(&pack.manifest_url, self.allow_loopback_http) {
                return refused(format!(
                    "published asset pack `{id}` has no valid `https://` manifest URL"
                ));
            }
            if parse_ed25519_signature(&pack.signature).is_err() {
                return refused(format!(
                    "published asset pack `{id}` must have a valid `ed25519:<base64url>` signature"
                ));
            }
            packs.push(StreamManifestDescriptor {
                origin_galaxy_id: origin.to_owned(),
                ..pack.clone()
            });
        }
        if packs.is_empty() {
            self.by_origin.remove(origin);
        } else {
            self.by_origin.insert(origin.to_owned(), packs);
        }
        Ok(())
    }

    pub fn clear(&mut self, origin: &str) {
        self.by_origin.remove(origin);
    }

    /// What helps a visitor of a space where players of the galaxies in `present` are: first their
    /// packs, then those of galaxies whose players may still arrive. The packs that the space
    /// requires are not optional.
    pub fn optional_for(
        &self,
        present: &BTreeSet<String>,
        required: &[String],
    ) -> Vec<StreamManifestDescriptor> {
        let of_galaxies = |here: bool| {
            let galaxies = self.by_origin.iter();
            galaxies.filter(move |(origin, _)| present.contains(*origin) == here)
        };
        of_galaxies(true)
            .chain(of_galaxies(false))
            .flat_map(|(_, packs)| packs)
            .filter(|pack| !required.contains(&pack.pack_id))
            .take(MAX_OPTIONAL_PACKS)
            .cloned()
            .collect()
    }
}
