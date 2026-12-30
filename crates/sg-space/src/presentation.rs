//! The last check before anything is shown to a client. A client gets no buff, icon, effect or template
//! that it is not known to have, whoever wants it shown and whatever they made of it.
//!
//! What a client has is settled for each visit: the files of its galaxy, if somebody has said what these
//! are, and those of the asset packs that it was let in with or has reported to have since. Two players of
//! one galaxy can differ.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use sg_modules::{
    AssetPackRequirement, ClientSupport, GalaxySupport, RequirementId, ASSETS_CLASSIC_BASE_V1,
    SYS_ASSETS_STREAM_V1, SYS_SUPPLEMENTAL_BUFFS_V1,
};
use sg_proto::{DisplayFrame, EnterSpaceResponse, FlightFrame, SceneEntity, SceneFrame};
use sg_runner::{CatalogSnapshot, Effect};

use crate::scene::catalogue::classic_files;

/// Most [`Blocked`]s that wait for someone to ask.
const MAX_BLOCKED: usize = 256;

/// What every client of one Origin Galaxy can show, without any asset pack.
#[derive(Clone, Debug)]
pub struct ClientProfile {
    /// The Catalog of their own galaxy.
    pub catalog: Arc<CatalogSnapshot>,
    /// The paths of the asset packs that they all have active besides.
    pub pack_files: BTreeSet<String>,
}

/// A buff that an asset pack adds to clients with `sg.client.capability.supplemental_buffs.v1`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupplementalBuff {
    pub name: String,
    /// Empty if it has none.
    pub icon: String,
}

/// What is known to be in one version of an asset pack. Clients are shown nothing of the pack besides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackContents {
    /// What stands for all contents of this version: the fingerprint of its files, or the signature of its
    /// manifest. `files` and `buffs` hold for clients with one of these, and so for none if it is empty.
    /// Only `sg.shared.assets.classic_base.v1` can go without versions: whoever gives none for it says that
    /// every client with the pack has them.
    pub hashes: BTreeSet<String>,
    /// The fingerprints of its list of templates. A pack with one of them has the `templates`, and nobody
    /// knows what else.
    pub template_hashes: BTreeSet<String>,
    pub templates: BTreeSet<String>,
    pub files: BTreeSet<String>,
    /// By the CRC that clients know them by.
    pub buffs: BTreeMap<u32, SupplementalBuff>,
}

/// What one visitor's client brings, besides the files of its galaxy.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ClientKit {
    /// The asset packs that it has or streams, with what is known to stand for their version.
    packs: BTreeMap<String, BTreeSet<String>>,
    streams: bool,
    /// Whether its galaxy lets it take in buffs of packs, and it can.
    takes_buffs: bool,
}

impl ClientKit {
    /// The kit of a client that was let into a space which uses the packs in `required`. Nobody gets in
    /// without these.
    pub fn new(
        galaxy: &GalaxySupport,
        client: Option<&ClientSupport>,
        required: &[AssetPackRequirement],
    ) -> Self {
        let undeclared;
        let client = match client {
            Some(client) => client,
            None => {
                undeclared = ClientSupport::undeclared(galaxy);
                &undeclared
            }
        };
        // A client cannot exceed its galaxy.
        let has = |id: &str| {
            let id = RequirementId::from(id);
            client.capabilities.contains(&id) && galaxy.supports.contains(&id)
        };
        let mut kit = Self {
            packs: BTreeMap::new(),
            streams: has(SYS_ASSETS_STREAM_V1),
            takes_buffs: has(SYS_SUPPLEMENTAL_BUFFS_V1),
        };
        for claim in &client.asset_packs {
            kit.add(claim.id.as_str(), claim.catalog_hash.as_deref());
        }
        for pack in required {
            let is_installed = client.asset_packs.iter().any(|claim| claim.satisfies(pack));
            if is_installed || !kit.mount(pack) {
                kit.add(pack.id.as_str(), pack.catalog_hash.as_deref());
            }
        }
        kit
    }

    /// Takes in what the manifest of a required pack lists, in place of any other version, if the client
    /// can stream it. It gets in with exactly that, or not at all. Returns whether it can.
    fn mount(&mut self, pack: &AssetPackRequirement) -> bool {
        let manifest = pack.stream_manifest.as_ref().filter(|_| self.streams);
        let Some(manifest) = manifest else {
            return false;
        };
        let hashes = [Some(manifest.signature()), pack.catalog_hash.as_deref()];
        self.acquire(pack.id.as_str(), hashes.into_iter().flatten());
        true
    }

