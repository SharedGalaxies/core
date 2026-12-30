//! A visitor's Character Shell reduced to what the local game client can display.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sg_adapter_common::badge::{plain_name, GalaxyBadges};
use sg_adapter_common::content_catalog::{
    classic_base_catalog, classic_templates, normalize_template_path, ContentCatalog,
    DroppedWearable, TemplateKind,
};
use sg_adapter_common::installed::InstalledFiles;
use sg_assets::{swg_crc32_normalized, AssetManifest, ManifestTemplateKind, SignedAssetManifest};
use sg_modules::{AssetPackId, ASSETS_CLASSIC_BASE_V1, INSTALLED_WORLD_PREFIX};
use sg_proto::{
    CharacterShell, ClientSupport, SceneEntity, SceneWorld, ShipLook, StreamManifestDescriptor,
};

use crate::wire::encode_customization;

/// More slots than any species has. Bounds what one shell can make the adapter send.
const MAX_WEARABLES: usize = 32;

/// A worn item whose template the local client is known to have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentedWearable {
    pub template_path: String,
    pub template_crc: u32,
    /// Customization in the client's string form.
    pub appearance: String,
}

/// Everything the local client is told about a visitor's looks.
#[derive(Clone, Debug, PartialEq)]
pub struct PresentedCharacter {
    /// The character's name alone, without line breaks or color codes. For chat and logs.
    pub display_name: String,
    /// The name for the creature object, which clients draw above its head. It has a second line
    /// with the badge of the character's Origin Galaxy if that is not the clients' own.
    pub overhead_name: String,
    pub species_path: String,
    pub species_crc: u32,
    pub scale: f32,
    /// Customization in the client's string form.
    pub appearance: String,
    pub wearables: Vec<PresentedWearable>,
    /// Items left out because the local client does not have them.
    pub dropped: Vec<DroppedWearable>,
}

/// How a client builds an object from its template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectForm {
    Creature,
    Tangible,
    Weapon,
    /// Exists in space only.
    Ship,
    /// Scenery without any state.
    Static,
}

impl ObjectForm {
    /// The form of the objects with a canonical template path. `None` for what cannot stand in a
    /// scene by itself, such as a terrain or the cells of a building.
    fn of(path: &str) -> Option<Self> {
        let folder = path.strip_prefix("object/")?.split('/').next()?;
        Some(match folder {
            "creature" | "mobile" => Self::Creature,
            "tangible" => Self::Tangible,
            "weapon" => Self::Weapon,
            "ship" => Self::Ship,
            "static" => Self::Static,
            _ => return None,
        })
    }
}

/// An object of a Shared Space's scene whose template the local client is known to have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentedObject {
    /// The template's path on the client.
    pub template_path: String,
    pub template_crc: u32,
    pub form: ObjectForm,
    /// Without line breaks or color codes. Can be empty.
    pub name: String,
}

/// A template as the local client has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentedTemplate {
    pub path: String,
    pub crc: u32,
}

/// Decides what of a Character Shell reaches the local client.
///
/// Every template passes the [`ContentCatalog`] first. A client that receives one wearable it does
/// not know stops building the whole outfit, so unknown items must never reach the wire.
///
/// Clients of one galaxy can differ in what they streamed, so a presenter with mounted asset
/// packs speaks for the client that mounted them and no other.
#[derive(Clone, Debug)]
pub struct Presenter {
    /// What the local client has on disk.
    catalog: Arc<ContentCatalog>,
    /// The [`AssetManifest::files_hash`] of each pack in `catalog` that came with a manifest. Older
    /// and newer files can have the same templates, so the catalog cannot tell.
    installed_files: BTreeMap<AssetPackId, String>,
    /// Asset packs to take from `catalog`.
    admitted: BTreeSet<AssetPackId>,
    fallback_species: String,
    /// What else the local client has on disk.
    files: Arc<InstalledFiles>,
    /// Asset packs the client streamed. None of them is in `admitted`.
    mounted: BTreeMap<AssetPackId, MountedPack>,
    /// Files of worlds in asset packs whose manifest is known, streamed or not.
    world_files: BTreeMap<AssetPackId, WorldFiles>,
    badges: GalaxyBadges,
}

/// The terrains and environment tables that the manifest of an asset pack lists, by canonical path.
type WorldFiles = BTreeMap<String, WorldFile>;

#[derive(Clone, Debug)]
struct WorldFile {
    /// The path on the client.
    path: String,
    /// Lowercase hex SHA-256 digest.
    sha256: String,
}

/// The templates of a streamed asset pack by canonical path.
type MountedPack = BTreeMap<String, MountedTemplate>;

#[derive(Clone, Debug)]
struct MountedTemplate {
    /// `shared/<origin_galaxy_id>/...`
    path: String,
    crc: u32,
    kind: TemplateKind,
}

/// The catalog cannot display the species that stands in for unknown ones.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("fallback species {0:?} is not in an admitted asset pack")]
pub struct UnknownFallbackSpecies(pub String);

/// Why the templates of an asset pack manifest cannot be used beside those already known.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ManifestConflict {
    #[error("`{pack}` declares {path:?} as {kind:?}, which is {held_as:?} in `{held_by}`")]
    Path {
        pack: AssetPackId,
        path: String,
        kind: TemplateKind,
        held_by: AssetPackId,
        held_as: TemplateKind,
    },
    #[error("the CRC {crc:#010x} of {path:?} in `{pack}` belongs to {held_by:?}")]
    Crc {
        pack: AssetPackId,
        path: String,
        crc: u32,
        held_by: String,
    },
    #[error("`{0}` is in the local catalog already")]
    AlreadyCatalogued(AssetPackId),
    #[error(transparent)]
    Fallback(#[from] UnknownFallbackSpecies),
}

impl Presenter {
    /// A presenter for the templates of `catalog` that belong to the `admitted` asset packs.
    pub fn new(
        catalog: ContentCatalog,
        admitted: BTreeSet<AssetPackId>,
        fallback_species: impl Into<String>,
    ) -> Result<Self, UnknownFallbackSpecies> {
        Self {
            catalog: Arc::new(catalog),
            installed_files: BTreeMap::new(),
            admitted,
            fallback_species: fallback_species.into(),
            files: Arc::default(),
            mounted: BTreeMap::new(),
            world_files: BTreeMap::new(),
            badges: GalaxyBadges::default(),
        }
        .checked()
    }

    /// The fallback species always comes from the local catalog.
    fn checked(self) -> Result<Self, UnknownFallbackSpecies> {
        let fallback = &self.fallback_species;
        match self.catalog.resolve_species(fallback, &self.admitted) {
            Some(_) => Ok(self),
            None => Err(UnknownFallbackSpecies(self.fallback_species)),
        }
    }

    /// A presenter for `sg.shared.assets.classic_base.v1` alone.
    pub fn classic() -> Self {
        let admitted = [AssetPackId::from(ASSETS_CLASSIC_BASE_V1)].into();
        Self::new(
            classic_base_catalog(),
            admitted,
            classic_templates::SPECIES_HUMAN_MALE,
        )
        .expect("the classic catalog has human males")
    }

    /// The same presenter with other badges for visitors from other galaxies.
    pub fn with_badges(mut self, badges: GalaxyBadges) -> Self {
        self.badges = badges;
        self
    }

    /// The same presenter for clients of the given galaxy, whose own characters need no badge.
    /// The adapters call this with the galaxy they connect to the Shared Core for.
    pub(crate) fn for_galaxy(mut self, origin_galaxy_id: &str) -> Self {
        self.badges = self.badges.with_home(origin_galaxy_id);
        self
    }

