//! Shared Spaces that creators make, and the nodes that host them.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::sync::{Mutex, MutexGuard, PoisonError};

use sg_platform_api::hosting::{
    Catalogue, HostingState, Lifecycle, NodeSync, SpaceAccess, SpaceBuild,
};
use sg_platform_api::Access;

use crate::config::{Opening, SpaceConfig};
use crate::visit::TOKEN_SECS;

/// How long a node counts as reachable after it last asked which Spaces to host. It asks every second.
pub const REACHABLE_SECS: u64 = 15;
/// For how long after a visit token was given out someone may still arrive with it, or be on the way
/// into the game.
const EXPECTED_SECS: u64 = TOKEN_SECS + 30;

/// A Space as its creator made it.
#[derive(Clone, Debug, PartialEq)]
pub struct MadeSpace {
    pub space_id: String,
    pub account_id: String,
    /// The creator's handle.
    pub owner: String,
    pub node_id: String,
    pub name: String,
    pub blurb: String,
    pub build: SpaceBuild,
    /// Those of the scene in `build`.
    pub scene_id: String,
    pub max_visitors: u32,
    pub access: SpaceAccess,
    pub listed: bool,
    pub state: Lifecycle,
    /// Rises with every start.
    pub revision: u64,
    pub started: Option<Started>,
    pub started_at_unix: Option<u64>,
    pub problem: Option<String>,
    pub takedown_reason: Option<String>,
}

/// What a Space last started with. While it is open, this is what visitors find, whatever its creator
/// has saved since.
#[derive(Clone, Debug, PartialEq)]
pub struct Started {
    pub build: SpaceBuild,
    /// Those of the scene in `build`.
    pub scene_id: String,
    pub max_visitors: u32,
}

/// A Shared Space, whether the operator configured it or a creator made it.
#[derive(Clone, Debug)]
pub struct Space {
    pub settings: SpaceConfig,
    /// `None` for one from the configuration.
    pub made: Option<Made>,
}

/// What is different about a Space that a creator made.
#[derive(Clone, Debug)]
pub struct Made {
    pub account_id: String,
    pub state: Lifecycle,
    /// Only its link leads to it.
    pub by_link: bool,
    pub max_visitors: u32,
    pub started_at_unix: Option<u64>,
}

impl Deref for Space {
    type Target = SpaceConfig;

    fn deref(&self) -> &SpaceConfig {
        &self.settings
    }
}

impl From<SpaceConfig> for Space {
    fn from(settings: SpaceConfig) -> Self {
        Self {
            settings,
            made: None,
        }
    }
}

impl From<MadeSpace> for Space {
    fn from(space: MadeSpace) -> Self {
        let by_link = space.access == SpaceAccess::Link;
        let started = space.started.filter(|_| space.state.is_open());
        let (scene_id, max_visitors) = match started {
            Some(started) => (started.scene_id, started.max_visitors),
            None => (space.scene_id, space.max_visitors),
        };
        let (access, hosted_by) = match space.access {
            SpaceAccess::Public | SpaceAccess::Link => (Access::Public, None),
            SpaceAccess::Community { slug } => (Access::Guild { slug: slug.clone() }, Some(slug)),
        };
        Self {
            settings: SpaceConfig {
                space_id: space.space_id,
                node_id: space.node_id,
                name: space.name,
                blurb: space.blurb,
                scene_id,
                hosted_by,
                schedulers: Vec::new(),
                opening: Opening::Always,
                access,
                listed: space.listed && !by_link,
                tags: Vec::new(),
            },
            made: Some(Made {
                account_id: space.account_id,
                state: space.state,
                by_link,
                max_visitors,
                started_at_unix: space.started_at_unix,
            }),
        }
    }
}

impl Space {
    /// Whether anyone but its creator and the operator may know of it.
    pub fn is_known(&self) -> bool {
        !matches!(
            self.made.as_ref().map(|made| made.state),
            Some(Lifecycle::Draft | Lifecycle::TakenDown)
        )
    }

    /// Whether terminals may show it, if their galaxy wants that.
    pub fn is_for_terminals(&self) -> bool {
        !self.made.as_ref().is_some_and(|made| made.by_link)
    }
}