    /// What it could come to have, once it has streamed all that it can of `required`.
    pub fn at_best(&self, required: &[AssetPackRequirement]) -> Self {
        let mut kit = self.clone();
        for pack in required {
            kit.mount(pack);
        }
        kit
    }

    fn add(&mut self, pack: &str, hash: Option<&str>) {
        let hashes = self.packs.entry(pack.to_owned()).or_default();
        hashes.extend(hash.filter(|hash| !hash.is_empty()).map(str::to_owned));
    }

    fn has_classic(&self) -> bool {
        self.packs.contains_key(ASSETS_CLASSIC_BASE_V1)
    }

    pub fn streams(&self) -> bool {
        self.streams
    }

    /// Takes in a pack that the client is reported to have by now, in the version with these fingerprints.
    /// It takes the place of the one that the client had, of which nothing is left.
    /// To be told of a pack does not count: a client may fail to get it, or go without.
    pub fn acquire<'a>(&mut self, pack: &str, hashes: impl IntoIterator<Item = &'a str>) {
        self.packs.remove(pack);
        self.add(pack, None);
        for hash in hashes {
            self.add(pack, Some(hash));
        }
    }
}

/// Something that clients were not sent, because they are not known to have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    /// The Origin Galaxy of the clients.
    pub origin_galaxy_id: String,
    pub visit_ids: Vec<u64>,
    /// What it was, as in `the buff 0x7A3B19C4`.
    pub what: String,
}

#[derive(Debug, Default)]
struct Known {
    galaxies: BTreeMap<String, ClientProfile>,
    /// What somebody has said of them. What every version of the classic base pack has is not in here.
    packs: BTreeMap<String, PackContents>,
}

impl PackContents {
    /// Whether they hold for a client that has the pack `id` with these fingerprints.
    fn are_in(&self, id: &str, hashes: &BTreeSet<String>) -> bool {
        let has_versions = !(self.hashes.is_empty() && self.template_hashes.is_empty());
        let is_universal = id == ASSETS_CLASSIC_BASE_V1 && !has_versions;
        is_universal || !self.hashes.is_disjoint(hashes)
    }
}

impl Known {
    /// The registered packs of a client, each with the fingerprints that the client has it with.
    fn packs_of<'a>(
        &'a self,
        kit: &'a ClientKit,
    ) -> impl Iterator<Item = (&'a str, &'a PackContents, &'a BTreeSet<String>)> {
        let packs = kit.packs.iter();
        packs.filter_map(|(id, hashes)| Some((id.as_str(), self.packs.get(id)?, hashes)))
    }

    /// Those that the client has in the version that somebody has checked.
    fn checked_packs_of<'a>(
        &'a self,
        kit: &'a ClientKit,
    ) -> impl Iterator<Item = (&'a str, &'a PackContents)> {
        let packs = self.packs_of(kit);
        let packs = packs.filter(|(id, contents, hashes)| contents.are_in(id, hashes));
        packs.map(|(id, contents, _)| (id, contents))
    }

    fn client<'a>(&'a self, galaxy: &str, kit: &'a ClientKit) -> Client<'a> {
        let listed = self.packs_of(kit).filter(|(id, contents, hashes)| {
            !contents.template_hashes.is_disjoint(hashes) || contents.are_in(id, hashes)
        });
        let listed = listed.map(|(id, contents, _)| (id, &contents.templates));
        Client {
            profile: self.galaxies.get(galaxy),
            has_classic: kit.has_classic(),
            packs: self.checked_packs_of(kit).collect(),
            templates: listed.collect(),
            takes_buffs: kit.takes_buffs,
        }
    }
}

/// Checks everything that [`SpaceManager`](crate::SpaceManager) shows.
///
/// The names of animations are in no Catalog, so that they are not checked. The characters of others are
/// for the Origin Adapter to show, which knows what stands in for what they wear.
#[derive(Default)]
pub(crate) struct Firewall {
    known: RwLock<Known>,
    blocked: Mutex<VecDeque<Blocked>>,
}

impl Firewall {
    pub fn pin(&self, galaxy: &str, profile: ClientProfile) {
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        known.galaxies.insert(galaxy.to_owned(), profile);
    }

    pub fn register(&self, pack: &str, contents: PackContents) {
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        known.packs.insert(pack.to_owned(), contents);
    }

    pub fn take_blocked(&self) -> Vec<Blocked> {
        let mut blocked = self.blocked.lock().unwrap_or_else(PoisonError::into_inner);
        blocked.drain(..).collect()
    }