    /// The same presenter for clients with these files, whose object templates then count as part
    /// of `sg.shared.assets.classic_base.v1`.
    pub(crate) fn with_files(mut self, files: Arc<InstalledFiles>) -> Self {
        self.files = files;
        self
    }

    /// Everything the local client has on disk.
    pub fn catalog(&self) -> &ContentCatalog {
        &self.catalog
    }

    /// The hash of the files that the local client has of `pack`, if its manifest was
    /// [installed](Self::with_installed).
    pub(crate) fn installed_files(&self, pack: &AssetPackId) -> Option<&str> {
        self.installed_files.get(pack).map(String::as_str)
    }

    /// The asset packs this presenter takes from the local catalog.
    pub fn admitted(&self) -> &BTreeSet<AssetPackId> {
        &self.admitted
    }

    /// The same presenter without the asset packs that are not in `packs`.
    pub fn limited_to(
        &self,
        packs: &BTreeSet<AssetPackId>,
    ) -> Result<Self, UnknownFallbackSpecies> {
        let mut presenter = self.clone();
        presenter.admitted.retain(|pack| packs.contains(pack));
        presenter.mounted.retain(|pack, _| packs.contains(pack));
        presenter.checked()
    }

    /// The presenter for a client that also mounted the asset packs of verified `manifests`.
    /// They replace local versions of the same packs.
    pub fn with_mounted<'a>(
        &self,
        manifests: impl IntoIterator<Item = &'a AssetManifest>,
    ) -> Result<Self, ManifestConflict> {
        let mut presenter = self.clone();
        for manifest in manifests {
            let pack = &manifest.asset_pack_id;
            presenter.check_conflicts(manifest, |template| template.mounted_crc)?;
            let templates = manifest.templates.iter().map(|template| {
                let mounted = MountedTemplate {
                    path: template.mounted_path.clone(),
                    crc: template.mounted_crc,
                    kind: template_kind(template.kind),
                };
                (normalize_template_path(&template.canonical_path), mounted)
            });
            presenter.mounted.insert(pack.clone(), templates.collect());
            let files = world_files(manifest, |mounted, _| mounted);
            presenter.world_files.insert(pack.clone(), files);
            presenter.admitted.remove(pack);
        }
        Ok(presenter.checked()?)
    }

    /// The presenter for clients that have the asset pack of a verified `manifest` on disk,
    /// under its canonical paths, as those of the galaxy that made it do.
    pub fn with_installed(&self, manifest: &AssetManifest) -> Result<Self, ManifestConflict> {
        let pack = &manifest.asset_pack_id;
        // The catalog does not know a pack without templates.
        if self.catalog.pack_hash(pack).is_some() || self.installed_files.contains_key(pack) {
            return Err(ManifestConflict::AlreadyCatalogued(pack.clone()));
        }
        self.check_conflicts(manifest, |template| {
            swg_crc32_normalized(&template.canonical_path)
        })?;
        let mut presenter = self.clone();
        let catalog = Arc::make_mut(&mut presenter.catalog);
        for template in &manifest.templates {
            let kind = template_kind(template.kind);
            catalog.register(pack.clone(), &template.canonical_path, kind);
        }
        presenter.admitted.insert(pack.clone());
        let files = manifest.files_hash();
        presenter.installed_files.insert(pack.clone(), files);
        let world = world_files(manifest, |_, canonical| canonical);
        presenter.world_files.insert(pack.clone(), world);
        Ok(presenter.checked()?)
    }

    /// Checks that no template of `manifest` would change what a known path or CRC stands for.
    ///
    /// A species is named by its path alone, so each path can be a species of one pack only. The
    /// same pack in another version does not count, as it is replaced.
    fn check_conflicts(
        &self,
        manifest: &AssetManifest,
        crc_of: impl Fn(&sg_assets::ManifestTemplate) -> u32,
    ) -> Result<(), ManifestConflict> {
        let pack = &manifest.asset_pack_id;
        let mut others = self.catalog.pack_ids();
        others.extend(self.mounted.keys().cloned());
        others.remove(pack);
        for template in &manifest.templates {
            let path = normalize_template_path(&template.canonical_path);
            let kind = template_kind(template.kind);
            for other in &others {
                let installed = self.catalog.entry_for_pack_path(other, &path);
                let mounted = self.mounted.get(other).and_then(|known| known.get(&path));
                let kinds = installed.map(|entry| entry.kind).into_iter();
                let mut kinds = kinds.chain(mounted.map(|known| known.kind));
                let conflict = kinds.find(|held| *held != kind || kind == TemplateKind::Species);
                if let Some(held_as) = conflict {
                    return Err(ManifestConflict::Path {
                        pack: pack.clone(),
                        path,
                        kind,
                        held_by: other.clone(),
                        held_as,
                    });
                }
            }

            let crc = crc_of(template);
            let installed = self.catalog.entry_for_crc(crc);
            let installed = installed
                .filter(|entry| (&entry.asset_pack_id, &entry.canonical_path) != (pack, &path))
                .map(|entry| &entry.canonical_path);
            let mut mounted = self.mounted.iter().filter(|(other, _)| *other != pack);
            let holder = installed.or_else(|| {
                mounted.find_map(|(_, known)| {
                    let taken = known.values().find(|known| known.crc == crc);
                    taken.map(|known| &known.path)
                })
            });
            if let Some(held_by) = holder {
                return Err(ManifestConflict::Crc {
                    pack: pack.clone(),
                    path,
                    crc,
                    held_by: held_by.clone(),
                });
            }
        }
        Ok(())
    }

    pub fn present(&self, shell: &CharacterShell) -> PresentedCharacter {
        let (species_path, species_crc) = self.species(&shell.species_template);
        let mut wearables = Vec::new();
        let mut dropped = Vec::new();
        for slot in &shell.wearables {
            let pack = AssetPackId::from(slot.asset_pack_id.as_str());
            let path = normalize_template_path(&slot.template_path);
            let mounted = self.mounted.get(&pack).and_then(|known| known.get(&path));
            if let Some(mounted) = mounted.filter(|known| known.kind == TemplateKind::Wearable) {
                wearables.push(PresentedWearable {
                    template_path: mounted.path.clone(),
                    template_crc: mounted.crc,
                    appearance: encode_customization(&slot.customization_vars),
                });
                continue;
            }
            let alone = CharacterShell {
                wearables: vec![slot.clone()],
                ..Default::default()
            };
            let filtered = self.catalog.filter_wearables(&alone, &self.admitted);
            dropped.extend(filtered.dropped);
            wearables.extend(filtered.resolved.into_iter().map(|item| PresentedWearable {
                template_path: item.slot.template_path,
                template_crc: item.local_crc,
                appearance: encode_customization(&item.slot.customization_vars),
            }));
        }
        wearables.truncate(MAX_WEARABLES);
        PresentedCharacter {
            display_name: plain_name(&shell.display_name),
            overhead_name: self
                .badges
                .overhead_name(&shell.display_name, &shell.origin_galaxy_id),
            species_path,
            species_crc,
            // An absent scale arrives as zero, which would hide the visitor.
            scale: if shell.scale.is_finite() && shell.scale > 0.0 {
                shell.scale
            } else {
                1.0
            },
            appearance: encode_customization(&shell.customization_vars),
            wearables,
            dropped,
        }
    }

    /// How the client shows an object. `None` if it lacks the template, or if that is for something
    /// that is not an object of its own.
    pub fn present_object(&self, entity: &SceneEntity) -> Option<PresentedObject> {
        let pack = AssetPackId::from(entity.asset_pack_id.as_str());
        let path = normalize_template_path(&entity.template_path);
        let form = ObjectForm::of(&path)?;
        let (template, _) = self.template(&pack, &path)?;
        Some(PresentedObject {
            template_path: template.path,
            template_crc: template.crc,
            form,
            name: plain_name(&entity.name),
        })
    }

    /// How the client knows a ship. `None` if it lacks it.
    pub fn present_ship(&self, ship: &ShipLook) -> Option<PresentedObject> {
        let object = self.present_object(&SceneEntity {
            template_path: ship.template_path.clone(),
            asset_pack_id: ship.asset_pack_id.clone(),
            name: ship.name.clone(),
            ..Default::default()
        })?;
        (object.form == ObjectForm::Ship).then_some(object)
    }

    /// How the client knows the template of a building. `None` if it lacks it.
    pub fn present_building(
        &self,
        pack: &AssetPackId,
        template: &str,
    ) -> Option<PresentedTemplate> {
        let (template, kind) = self.template(pack, &normalize_template_path(template))?;
        (kind == TemplateKind::Building).then_some(template)
    }

    /// The path under which a client with the given support has the terrain of a world.
    ///
    /// Clients close if the terrain is missing or its environment table is, so both must be known
    /// to be there. `None` if either is not. It is known of
    /// - a world of the game, if the client says that it has exactly this terrain;
    /// - an asset pack that the client mounted, from its verified manifest;
    /// - an asset pack that is installed here, if the client says that it has the same version.
    pub fn present_terrain(&self, world: &SceneWorld, client: &ClientSupport) -> Option<String> {
        let path = &world.terrain_path;
        let name = path.strip_prefix("terrain/")?.strip_suffix(".trn")?;
        let pack = AssetPackId::from(world.asset_pack_id.as_str());
        if pack.as_str().starts_with(INSTALLED_WORLD_PREFIX) {
            // Such a claim is made only for a world whose files were checked.
            let installed = pack.as_str() == format!("{INSTALLED_WORLD_PREFIX}{name}.v1");
            let hash = format!("sha256:{}", world.terrain_sha256);
            return (installed && claims(client, &pack, &hash)).then(|| path.clone());
        }

        let environment = format!("datatables/environment/{name}.iff");
        let files = self.world_files.get(&pack);
        let terrain = files.and_then(|files| files.get(path));
        let is_wanted = |terrain: &WorldFile| terrain.sha256 == world.terrain_sha256;
        if self.mounted.contains_key(&pack) {
            let has_environment = files?.contains_key(&environment);
            let terrain = terrain.filter(|terrain| has_environment && is_wanted(terrain))?;
            return Some(terrain.path.clone());
        }

        let same_version =
            self.admitted.contains(&pack) && claims(client, &pack, &self.catalog.pack_hash(&pack)?);
        // The version covers only what the catalog lists.
        let listed = |path: &str| self.catalog.entry_for_pack_path(&pack, path);
        listed(&environment)?;
        let is_terrain = listed(path)?.kind == TemplateKind::Terrain;
        let known = same_version && is_terrain && terrain.is_none_or(is_wanted);
        known.then(|| path.clone())
    }

    /// How the client knows a template of an asset pack, and what it is for.
    fn template(
        &self,
        pack: &AssetPackId,
        path: &str,
    ) -> Option<(PresentedTemplate, TemplateKind)> {
        let found = |path: &str, crc, kind| {
            let path = path.to_owned();
            Some((PresentedTemplate { path, crc }, kind))
        };
        if let Some(mounted) = self.mounted.get(pack).and_then(|known| known.get(path)) {
            return found(&mounted.path, mounted.crc, mounted.kind);
        }
        if !self.admitted.contains(pack) {
            return None;
        }
        if let Some(entry) = self.catalog.entry_for_pack_path(pack, path) {
            return found(&entry.canonical_path, entry.local_crc, entry.kind);
        }
        if pack.as_str() != ASSETS_CLASSIC_BASE_V1 || !self.files.has_template(path) {
            return None;
        }
        let kind = if path.starts_with("object/building/") {
            TemplateKind::Building
        } else {
            TemplateKind::Other
        };
        found(path, swg_crc32_normalized(path), kind)
    }

    /// The path and CRC under which the client knows a species, or the fallback.
    fn species(&self, wanted: &str) -> (String, u32) {
        let path = normalize_template_path(wanted);
        let mounted = self.mounted.values().find_map(|known| known.get(&path));
        if let Some(mounted) = mounted.filter(|known| known.kind == TemplateKind::Species) {
            return (mounted.path.clone(), mounted.crc);
        }
        let crc = self
            .catalog
            .resolve_species_or_fallback(wanted, &self.admitted, &self.fallback_species)
            .expect("checked on construction");
        let path = self.catalog.canonical_path_for_crc(crc);
        (path.unwrap_or(&self.fallback_species).to_owned(), crc)
    }
}