/// Why a [`NodeSync`] that its node did sign is not taken: it repeats or precedes one that was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaleSync;

/// The nodes that host creators' Spaces. Kept in memory: a node says it all again when asked.
#[derive(Default)]
pub struct Hosts {
    known: Mutex<Known>,
    /// Serializes `hear` and SQLite `settle_spaces` across overlapping node sync requests without
    /// blocking readers.
    syncing: Mutex<()>,
}

#[derive(Default)]
struct Known {
    nodes: BTreeMap<String, Host>,
    /// When a visit token was last given out for a Space.
    expected: BTreeMap<String, u64>,
    /// When this began. Tokens may have been given out before that.
    since: Option<u64>,
}

struct Host {
    boot_id: String,
    seq: u64,
    sent_at: u64,
    heard_at: u64,
    catalogue: Option<Catalogue>,
    /// The Spaces that it runs, with their revisions.
    running: BTreeMap<String, u64>,
}

impl Hosts {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serializes concurrent node sync transitions (`hear` + `settle_spaces`).
    pub fn syncing(&self) -> MutexGuard<'_, ()> {
        self.syncing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes what a node says about itself. Returns whether its catalogue is known.
    pub fn hear(&self, sync: &NodeSync, now: u64) -> Result<bool, StaleSync> {
        let mut known = self.known();
        known.since.get_or_insert(now);
        known
            .expected
            .retain(|_, at| now.saturating_sub(*at) < EXPECTED_SECS);
        let last = known.nodes.remove(&sync.node_id);
        let is_stale = last.as_ref().is_some_and(|last| {
            if last.boot_id == sync.boot_id {
                sync.seq <= last.seq
            } else {
                sync.sent_at_unix < last.sent_at
            }
        });
        if is_stale {
            known
                .nodes
                .extend(last.map(|last| (sync.node_id.clone(), last)));
            return Err(StaleSync);
        }
        // Another start of the node may offer something else.
        let kept = last.filter(|last| last.boot_id == sync.boot_id);
        let catalogue = sync
            .catalogue
            .clone()
            .or_else(|| kept.and_then(|last| last.catalogue));
        let is_known = catalogue.is_some();
        let running = sync.spaces.iter().filter_map(|space| match space.state {
            HostingState::Running { .. } => Some((space.space_id.clone(), space.revision)),
            HostingState::Failed { .. } => None,
        });
        let running = running.collect();
        known.nodes.insert(
            sync.node_id.clone(),
            Host {
                boot_id: sync.boot_id.clone(),
                seq: sync.seq,
                sent_at: sync.sent_at_unix,
                heard_at: now,
                catalogue,
                running,
            },
        );
        Ok(is_known)
    }

    /// Whether the node asked for its Spaces lately.
    pub fn is_reachable(&self, node_id: &str, now: u64) -> bool {
        let known = self.known();
        let node = known.nodes.get(node_id);
        node.is_some_and(|node| node.is_reachable(now))
    }

    /// Whether the node runs this start of a Space, by what it said last.
    pub fn runs(&self, space: &MadeSpace, now: u64) -> bool {
        let known = self.known();
        let node = known.nodes.get(&space.node_id);
        node.filter(|node| node.is_reachable(now))
            .is_some_and(|node| node.running.get(&space.space_id) == Some(&space.revision))
    }

    /// What a node that is reachable offers.
    pub fn catalogue(&self, node_id: &str, now: u64) -> Option<Catalogue> {
        let known = self.known();
        let node = known.nodes.get(node_id).filter(|n| n.is_reachable(now))?;
        node.catalogue.clone()
    }

    /// What each reachable node offers, by its ID.
    pub fn catalogues(&self, now: u64) -> BTreeMap<String, Catalogue> {
        let known = self.known();
        let reachable = known.nodes.iter().filter(|(_, n)| n.is_reachable(now));
        reachable
            .filter_map(|(id, node)| Some((id.clone(), node.catalogue.clone()?)))
            .collect()
    }

    /// Notes that someone is about to get a token for the Space, so that it does not go to sleep
    /// before they are there.
    pub fn expect(&self, space_id: &str, now: u64) {
        self.known().expected.insert(space_id.to_owned(), now);
    }