    /// What tells the clients of a galaxy apart. Those with the same can show the same.
    pub fn class(&self, kit: &ClientKit) -> Vec<String> {
        let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
        // Everyone else lacks the files that every version of the pack has.
        let mut class = Vec::from_iter(kit.has_classic().then(|| "classic".to_owned()));
        let mut has_buffs = false;
        for (id, contents) in known.checked_packs_of(kit) {
            class.push(id.to_owned());
            has_buffs |= !contents.buffs.is_empty();
        }
        if has_buffs && kit.takes_buffs {
            class.push(SYS_SUPPLEMENTAL_BUFFS_V1.to_owned());
        }
        class
    }

    /// Whether a client can show an effect as it is.
    pub fn can_show(&self, galaxy: &str, kit: &ClientKit, effect: &Effect) -> bool {
        let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
        let client = known.client(galaxy, kit);
        match effect {
            Effect::BuffApplied { buff, .. } => client.icon_of(buff.crc).is_some(),
            Effect::EffectPlayed { effect, .. } => client.has(effect),
            _ => true,
        }
    }

    /// Whether a client can show an entity with the template that it has.
    pub fn has_template(&self, galaxy: &str, kit: &ClientKit, entity: &SceneEntity) -> bool {
        let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
        let client = known.client(galaxy, kit);
        client.has_template(&entity.asset_pack_id, &entity.template_path)
    }

    /// The frame without whatever these clients lack, who all have the same kit. `None` if nothing is
    /// left of it.
    pub fn screen<P: Look>(
        &self,
        galaxy: &str,
        kit: &ClientKit,
        visit_ids: &[u64],
        mut frame: P,
    ) -> Option<P> {
        let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
        let mut screen = Screen {
            client: known.client(galaxy, kit),
            missing: Vec::new(),
        };
        let is_left = frame.screen(&mut screen);
        let missing = screen.missing;
        if !missing.is_empty() {
            tracing::warn!(
                galaxy,
                ?visit_ids,
                ?missing,
                "clients were not sent what they are not known to have"
            );
            let mut blocked = self.blocked.lock().unwrap_or_else(PoisonError::into_inner);
            blocked.extend(missing.into_iter().map(|what| Blocked {
                origin_galaxy_id: galaxy.to_owned(),
                visit_ids: visit_ids.to_vec(),
                what,
            }));
            let excess = blocked.len().saturating_sub(MAX_BLOCKED);
            blocked.drain(..excess);
        }
        is_left.then_some(frame)
    }
}

/// What a client is known to have.
struct Client<'a> {
    /// Missing if nobody has said what the clients of the galaxy have.
    profile: Option<&'a ClientProfile>,
    /// Whether it has the files that every version of the classic base pack has.
    has_classic: bool,
    /// By their ids.
    packs: BTreeMap<&'a str, &'a PackContents>,
    /// The templates of packs of which at least these are known.
    templates: BTreeMap<&'a str, &'a BTreeSet<String>>,
    takes_buffs: bool,
}

impl Client<'_> {
    fn has(&self, path: &str) -> bool {
        let of_galaxy = self.profile.is_some_and(|profile| {
            profile.catalog.templates.contains_key(path) || profile.pack_files.contains(path)
        });
        let mut packs = self.packs.values();
        of_galaxy || self.has_classic(path) || packs.any(|contents| contents.files.contains(path))
    }

    /// Whether it has a file that is in every version of the classic base pack.
    fn has_classic(&self, path: &str) -> bool {
        self.has_classic && classic_files().contains(path)
    }

    /// Whether it has a template of the asset pack `pack`. That it has the pack is not enough: somebody has
    /// to have seen the template in there. Nor is it enough that another pack has one with this path, which
    /// can be something else. With an empty `pack`, it can be from anywhere.
    fn has_template(&self, pack: &str, path: &str) -> bool {
        if pack.is_empty() {
            let mut templates = self.templates.values();
            return self.has(path) || templates.any(|templates| templates.contains(path));
        }
        let files = self.packs.get(pack).map(|contents| &contents.files);
        let templates = self.templates.get(pack).copied();
        // The classic base is a part of what every galaxy ships, which its Catalog lists.
        let of_base = pack == ASSETS_CLASSIC_BASE_V1
            && (self.has_classic(path)
                || self.profile.is_some_and(|profile| {
                    self.has_classic && profile.catalog.templates.contains_key(path)
                }));
        of_base || (files.into_iter().chain(templates)).any(|known| known.contains(path))
    }

    /// The icon that it has for a buff, which may be empty. `None` if it does not know the buff.
    fn icon_of(&self, crc: u32) -> Option<&str> {
        let own = self.profile.and_then(|profile| {
            let (_, buff) = profile.catalog.buff_with_crc(crc)?;
            Some(buff.icon.as_deref().unwrap_or_default())
        });
        own.or_else(|| {
            let mut packs = self.packs.values().filter(|_| self.takes_buffs);
            packs.find_map(|contents| Some(contents.buffs.get(&crc)?.icon.as_str()))
        })
    }
}