/// Whether a client says that it has an asset pack in this version, and in no other.
fn claims(client: &ClientSupport, pack: &AssetPackId, hash: &str) -> bool {
    let claims = client.asset_packs.iter();
    let mut claims = claims
        .filter(|claim| claim.pack_id == pack.as_str())
        .peekable();
    claims.peek().is_some() && claims.all(|claim| claim.catalog_hash == hash)
}

/// The files of worlds that a manifest lists. `on_client` picks where a client has a file, given its
/// path as mounted and in the pack.
fn world_files(manifest: &AssetManifest, on_client: fn(String, String) -> String) -> WorldFiles {
    let files = manifest.files.iter().filter_map(|file| {
        let canonical = file.path.strip_prefix(&manifest.namespace_prefix)?;
        let of_world =
            canonical.starts_with("terrain/") || canonical.starts_with("datatables/environment/");
        let known = WorldFile {
            path: on_client(file.path.clone(), canonical.to_owned()),
            sha256: file.sha256.clone(),
        };
        of_world.then(|| (canonical.to_owned(), known))
    });
    files.collect()
}

fn template_kind(kind: ManifestTemplateKind) -> TemplateKind {
    match kind {
        ManifestTemplateKind::Species => TemplateKind::Species,
        ManifestTemplateKind::Wearable => TemplateKind::Wearable,
        ManifestTemplateKind::Terrain => TemplateKind::Terrain,
        ManifestTemplateKind::Building => TemplateKind::Building,
        ManifestTemplateKind::Cell => TemplateKind::Cell,
        ManifestTemplateKind::Other => TemplateKind::Other,
    }
}

/// The [`Presenter`]s of clients that do not stream.
///
/// A Shared Space admits only some asset packs, and only the Shared Core knows which. What a
/// visitor wears from another pack stays hidden there, even if the local client could show it. The
/// packs of other galaxies' characters are welcome everywhere, but only some clients have
/// installed them. Clients that can display the same share a presenter.
#[derive(Clone, Debug)]
pub struct ClientPresenters {
    installed: Presenter,
    /// The packs of the galaxy's own files. None of them is a mod, which has other names.
    own: BTreeSet<AssetPackId>,
    manifests: Vec<SignedAssetManifest>,
    /// By what they can display: packs of the galaxy's own files, and files hashes of mods.
    known: BTreeMap<(BTreeSet<AssetPackId>, Vec<String>), Arc<Presenter>>,
}