    pub fn is_expected(&self, space_id: &str, now: u64) -> bool {
        let known = self.known();
        let recent = |at: &u64| now.saturating_sub(*at) < EXPECTED_SECS;
        known.expected.get(space_id).is_some_and(recent) || known.since.as_ref().is_none_or(recent)
    }
}

impl Host {
    fn is_reachable(&self, now: u64) -> bool {
        now.saturating_sub(self.heard_at) < REACHABLE_SECS
    }
}

/// Everything that creators can pick from `catalogues`. Where two nodes offer something under the same
/// ID, the first one's description counts. A module that a node has only because others need it is no
/// offer, and does not hide that of another node.
pub fn all_offers(catalogues: &BTreeMap<String, Catalogue>) -> Catalogue {
    let mut all = Catalogue::default();
    let mut seen = BTreeSet::new();
    for catalogue in catalogues.values() {
        for scene in &catalogue.scenes {
            if seen.insert(format!("scene {}", scene.id)) {
                all.scenes.push(scene.clone());
            }
        }
        for module in catalogue.modules.iter().filter(|m| m.offered) {
            if seen.insert(format!("module {}", module.id)) {
                all.modules.push(module.clone());
            }
        }
        for pack in &catalogue.asset_packs {
            if seen.insert(format!("pack {}", pack.id)) {
                all.asset_packs.push(pack.clone());
            }
        }
        all.max_spaces += catalogue.max_spaces;
        all.sleep_after_secs = all.sleep_after_secs.max(catalogue.sleep_after_secs);
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync(boot_id: &str, seq: u64, sent_at_unix: u64, catalogue: bool) -> NodeSync {
        NodeSync {
            node_id: "node-1".into(),
            audience: "platform.test".into(),
            boot_id: boot_id.into(),
            seq,
            sent_at_unix,
            catalogue: catalogue.then(Catalogue::default),
            spaces: Vec::new(),
        }
    }

    #[test]
    fn a_node_is_asked_for_its_catalogue_once_for_each_start() {
        let hosts = Hosts::default();
        assert_eq!(hosts.hear(&sync("a", 1, 100, false), 100), Ok(false));
        assert_eq!(hosts.hear(&sync("a", 2, 101, true), 101), Ok(true));
        assert_eq!(hosts.hear(&sync("a", 3, 102, false), 102), Ok(true));
        assert!(hosts.catalogue("node-1", 102).is_some());
        assert_eq!(hosts.hear(&sync("b", 1, 103, false), 103), Ok(false));
        assert!(hosts.catalogue("node-1", 103).is_none());
    }

    #[test]
    fn what_a_node_said_before_is_not_heard_again() {
        let hosts = Hosts::default();
        hosts.hear(&sync("a", 5, 100, true), 100).unwrap();
        assert_eq!(hosts.hear(&sync("a", 5, 100, true), 101), Err(StaleSync));
        assert_eq!(hosts.hear(&sync("b", 9, 99, true), 101), Err(StaleSync));
        assert_eq!(hosts.hear(&sync("a", 6, 101, false), 101), Ok(true));
    }

    #[test]
    fn a_node_that_fell_silent_offers_nothing() {
        let hosts = Hosts::default();
        hosts.hear(&sync("a", 1, 100, true), 100).unwrap();
        assert!(hosts.is_reachable("node-1", 100 + REACHABLE_SECS - 1));
        assert!(!hosts.is_reachable("node-1", 100 + REACHABLE_SECS));
        assert!(hosts.catalogues(100 + REACHABLE_SECS).is_empty());
    }

    #[test]
    fn someone_with_a_token_is_expected_until_it_has_run_out() {
        let hosts = Hosts::default();
        hosts.hear(&sync("a", 1, 100, true), 100).unwrap();
        // An earlier start of the Platform may have given one out.
        assert!(hosts.is_expected("cantina", 101));
        let later = 100 + EXPECTED_SECS;
        assert!(!hosts.is_expected("cantina", later));
        hosts.expect("cantina", later);
        assert!(hosts.is_expected("cantina", later + TOKEN_SECS));
        assert!(!hosts.is_expected("cantina", later + EXPECTED_SECS));
    }
}