/// The check of one frame.
pub(crate) struct Screen<'a> {
    client: Client<'a>,
    missing: Vec<String>,
}

impl Screen<'_> {
    /// Empties the path of a file that the clients lack. Returns whether it did.
    fn path(&mut self, what: &str, path: &mut String) -> bool {
        let lacks = !path.is_empty() && !self.client.has(path);
        if lacks {
            self.withhold(what, path);
        }
        lacks
    }

    fn withhold(&mut self, what: &str, path: &mut String) {
        let path = std::mem::take(path);
        self.missing.push(format!("{what} `{path}`"));
    }

    /// Leaves only a buff that the clients know, with the icon that they know it by.
    fn buff(&mut self, crc: &mut u32, icon: &mut String) {
        let known = match *crc {
            0 => None,
            crc => self.client.icon_of(crc),
        };
        let own_icon = known.unwrap_or_default().to_owned();
        if *crc != 0 && known.is_none() {
            self.missing.push(format!("the buff 0x{crc:08X}"));
            *crc = 0;
        }
        if !icon.is_empty() && *icon != own_icon {
            self.missing.push(format!("the icon `{icon}`"));
        }
        *icon = own_icon;
    }

    fn entity(&mut self, entity: &mut SceneEntity) {
        let path = &mut entity.template_path;
        let pack = &entity.asset_pack_id;
        if path.is_empty() || self.client.has_template(pack, path) {
            return;
        }
        self.withhold("the template", path);
        if let Some(missing) = self.missing.last_mut().filter(|_| !pack.is_empty()) {
            missing.push_str(&format!(" of `{pack}`"));
        }
    }
}

/// Something for clients to look at or listen to.
pub(crate) trait Look: Into<sg_proto::Payload> {
    /// Takes out whatever the clients lack. Returns whether anything is left to show.
    fn screen(&mut self, screen: &mut Screen<'_>) -> bool;
}

impl Look for DisplayFrame {
    fn screen(&mut self, screen: &mut Screen<'_>) -> bool {
        match self {
            // One without buff or effect still has a name and a label.
            Self::StateShown(state) => {
                screen.buff(&mut state.buff_crc, &mut state.buff_icon);
                screen.path("the effect", &mut state.effect);
                true
            }
            Self::ActionShown(action) => {
                let effect = screen.path("the effect", &mut action.effect);
                let travel = screen.path("the travelling effect", &mut action.travel_effect);
                let rest = [
                    &action.animation,
                    &action.reaction,
                    &action.effect,
                    &action.travel_effect,
                ];
                !(effect || travel) || rest.iter().any(|path| !path.is_empty())
            }
            Self::AttributesShown(_) | Self::FlyText(_) => true,
        }
    }
}

impl Look for SceneFrame {
    fn screen(&mut self, screen: &mut Screen<'_>) -> bool {
        match self {
            Self::Shown(shown) => {
                if let Some(entity) = &mut shown.entity {
                    screen.entity(entity);
                }
                true
            }
            Self::Performance(shown) => {
                let effect = screen.path("the effect", &mut shown.effect);
                let sound = screen.path("the sound", &mut shown.sound);
                let rest = [&shown.animation, &shown.speech, &shown.effect, &shown.sound];
                !(effect || sound) || rest.iter().any(|path| !path.is_empty())
            }
            Self::Moved(_) | Self::Removed(_) | Self::Notice(_) | Self::Used(_) => true,
        }
    }
}

impl Look for FlightFrame {
    /// Clients show a ship of their own for one that they lack.
    fn screen(&mut self, _: &mut Screen<'_>) -> bool {
        true
    }
}

impl Look for EnterSpaceResponse {
    fn screen(&mut self, screen: &mut Screen<'_>) -> bool {
        self.entities
            .iter_mut()
            .for_each(|entity| screen.entity(entity));
        true
    }
}