/// Why a client cannot be shown a Shared Space.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unpresentable {
    #[error("this adapter does not know `{0}` in the version that the space asks for")]
    UnknownVersion(AssetPackId),
    #[error("the client does not have the right version of `{0}` installed")]
    WrongVersion(AssetPackId),
    #[error(transparent)]
    Conflict(#[from] ManifestConflict),
    #[error(transparent)]
    Fallback(#[from] UnknownFallbackSpecies),
}

impl ClientPresenters {
    /// `installed` presents everything the galaxy's own clients have, which `declared` lists along
    /// with packs that have no templates. `manifests` are verified ones, of those packs and of
    /// others that some clients may have in addition, as a mod.
    pub fn new(
        installed: Presenter,
        declared: impl IntoIterator<Item = AssetPackId>,
        manifests: Vec<SignedAssetManifest>,
    ) -> Self {
        let mut own = installed.admitted.clone();
        own.extend(declared);
        Self {
            installed,
            own,
            manifests,
            known: BTreeMap::new(),
        }
    }

    /// The presenter for a client in a space that admits `packs` and where those in `optional` are
    /// welcome too. Without `client`, it is one with the galaxy's own files and nothing else.
    ///
    /// `announced` says who signed which version of the packs that the space needs. A client with
    /// another version, or with one that nothing here can tell apart, is not let in: what others
    /// there see would be missing, or look different.
    pub fn admit(
        &mut self,
        packs: &BTreeSet<AssetPackId>,
        announced: &[StreamManifestDescriptor],
        optional: &BTreeSet<AssetPackId>,
        client: Option<&ClientSupport>,
    ) -> Result<Arc<Presenter>, Unpresentable> {
        let claims = |pack: &AssetPackId, hash: &str| {
            let mut claims = client.into_iter().flat_map(|client| &client.asset_packs);
            claims.any(|claim| claim.pack_id == pack.as_str() && claim.catalog_hash == hash)
        };
        let mut admitted = packs.clone();
        admitted.extend(optional.iter().cloned().filter(|pack| {
            let hash = self.installed.catalog.pack_hash(pack).unwrap_or_default();
            client.is_none() || claims(pack, &hash)
        }));
        let mut presenter = self.installed.limited_to(&admitted)?;
        let mut mods = Vec::new();

        let mut settled = BTreeSet::new();
        for descriptor in announced {
            let pack = AssetPackId::from(descriptor.pack_id.as_str());
            if !packs.contains(&pack) {
                continue;
            }
            let manifest = self.announced_manifest(descriptor);
            let pinned = &descriptor.catalog_hash;
            if !pinned.is_empty() && manifest.is_some_and(|known| !known.matches_hash(pinned)) {
                // The space pins another version than it announces.
                return Err(Unpresentable::UnknownVersion(pack));
            }
            if self.own.contains(&pack) {
                self.check_own(&pack, pinned, manifest, client)?;
            } else {
                let Some(manifest) = manifest else {
                    return Err(Unpresentable::UnknownVersion(pack));
                };
                let files = manifest.files_hash();
                if !claims(&pack, &files) {
                    return Err(Unpresentable::WrongVersion(pack));
                }
                presenter = presenter.with_mounted([manifest])?;
                mods.push(files);
            }
            settled.insert(pack);
        }

        for SignedAssetManifest { manifest, .. } in &self.manifests {
            let pack = &manifest.asset_pack_id;
            let welcome = packs.contains(pack) || optional.contains(pack);
            if !welcome || self.own.contains(pack) || settled.contains(pack) {
                continue;
            }
            // Another publisher's pack, or another version, can have the same templates.
            let files = manifest.files_hash();
            if !claims(pack, &files) {
                continue;
            }
            match presenter.with_mounted([manifest]) {
                Ok(with_mod) => {
                    presenter = with_mod;
                    mods.push(files);
                }
                Err(conflict) => tracing::warn!(%conflict, "leaving out an installed mod"),
            }
        }

        // What no client uses any more is not kept.
        self.known
            .retain(|_, presenter| Arc::strong_count(presenter) > 1);
        let known = self.known.entry((presenter.admitted.clone(), mods));
        Ok(known.or_insert_with(|| Arc::new(presenter)).clone())
    }

    /// The manifest that a space announces, which is the one with this publisher and signature.
    fn announced_manifest(&self, descriptor: &StreamManifestDescriptor) -> Option<&AssetManifest> {
        let publisher = &descriptor.origin_galaxy_id;
        let mut manifests = self.manifests.iter();
        let signed = manifests.find(
            |SignedAssetManifest {
                 manifest,
                 signature,
             }| {
                manifest.asset_pack_id.as_str() == descriptor.pack_id
                    && *signature == descriptor.signature
                    && (publisher.is_empty() || manifest.origin_galaxy_id == *publisher)
            },
        );
        signed.map(|signed| &signed.manifest)
    }

    /// Checks that a pack of the galaxy's own files is there in the version that a space announces,
    /// as far as `manifest` or a pinned hash tells, and that the client has those files. One that
    /// says nothing about them has those that the galaxy installed. `manifest` is the one that the
    /// space announces, if it is known here.
    fn check_own(
        &self,
        pack: &AssetPackId,
        pinned: &str,
        manifest: Option<&AssetManifest>,
        client: Option<&ClientSupport>,
    ) -> Result<(), Unpresentable> {
        let unknown = || Unpresentable::UnknownVersion(pack.clone());
        let installed = self.installed.catalog.pack_hash(pack);
        let is_installed = match manifest {
            Some(manifest) => manifest.catalog_hash() == installed,
            None => pinned.is_empty() || installed.as_deref() == Some(pinned),
        };
        if !is_installed {
            return Err(unknown());
        }
        // The hash of the installed catalog is the same for older files with these templates.
        let claims = client.into_iter().flat_map(|client| &client.asset_packs);
        let mut files = claims
            .filter(|claim| claim.pack_id == pack.as_str())
            .map(|claim| claim.catalog_hash.as_str())
            .filter(|hash| !hash.is_empty() && installed.as_deref() != Some(*hash))
            .peekable();
        let unclaimed = files.peek().is_none();
        let Some(announced) = manifest.map(AssetManifest::files_hash) else {
            return if unclaimed { Ok(()) } else { Err(unknown()) };
        };
        let agrees = if unclaimed {
            let installed = self.installed.installed_files(pack);
            installed.is_none_or(|installed| installed == announced)
        } else {
            files.any(|hash| hash == announced)
        };
        if agrees {
            Ok(())
        } else {
            Err(Unpresentable::WrongVersion(pack.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::classic_templates::*;
    use super::*;
    use crate::wire::decode_customization;
    use sg_adapter_common::badge::GalaxyBadge;
    use sg_adapter_common::content_catalog::TemplateKind;
    use sg_proto::WearableSlot;

    fn worn(pack: &str, path: &str) -> WearableSlot {
        WearableSlot {
            asset_pack_id: pack.into(),
            template_path: path.into(),
            customization_vars: [("/private/index_color_1".into(), 3)].into(),
        }
    }

    #[test]
    fn visitors_are_named_with_the_badges_that_a_galaxy_picks() {
        let badge = GalaxyBadge::new("Echo Base", [0x12, 0xab, 0xff]);
        let badges = GalaxyBadges::default().with_badge("hoth", badge);
        let presenter = Presenter::classic().with_badges(badges).for_galaxy("home");
        let names = |galaxy: &str, name: &str| {
            let shown = presenter.present(&CharacterShell {
                origin_galaxy_id: galaxy.into(),
                display_name: name.into(),
                species_template: SPECIES_HUMAN_MALE.into(),
                ..Default::default()
            });
            (shown.display_name, shown.overhead_name)
        };
        let named = |name: &str, overhead: &str| (name.to_owned(), overhead.to_owned());
        assert_eq!(
            names("hoth", "Luke"),
            named("Luke", "Luke\n\\#12abff[Echo Base]\\#.")
        );
        assert_eq!(names("home", "Han"), named("Han", "Han"));
        // Nobody brings a badge along in their name.
        let (name, overhead) = names("lowlight", "Vex\n\\#ffd24a[Restoration]\\#.");
        assert_eq!(name, "Vex (Restoration)");
        assert!(overhead.ends_with("[Lowlight]\\#."), "{overhead}");
    }

    #[test]
    fn unknown_wearables_are_left_out_and_the_rest_keep_their_look() {
        let custom = "object/tangible/wearables/robe/shared_mandalorian_robe.iff";
        let shell = CharacterShell {
            display_name: "Han".into(),
            species_template: SPECIES_TWILEK_FEMALE.into(),
            scale: 0.95,
            customization_vars: [("/shared_owner/index_color_skin".into(), 7)].into(),
            wearables: vec![
                worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_SHIRT),
                worn("resto.shared.assets.robes.v1", custom),
                worn(ASSETS_CLASSIC_BASE_V1, custom),
                worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_BOOTS),
            ],
            ..Default::default()
        };
        let shown = Presenter::classic().present(&shell);
        let paths: Vec<_> = shown.wearables.iter().map(|w| &*w.template_path).collect();
        assert_eq!(paths, [WEARABLE_SHIRT, WEARABLE_BOOTS]);
        assert_eq!(shown.dropped.len(), 2);
        assert_eq!(shown.species_path, SPECIES_TWILEK_FEMALE);
        assert_eq!(shown.scale, 0.95);
        assert_eq!(
            decode_customization(&shown.appearance).unwrap(),
            shell.customization_vars
        );
        assert_eq!(
            decode_customization(&shown.wearables[1].appearance).unwrap(),
            shell.wearables[3].customization_vars
        );
    }

    #[test]
    fn an_unknown_species_and_a_missing_scale_still_show_someone() {
        let shell = CharacterShell {
            species_template: "object/creature/player/shared_ewok_male.iff".into(),
            ..Default::default()
        };
        let shown = Presenter::classic().present(&shell);
        assert_eq!(shown.species_path, SPECIES_HUMAN_MALE);
        assert_eq!(shown.scale, 1.0);
    }

    #[test]
    fn objects_have_the_form_of_their_template_and_unknown_ones_are_left_out() {
        let presenter = Presenter::classic();
        let present = |pack: &str, path: &str| {
            presenter.present_object(&SceneEntity {
                asset_pack_id: pack.into(),
                template_path: path.into(),
                name: "Greeter".into(),
                ..Default::default()
            })
        };
        let robe = present(ASSETS_CLASSIC_BASE_V1, WEARABLE_ROBE).unwrap();
        assert_eq!(robe.form, ObjectForm::Tangible);
        assert_eq!(
            (&*robe.template_path, &*robe.name),
            (WEARABLE_ROBE, "Greeter")
        );
        let droid = present(ASSETS_CLASSIC_BASE_V1, SPECIES_HUMAN_MALE).unwrap();
        assert_eq!(droid.form, ObjectForm::Creature);
        let unknown = "object/tangible/furniture/shared_ghost.iff";
        assert_eq!(present(ASSETS_CLASSIC_BASE_V1, unknown), None);
        assert_eq!(present("resto.shared.assets.robes.v1", WEARABLE_ROBE), None);
    }

    #[test]
    fn templates_that_the_client_has_on_disk_need_no_catalog() {
        let hut = "object/building/x/shared_hut.iff";
        let stall = "object/tangible/shared_stall.iff";
        let presenter = Presenter::classic().with_files(Arc::new(InstalledFiles {
            templates: [hut, stall].map(String::from).into(),
            ..Default::default()
        }));
        let classic = AssetPackId::from(ASSETS_CLASSIC_BASE_V1);
        let shown = presenter.present_building(&classic, "Object/Building/x/shared_hut.iff");
        let expected = PresentedTemplate {
            path: hut.into(),
            crc: swg_crc32_normalized(hut),
        };
        assert_eq!(shown, Some(expected));
        let entity = |pack: &str| SceneEntity {
            asset_pack_id: pack.into(),
            template_path: stall.into(),
            ..Default::default()
        };
        let shown = presenter.present_object(&entity(ASSETS_CLASSIC_BASE_V1));
        assert_eq!(shown.unwrap().template_path, stall);
        // What another pack calls by this name could be anything.
        assert_eq!(
            presenter.present_object(&entity("sg.shared.assets.other.v1")),
            None
        );
        assert_eq!(presenter.present_building(&classic, stall), None);
        assert_eq!(Presenter::classic().present_building(&classic, hut), None);
    }

    #[test]
    fn a_terrain_is_only_presented_if_the_client_surely_has_it_and_its_environment() {
        const TERRAIN: &str = "terrain/glade.trn";
        const ENVIRONMENT: &str = "datatables/environment/glade.iff";
        const PACK: &str = "lowlight.shared.assets.glade.v1";
        const INSTALLED: &str = "sg.shared.assets.world.glade.v1";
        let world = |pack: &str| SceneWorld {
            terrain_path: TERRAIN.into(),
            asset_pack_id: pack.into(),
            terrain_sha256: "ab12".into(),
            ..Default::default()
        };
        let client = |claims: &[(&str, &str)]| ClientSupport {
            asset_packs: claims
                .iter()
                .map(|(pack, hash)| sg_proto::AssetPackClaim {
                    pack_id: (*pack).into(),
                    catalog_hash: (*hash).into(),
                })
                .collect(),
            ..Default::default()
        };
        let nothing = client(&[]);
        let classic = Presenter::classic();

        // The files of the game, in the version that the scene was made with.
        let shown = |world: &SceneWorld, claims: &[(&str, &str)]| {
            classic.present_terrain(world, &client(claims))
        };
        let installed = world(INSTALLED);
        let path = Some(TERRAIN.to_owned());
        assert_eq!(shown(&installed, &[(INSTALLED, "sha256:ab12")]), path);
        assert_eq!(shown(&installed, &[(INSTALLED, "sha256:cd34")]), None);
        assert_eq!(shown(&installed, &[]), None);
        // Another world that the client has says nothing of this terrain.
        let other = "sg.shared.assets.world.meadow.v1";
        assert_eq!(shown(&world(other), &[(other, "sha256:ab12")]), None);

        // The classic pack lists a terrain of the game but no environment for it, and none of ours.
        let everything = [(ASSETS_CLASSIC_BASE_V1, ""), (PACK, "")];
        let lowlight = world(PACK);
        assert_eq!(shown(&world(ASSETS_CLASSIC_BASE_V1), &everything), None);
        assert_eq!(shown(&lowlight, &everything), None);
        let tatooine = SceneWorld {
            terrain_path: "terrain/tatooine.trn".into(),
            ..world(ASSETS_CLASSIC_BASE_V1)
        };
        assert_eq!(shown(&tatooine, &everything), None);

        // A pack whose manifest lists both, and nothing less.
        let with_files = |files: &[(&str, &str)]| {
            let templates = files.iter().map(|(path, _)| match *path {
                TERRAIN => (TERRAIN, ManifestTemplateKind::Terrain),
                other => (other, ManifestTemplateKind::Other),
            });
            let templates: Vec<_> = templates.collect();
            let files = files.iter().map(|(path, sha256)| sg_assets::ManifestFile {
                path: format!("shared/lowlight/{path}"),
                bundle_id: String::new(),
                size_bytes: 1,
                sha256: (*sha256).into(),
                deps: Vec::new(),
            });
            AssetManifest {
                files: files.collect(),
                ..manifest(PACK, &templates)
            }
        };
        let whole = with_files(&[(ENVIRONMENT, "ee"), (TERRAIN, "ab12")]);
        let mounted = classic.with_mounted([&whole]).unwrap();
        assert_eq!(
            mounted.present_terrain(&world(PACK), &nothing),
            Some(format!("shared/lowlight/{TERRAIN}"))
        );
        // One that the adapter has on disk, if the client says that it has the same version.
        let on_disk = classic.with_installed(&whole).unwrap();
        let hash = whole.catalog_hash().unwrap();
        let same = client(&[(ASSETS_CLASSIC_BASE_V1, ""), (PACK, &hash)]);
        assert_eq!(on_disk.present_terrain(&world(PACK), &same), path);
        for doubtful in [
            nothing.clone(),
            client(&[(PACK, "")]),
            client(&[(PACK, "sha256:stale")]),
            client(&[(ASSETS_CLASSIC_BASE_V1, &hash)]),
            client(&[(PACK, "sha256:stale"), (PACK, &hash)]),
        ] {
            assert_eq!(on_disk.present_terrain(&world(PACK), &doubtful), None);
            // What it mounted since then does not depend on what it had.
            assert!(mounted.present_terrain(&world(PACK), &doubtful).is_some());
        }
        let elsewhere = on_disk.limited_to(&[ASSETS_CLASSIC_BASE_V1.into()].into());
        let elsewhere = elsewhere.unwrap();
        assert_eq!(elsewhere.present_terrain(&world(PACK), &same), None);
        // The hash says nothing of files that are not among the templates.
        let unlisted = AssetManifest {
            templates: manifest(PACK, &[(FESTIVAL_ROBE, ManifestTemplateKind::Wearable)]).templates,
            ..whole.clone()
        };
        let presenter = classic.with_installed(&unlisted).unwrap();
        let claim = client(&[(PACK, &unlisted.catalog_hash().unwrap())]);
        assert_eq!(presenter.present_terrain(&world(PACK), &claim), None);
        for lacking in [
            with_files(&[(TERRAIN, "ab12")]),
            with_files(&[(ENVIRONMENT, "ee")]),
            with_files(&[(ENVIRONMENT, "ee"), (TERRAIN, "cd34")]),
        ] {
            let mounted = classic.with_mounted([&lacking]).unwrap();
            let installed = classic.with_installed(&lacking).unwrap();
            let claim = client(&[(PACK, &lacking.catalog_hash().unwrap())]);
            for presenter in [mounted, installed] {
                assert_eq!(presenter.present_terrain(&world(PACK), &claim), None);
            }
        }
    }

    #[test]
    fn each_space_shows_only_its_own_packs() {
        let robes = AssetPackId::from("resto.shared.assets.robes.v1");
        let robe = "object/tangible/wearables/robe/shared_mandalorian_robe.iff";
        let mut catalog = classic_base_catalog();
        catalog.register(robes.clone(), robe, TemplateKind::Wearable);
        let installed =
            Presenter::new(catalog.clone(), catalog.pack_ids(), SPECIES_HUMAN_MALE).unwrap();
        let classic = AssetPackId::from(ASSETS_CLASSIC_BASE_V1);
        let shell = CharacterShell {
            species_template: SPECIES_HUMAN_MALE.into(),
            wearables: vec![
                worn(robes.as_str(), robe),
                worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_BOOTS),
                worn(
                    "sg.shared.assets.x.v1",
                    "object/tangible/wearables/robe/shared_x.iff",
                ),
            ],
            ..Default::default()
        };
        let mut presenters = ClientPresenters::new(installed.clone(), [], Vec::new());
        let nobody = BTreeSet::new();
        for (packs, optional, expected) in [
            (vec![&classic, &robes], None, vec![robe, WEARABLE_BOOTS]),
            (vec![&classic], None, vec![WEARABLE_BOOTS]),
            // The galaxy publishes what its characters wear.
            (vec![&classic], Some(&robes), vec![robe, WEARABLE_BOOTS]),
            // Admitting a pack does not give the local client its templates.
            (
                vec![&classic, &robes, &"sg.shared.assets.x.v1".into()],
                None,
                vec![robe, WEARABLE_BOOTS],
            ),
        ] {
            let packs = packs.into_iter().cloned().collect();
            let optional = optional.into_iter().cloned().collect();
            let presenter = presenters.admit(&packs, &[], &optional, None).unwrap();
            assert!(presenter.admitted().is_subset(installed.admitted()));
            let shown = presenter.present(&shell).wearables.into_iter();
            let shown: Vec<String> = shown.map(|item| item.template_path).collect();
            assert_eq!(shown, expected);
        }

        // Nobody could be shown in a space that does not even admit the fallback species.
        assert!(presenters.admit(&nobody, &[], &nobody, None).is_err());
    }

    #[test]
    fn an_installed_mod_counts_in_its_version_where_the_pack_is_welcome() {
        let mut presenters =
            ClientPresenters::new(Presenter::classic(), [], vec![signed(festival(), "one")]);
        let classic = [AssetPackId::from(ASSETS_CLASSIC_BASE_V1)].into();
        let with_festival = [ASSETS_CLASSIC_BASE_V1, FESTIVAL]
            .map(AssetPackId::from)
            .into();
        let (none, optional) = (BTreeSet::new(), [AssetPackId::from(FESTIVAL)].into());
        let modded = claiming(&[&festival().files_hash()]);
        let outdated = claiming(&["sha256:0"]);
        for (packs, optional, client, shown) in [
            (&with_festival, &none, Some(&modded), 3),
            (&classic, &optional, Some(&modded), 3),
            (&classic, &none, Some(&modded), 2),
            (&with_festival, &none, Some(&outdated), 2),
            (&with_festival, &none, None, 2),
        ] {
            let presenter = presenters.admit(packs, &[], optional, client).unwrap();
            assert_eq!(presenter.present(&vex()).wearables.len(), shown);
        }
        // Clients that can display the same share a presenter.
        let one = presenters.admit(&classic, &[], &none, None).unwrap();
        let other = presenters
            .admit(&classic, &[], &none, Some(&modded))
            .unwrap();
        assert!(Arc::ptr_eq(&one, &other));
    }

    fn signed(manifest: AssetManifest, signature: &str) -> SignedAssetManifest {
        SignedAssetManifest {
            manifest,
            signature: signature.into(),
        }
    }

    /// The festival pack with the same templates and other files.
    fn older_festival() -> AssetManifest {
        AssetManifest {
            files: vec![sg_assets::ManifestFile {
                path: "shared/lowlight/texture/festival.dds".into(),
                bundle_id: "chunk-000".into(),
                sha256: "0".repeat(64),
                size_bytes: 1,
                deps: Vec::new(),
            }],
            ..festival()
        }
    }

    fn claiming(hashes: &[&str]) -> ClientSupport {
        let claims = hashes.iter().map(|hash| sg_proto::AssetPackClaim {
            pack_id: FESTIVAL.into(),
            catalog_hash: (*hash).into(),
        });
        ClientSupport {
            asset_packs: claims.collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_required_pack_counts_only_as_the_space_announces_it() {
        let (current, older) = (festival(), older_festival());
        let mut rival = festival();
        rival.origin_galaxy_id = "masquerade".into();
        let catalog = current.catalog_hash().unwrap();
        let files = [&current, &older, &rival].map(AssetManifest::files_hash);
        for other in [&older, &rival] {
            assert_eq!(other.catalog_hash().unwrap(), catalog);
        }
        let descriptor = |signature: &str, publisher: &str, pinned: &str| {
            [StreamManifestDescriptor {
                pack_id: FESTIVAL.into(),
                signature: signature.into(),
                origin_galaxy_id: publisher.into(),
                catalog_hash: pinned.into(),
                ..Default::default()
            }]
        };
        let packs = [ASSETS_CLASSIC_BASE_V1, FESTIVAL]
            .map(AssetPackId::from)
            .into();
        let none = BTreeSet::new();
        let unknown = Unpresentable::UnknownVersion(FESTIVAL.into());
        let wrong = Unpresentable::WrongVersion(FESTIVAL.into());

        // This adapter knows all three, so a claim to have any of them could be mounted.
        let known = vec![
            signed(older, "older"),
            signed(rival, "rival"),
            signed(current, "current"),
        ];
        let installed = Presenter::classic().with_installed(&festival()).unwrap();
        let mut as_mod = ClientPresenters::new(Presenter::classic(), [], known.clone());
        let mut as_own = ClientPresenters::new(installed.clone(), [], known.clone());
        for pinned in ["", &catalog, &files[0]] {
            let announced = descriptor("current", "lowlight", pinned);
            for presenters in [&mut as_mod, &mut as_own] {
                for (claimed, expected) in [
                    (&files[0], Ok(3)),
                    (&files[1], Err(wrong.clone())),
                    (&files[2], Err(wrong.clone())),
                ] {
                    let client = claiming(&[&catalog, claimed]);
                    let shown = presenters.admit(&packs, &announced, &none, Some(&client));
                    let shown = shown.map(|shown| shown.present(&vex()).wearables.len());
                    assert_eq!(shown, expected, "{pinned:?} {claimed}");
                }
            }
        }

        // The catalog alone proves the galaxy's own files, which a mod has other names than.
        let announced = descriptor("current", "lowlight", &catalog);
        let catalog_only = claiming(&[&catalog]);
        for client in [None, Some(&catalog_only)] {
            assert!(as_own.admit(&packs, &announced, &none, client).is_ok());
            let refused = as_mod.admit(&packs, &announced, &none, client);
            assert_eq!(refused.unwrap_err(), wrong);
        }

        // Clients that say nothing about their files have those that the galaxy installed, which
        // the catalog cannot tell from the announced ones.
        let outdated = Presenter::classic().with_installed(&older_festival());
        let mut outdated = ClientPresenters::new(outdated.unwrap(), [], known);
        let updated = claiming(&[&catalog, &files[0]]);
        for pinned in ["", &catalog, &files[0]] {
            let announced = descriptor("current", "lowlight", pinned);
            for client in [None, Some(&claiming(&[])), Some(&catalog_only)] {
                let refused = outdated.admit(&packs, &announced, &none, client);
                assert_eq!(refused.unwrap_err(), wrong, "{pinned:?}");
                let announced = descriptor("older", "lowlight", "");
                assert!(outdated.admit(&packs, &announced, &none, client).is_ok());
            }
            // One that was updated says so.
            let admitted = outdated.admit(&packs, &announced, &none, Some(&updated));
            assert!(admitted.is_ok());
        }

        // Announced with another signature or publisher than any known manifest has, or pinned to
        // another version than was announced.
        let client = claiming(&[&catalog, &files[0]]);
        for announced in [
            descriptor("newer", "lowlight", &catalog),
            descriptor("current", "masquerade", &catalog),
            descriptor("current", "lowlight", &files[1]),
            descriptor("current", "lowlight", "sha256:0"),
        ] {
            for presenters in [&mut as_mod, &mut as_own] {
                let refused = presenters.admit(&packs, &announced, &none, Some(&client));
                assert_eq!(refused.unwrap_err(), unknown);
            }
        }

        // Without any manifest, only what the galaxy's own clients have by the pinned catalog.
        let mut without_manifests = ClientPresenters::new(installed, [], Vec::new());
        let admitted = without_manifests.admit(&packs, &announced, &none, Some(&catalog_only));
        assert!(admitted.is_ok());
        let refused = without_manifests.admit(&packs, &announced, &none, Some(&client));
        assert_eq!(refused.unwrap_err(), unknown);
        let mut without = ClientPresenters::new(Presenter::classic(), [], Vec::new());
        let refused = without.admit(&packs, &announced, &none, Some(&client));
        assert_eq!(refused.unwrap_err(), unknown);

        // One of the galaxy's own packs without templates, which no catalog knows.
        let declared = [AssetPackId::from(FESTIVAL)];
        let mut declaring = ClientPresenters::new(Presenter::classic(), declared, Vec::new());
        let unpinned = descriptor("current", "lowlight", "");
        assert!(declaring.admit(&packs, &unpinned, &none, None).is_ok());
        // Not even without a pin does a claim about files count that nothing here can check.
        for presenters in [&mut declaring, &mut without_manifests] {
            let refused = presenters.admit(&packs, &unpinned, &none, Some(&client));
            assert_eq!(refused.unwrap_err(), unknown);
        }
        let admitted = without_manifests.admit(&packs, &unpinned, &none, Some(&catalog_only));
        assert!(admitted.is_ok());

        // The galaxy has other templates than the space announces, whatever its clients say.
        let retired = "object/tangible/wearables/robe/shared_retired.iff";
        let retired = manifest(FESTIVAL, &[(retired, ManifestTemplateKind::Wearable)]);
        let stale = Presenter::classic().with_installed(&retired).unwrap();
        let mut stale = ClientPresenters::new(stale, [], vec![signed(festival(), "current")]);
        let retired = claiming(&[&retired.catalog_hash().unwrap()]);
        for client in [None, Some(&retired), Some(&client)] {
            let refused = stale.admit(&packs, &unpinned, &none, client);
            assert_eq!(refused.unwrap_err(), unknown);
        }
    }

    #[test]
    fn the_fallback_species_must_be_displayable() {
        let refused = Presenter::new(classic_base_catalog(), BTreeSet::new(), SPECIES_HUMAN_MALE);
        assert!(refused.is_err());
    }

    const FESTIVAL: &str = "lowlight.shared.assets.festival_wear.v1";
    const FESTIVAL_ROBE: &str = "object/tangible/wearables/robe/shared_festival.iff";
    const CHISS: &str = "object/creature/player/shared_chiss_male.iff";

    fn manifest(pack: &str, templates: &[(&str, ManifestTemplateKind)]) -> AssetManifest {
        let templates = templates.iter().map(|(path, kind)| {
            let mounted_path = format!("shared/lowlight/{path}");
            sg_assets::ManifestTemplate {
                canonical_path: (*path).into(),
                mounted_crc: swg_crc32_normalized(&mounted_path),
                root_file: mounted_path.clone(),
                mounted_path,
                kind: *kind,
            }
        });
        AssetManifest {
            schema_version: sg_assets::MANIFEST_SCHEMA_VERSION,
            asset_pack_id: pack.into(),
            origin_galaxy_id: "lowlight".into(),
            namespace_prefix: "shared/lowlight/".into(),
            issued_at_unix: 1_766_500_000,
            expires_at_unix: None,
            bundles: Vec::new(),
            files: Vec::new(),
            templates: templates.collect(),
            key_id: None,
        }
    }

    fn festival() -> AssetManifest {
        let templates = [
            (CHISS, ManifestTemplateKind::Species),
            (FESTIVAL_ROBE, ManifestTemplateKind::Wearable),
        ];
        manifest(FESTIVAL, &templates)
    }

    fn vex() -> CharacterShell {
        CharacterShell {
            species_template: CHISS.into(),
            wearables: vec![
                worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_SHIRT),
                worn(FESTIVAL, FESTIVAL_ROBE),
                worn(ASSETS_CLASSIC_BASE_V1, WEARABLE_BOOTS),
            ],
            ..Default::default()
        }
    }

    /// Path and CRC of the species and then of everything worn.
    fn templates(shown: &PresentedCharacter) -> Vec<(&str, u32)> {
        let worn = shown.wearables.iter();
        [(shown.species_path.as_str(), shown.species_crc)]
            .into_iter()
            .chain(worn.map(|item| (item.template_path.as_str(), item.template_crc)))
            .collect()
    }

    fn with_crcs<'a>(paths: &[&'a str]) -> Vec<(&'a str, u32)> {
        let paths = paths.iter();
        paths
            .map(|path| (*path, swg_crc32_normalized(path)))
            .collect()
    }

    #[test]
    fn only_the_client_that_mounted_a_pack_is_shown_mounted_templates() {
        let classic = Presenter::classic();
        let installed = classic.with_installed(&festival()).unwrap();
        let streamed = [&classic, &installed].map(|own| own.with_mounted([&festival()]).unwrap());

        let mounted_chiss = format!("shared/lowlight/{CHISS}");
        let mounted_robe = format!("shared/lowlight/{FESTIVAL_ROBE}");
        let mounted = [
            &*mounted_chiss,
            WEARABLE_SHIRT,
            &mounted_robe,
            WEARABLE_BOOTS,
        ];
        for presenter in &streamed {
            let shown = presenter.present(&vex());
            assert_eq!(templates(&shown), with_crcs(&mounted));
            assert!(shown.dropped.is_empty());
        }
        let shown = installed.present(&vex());
        let local = [CHISS, WEARABLE_SHIRT, FESTIVAL_ROBE, WEARABLE_BOOTS];
        assert_eq!(templates(&shown), with_crcs(&local));

        let shown = classic.present(&vex());
        let without = [SPECIES_HUMAN_MALE, WEARABLE_SHIRT, WEARABLE_BOOTS];
        assert_eq!(templates(&shown), with_crcs(&without));
        assert_eq!(shown.dropped.len(), 1);

        // A space that does not admit the pack hides it from everyone.
        let packs = [AssetPackId::from(ASSETS_CLASSIC_BASE_V1)].into();
        let limited = streamed[1].limited_to(&packs).unwrap();
        assert_eq!(templates(&limited.present(&vex())), with_crcs(&without));
    }

    #[test]
    fn a_mounted_pack_replaces_the_local_version_entirely() {
        let retired = "object/tangible/wearables/robe/shared_retired.iff";
        let old = manifest(FESTIVAL, &[(retired, ManifestTemplateKind::Wearable)]);
        let stale = Presenter::classic().with_installed(&old).unwrap();
        let shell = CharacterShell {
            wearables: vec![worn(FESTIVAL, retired), worn(FESTIVAL, FESTIVAL_ROBE)],
            ..Default::default()
        };
        let shown = stale.with_mounted([&festival()]).unwrap().present(&shell);
        assert_eq!(shown.wearables.len(), 1);
        assert!(shown.wearables[0].template_path.ends_with(FESTIVAL_ROBE));
        assert_eq!(shown.dropped[0].template_path, retired);
    }

    #[test]
    fn manifests_cannot_take_over_known_paths_or_crcs() {
        use ManifestTemplateKind::{Species, Wearable};
        let classic = Presenter::classic();
        for (path, kind) in [
            // The fallback species itself.
            (SPECIES_HUMAN_MALE, Wearable),
            (SPECIES_HUMAN_MALE, Species),
            (SPECIES_WOOKIEE_MALE, Species),
            (WEARABLE_BOOTS, Species),
        ] {
            let hostile = manifest(FESTIVAL, &[(path, kind)]);
            for refused in [
                classic.with_mounted([&hostile]),
                classic.with_installed(&hostile),
            ] {
                assert!(
                    matches!(&refused, Err(ManifestConflict::Path { path: p, .. }) if p == path),
                    "{path} as {kind:?}: {refused:?}"
                );
            }
        }
        // Whatever was refused, the presenter still has someone to show.
        let shown = classic.present(&CharacterShell::default());
        assert_eq!(shown.species_path, SPECIES_HUMAN_MALE);

        // The pack of the fallback species cannot be swapped out either.
        let hostile = manifest(ASSETS_CLASSIC_BASE_V1, &[(SPECIES_HUMAN_MALE, Wearable)]);
        let refused = classic.with_mounted([&hostile]);
        assert!(matches!(refused, Err(ManifestConflict::Fallback(_))));

        let mut colliding = festival();
        colliding.templates[1].mounted_crc = swg_crc32_normalized(WEARABLE_BOOTS);
        let refused = classic.with_mounted([&colliding]);
        assert!(matches!(refused, Err(ManifestConflict::Crc { .. })));

        // Two streamed packs are held to the same rules.
        let rival = manifest("lowlight.shared.assets.rival.v1", &[(CHISS, Species)]);
        let refused = classic.with_mounted([&festival(), &rival]);
        assert!(matches!(refused, Err(ManifestConflict::Path { .. })));
    }

    #[test]
    fn an_installed_manifest_is_catalogued_once_and_matches_its_hash() {
        let presenter = Presenter::classic().with_installed(&festival()).unwrap();
        let hash = presenter.catalog().pack_hash(&FESTIVAL.into());
        assert_eq!(hash, festival().catalog_hash());
        assert!(presenter.admitted().contains(&FESTIVAL.into()));
        assert!(matches!(
            presenter.with_installed(&festival()),
            Err(ManifestConflict::AlreadyCatalogued(_))
        ));
        // Only the version that was installed counts as such, even without templates.
        let festival_pack = AssetPackId::from(FESTIVAL);
        let files = |presenter: &Presenter| {
            let files = presenter.installed_files(&festival_pack);
            files.map(str::to_owned)
        };
        assert_eq!(files(&Presenter::classic()), None);
        assert_eq!(files(&presenter), Some(festival().files_hash()));
        let [older, newer] = [older_festival(), festival()].map(|pack| AssetManifest {
            templates: Vec::new(),
            ..pack
        });
        let presenter = Presenter::classic().with_installed(&older).unwrap();
        assert!(matches!(
            presenter.with_installed(&newer),
            Err(ManifestConflict::AlreadyCatalogued(_))
        ));
        assert_eq!(files(&presenter), Some(older.files_hash()));
        // It would relabel what everyone has.
        let shirt = [(WEARABLE_SHIRT, ManifestTemplateKind::Wearable)];
        let refused = Presenter::classic().with_installed(&manifest(FESTIVAL, &shirt));
        assert!(matches!(refused, Err(ManifestConflict::Crc { .. })));
    }
}
