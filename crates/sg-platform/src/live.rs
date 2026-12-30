//! Which Shared Spaces are live right now. Kept in memory: after a restart, a room reappears with
//! its node's next heartbeat. Which heartbeat was the last is stored, so an old one cannot bring a
//! room back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use sg_modules::SpaceRequirements;
use sg_platform_api::signed::read_requirements;
use sg_platform_api::{
    CommunityRef, EntryVerdict, GalaxyReach, HostedSpace, NodeHeartbeat, OriginSpace, PresenceKey,
    SpaceDirectory, SpaceReach, SpaceRow, SpaceStatus, StoreError,
};

use crate::compat::{verdict, Standing};
use crate::config::{Config, Opening, SpaceConfig};
use crate::hosting::{Hosts, Space};
use crate::store::Store;

/// How long a node counts as live after a heartbeat.
pub const LIVE_SECS: u64 = 45;
/// How far a node's clock may be off.
pub const MAX_SKEW_SECS: u64 = 60;

/// One date of a Shared Space.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpaceDate {
    pub event_id: String,
    #[serde(skip)]
    pub space_id: String,
    pub starts_at_unix: u64,
    pub ends_at_unix: u64,
}

impl SpaceDate {
    fn is_running(&self, now: u64) -> bool {
        self.starts_at_unix <= now && now < self.ends_at_unix
    }
}

/// A date that a scheduler wants to add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewDate {
    pub event_id: String,
    pub space_id: String,
    pub account_id: String,
    pub starts_at_unix: u64,
    pub ends_at_unix: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateRefusal {
    /// The configuration names the handle, but as that of an account which was deleted.
    NotAScheduler,
    Overlaps,
    TooMany,
}

/// Why a heartbeat that its node did sign is not taken.
#[derive(Clone, Debug, PartialEq)]
pub enum HeartbeatRefusal {
    /// The node's clock and this one are too far apart.
    ClockSkew,
    /// It repeats or precedes one that was taken.
    Stale,
    /// Whether it is stale cannot be known, or would not be after a restart.
    Storage(StoreError),
}

/// Joins what nodes report with what the configuration and the store know.
pub struct LiveSpaces {
    /// The nodes that ask which creators' Spaces to host.
    pub hosts: Hosts,
    config: Arc<Config>,
    store: Arc<dyn Store>,
    nodes: Mutex<BTreeMap<String, Node>>,
    /// Held while a heartbeat is stored and shown, so that both happen in the same order. `nodes`
    /// is not, since readers would wait for the disk.
    accepting: Mutex<()>,
}

/// What a node said last.
struct Node {
    received_at: u64,
    /// Only Spaces that are assigned to it.
    hosts: BTreeMap<String, Room>,
    /// Spaces it spoke for that are not its own.
    ignored: BTreeSet<String>,
}

#[derive(Clone)]
struct Room {
    hosted: HostedSpace,
    /// Since when its node has hosted it, without having stopped or fallen silent in between.
    since: u64,
}

impl Node {
    fn is_live(&self, now: u64) -> bool {
        now.saturating_sub(self.received_at) < LIVE_SECS
    }
}

impl LiveSpaces {
    pub fn new(config: Arc<Config>, store: Arc<dyn Store>) -> Self {
        Self {
            hosts: Hosts::default(),
            config,
            store,
            nodes: Mutex::default(),
            accepting: Mutex::default(),
        }
    }

    /// Takes a heartbeat whose signature, node and audience have been checked. This waits for the
    /// disk.
    pub fn accept(&self, heartbeat: NodeHeartbeat, now: u64) -> Result<(), HeartbeatRefusal> {
        if heartbeat.sent_at_unix.abs_diff(now) > MAX_SKEW_SECS {
            return Err(HeartbeatRefusal::ClockSkew);
        }
        let _in_order = self
            .accepting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match self.store.take_heartbeat(&heartbeat) {
            Ok(true) => {}
            Ok(false) => return Err(HeartbeatRefusal::Stale),
            Err(error) => return Err(HeartbeatRefusal::Storage(error)),
        }
        let is_configured = |space: &HostedSpace| self.space(&space.space_id).is_some();
        let known = if heartbeat.spaces.iter().all(is_configured) {
            Vec::new()
        } else {
            self.made().map_err(HeartbeatRefusal::Storage)?
        };
        let (hosts, foreign): (Vec<_>, Vec<_>) = heartbeat.spaces.into_iter().partition(|space| {
            let space_id = &space.space_id;
            let made = || known.iter().find(|made| made.space_id == *space_id);
            let node = self.space(space_id).map(|space| &space.node_id);
            node.or_else(|| made().map(|made| &made.node_id)) == Some(&heartbeat.node_id)
        });
        // What a creator's Space requires is kept from its start.
        let required: Vec<_> = hosts
            .iter()
            .filter(|space| self.space(&space.space_id).is_some())
            .map(|space| (&*space.space_id, &space.requirements))
            .collect();
        self.store
            .keep_requirements(&required)
            .map_err(HeartbeatRefusal::Storage)?;
        let ignored: BTreeSet<String> = foreign.into_iter().map(|space| space.space_id).collect();
        let mut nodes = self.nodes();
        let last = nodes.remove(&heartbeat.node_id);
        let known_ignored = last.as_ref().map(|last| &last.ignored);
        for space_id in &ignored {
            if known_ignored.is_some_and(|known| known.contains(space_id)) {
                continue;
            }
            tracing::warn!(
                node_id = heartbeat.node_id,
                space_id,
                "ignored a Shared Space that is not assigned to this node"
            );
        }
        let is_new = |space: &HostedSpace| {
            let known = last
                .as_ref()
                .and_then(|last| last.hosts.get(&space.space_id));
            known.is_none_or(|room| room.hosted.requirements != space.requirements)
        };
        let new: BTreeSet<String> = hosts
            .iter()
            .filter(|space| is_new(space))
            .map(|space| space.space_id.clone())
            .collect();
        let known_rooms = last
            .filter(|last| last.is_live(now))
            .map(|last| last.hosts)
            .unwrap_or_default();
        nodes.insert(
            heartbeat.node_id,
            Node {
                received_at: now,
                hosts: hosts
                    .into_iter()
                    .map(|hosted| HostedSpace {
                        // Who is there is for `count_hosted_nights` and not kept.
                        present: BTreeSet::new(),
                        ..hosted
                    })
                    .map(|hosted| {
                        let known = known_rooms.get(&hosted.space_id);
                        let since = known.map_or(now, |room| room.since);
                        (hosted.space_id.clone(), Room { hosted, since })
                    })
                    .collect(),
                ignored,
            },
        );
        drop(nodes);
        if !new.is_empty() {
            for galaxy in &self.config.galaxies {
                self.warn_of_gaps(&galaxy.galaxy_id, |space_id| new.contains(space_id), now);
            }
        }
        Ok(())
    }

    /// Logs which of these Shared Spaces a galaxy lets its players into without having what they
    /// require. Its terminals leave those out, which otherwise looks as if they did not exist.
    pub fn warn_of_gaps(&self, galaxy_id: &str, concerns: impl Fn(&str) -> bool, now: u64) {
        let spaces = match self.origin_spaces(galaxy_id, now) {
            Ok(spaces) => spaces,
            Err(error) => {
                tracing::warn!(galaxy_id, %error, "cannot tell what a galaxy lacks");
                return;
            }
        };
        for space in spaces {
            let EntryVerdict::Unsupported { galaxy, .. } = &space.support else {
                continue;
            };
            if !space.on_terminals || !concerns(&space.space_id) {
                continue;
            }
            let requirements = galaxy.requirements.iter().map(|id| id.as_str());
            let packs = galaxy.asset_packs.iter().map(|id| id.as_str());
            let missing: Vec<_> = requirements.chain(packs).collect();
            tracing::warn!(
                galaxy_id,
                space_id = space.space_id,
                missing = missing.join(", "),
                "players of a galaxy cannot enter a Shared Space, and its terminals leave it out, until \
                 the galaxy lists what is missing in its `supports` and `asset_packs`"
            );
        }
    }

    /// Counts the dates that were running in the rooms of an accepted heartbeat as hosted nights. One
    /// takes at least two visitors, of whom one is whoever set the date, with a character they show:
    /// a night that counted for a hidden character would tell the other visitors whose it is.
    /// `key` is the one that this node marks its visitors with.
    pub fn count_hosted_nights(
        &self,
        heartbeat: &NodeHeartbeat,
        key: &PresenceKey,
        now: u64,
    ) -> Result<(), StoreError> {
        // Who was there is true of the moment the node looked, however long its report took to get
        // here. A clock that is ahead does not make it later than now.
        let seen_at = heartbeat.sent_at_unix.min(now);
        for room in &heartbeat.spaces {
            let is_own = self
                .space(&room.space_id)
                .is_some_and(|space| space.node_id == heartbeat.node_id);
            if !is_own || room.visitors < 2 || room.present.is_empty() {
                continue;
            }
            let is_present = |galaxy_id: &str, character_id: &str| {
                room.present.contains(&key.mark(
                    &heartbeat.boot_id,
                    heartbeat.seq,
                    &room.space_id,
                    galaxy_id,
                    character_id,
                ))
            };
            self.store
                .count_hosted_night(&room.space_id, seen_at, &is_present)?;
        }
        Ok(())
    }

    /// A Shared Space from the configuration.
    pub fn space(&self, space_id: &str) -> Option<&SpaceConfig> {
        let mut spaces = self.config.spaces.iter();
        spaces.find(|space| space.space_id == space_id)
    }

    /// A Shared Space from the configuration, or one that a creator made and that is no draft and was
    /// not taken down. This waits for the disk.
    pub fn find(&self, space_id: &str) -> Result<Option<Space>, StoreError> {
        if let Some(space) = self.space(space_id) {
            return Ok(Some(space.clone().into()));
        }
        let made = self.store.made_space(space_id)?.map(Space::from);
        Ok(made.filter(Space::is_known))
    }

    /// Everything that [`find`](Self::find) finds: the configuration in its order, and then what
    /// creators made, oldest first.
    fn all(&self) -> Result<Vec<Space>, StoreError> {
        let configured = self.config.spaces.iter().cloned().map(Space::from);
        let made = self.made()?.into_iter().filter(Space::is_known);
        Ok(configured.chain(made).collect())
    }

    fn made(&self) -> Result<Vec<Space>, StoreError> {
        let made = self.store.made_spaces()?;
        Ok(made.into_iter().map(Space::from).collect())
    }

    /// The names of the Shared Spaces, by ID.
    pub fn names(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let all = self.all()?.into_iter().map(|space| space.settings);
        Ok(all.map(|space| (space.space_id, space.name)).collect())
    }

    /// What `space`'s node says about it, while that node is live.
    pub fn room(&self, space: &SpaceConfig, now: u64) -> Option<HostedSpace> {
        self.live_room(space, now).map(|room| room.hosted)
    }

    fn live_room(&self, space: &SpaceConfig, now: u64) -> Option<Room> {
        let nodes = self.nodes();
        let node = nodes.get(&space.node_id)?;
        node.is_live(now)
            .then(|| node.hosts.get(&space.space_id).cloned())
            .flatten()
    }

    /// When a Space that is open now opened: when its node began to host it or its dates began,
    /// whichever was later.
    fn opened_at(&self, space: &Space, since: u64, now: u64) -> Result<u64, StoreError> {
        Ok(match space.opening {
            Opening::Always => since,
            Opening::Scheduled => {
                let dates_since = self.store.dates_since(&space.space_id, now)?;
                since.max(dates_since.unwrap_or(since))
            }
        })
    }

    /// `dates` are those of every Space that have not ended, earliest first.
    pub fn status(
        &self,
        space: &Space,
        room: Option<&HostedSpace>,
        dates: &[SpaceDate],
        now: u64,
    ) -> SpaceStatus {
        if let Some(made) = &space.made {
            // One that sleeps is open too: whoever enters wakes it.
            if !made.state.is_open() || !self.hosts.is_reachable(&space.node_id, now) {
                return SpaceStatus::Offline;
            }
            let room = room.filter(|_| made.state.is_awake());
            return SpaceStatus::Open {
                visitors: room.map_or(0, |room| room.visitors),
                max_visitors: made.max_visitors,
                galaxies: room.map(|room| room.galaxies.clone()).unwrap_or_default(),
            };
        }
        let mut own = dates.iter().filter(|date| date.space_id == space.space_id);
        let may_open = match space.opening {
            Opening::Always => true,
            Opening::Scheduled => own.clone().any(|date| date.is_running(now)),
        };
        if let Some(room) = room.filter(|_| may_open) {
            return SpaceStatus::Open {
                visitors: room.visitors,
                max_visitors: room.max_visitors,
                galaxies: room.galaxies.clone(),
            };
        }
        match own.find(|date| date.starts_at_unix > now) {
            Some(date) => SpaceStatus::Scheduled {
                event_id: date.event_id.clone(),
                starts_at_unix: date.starts_at_unix,
                ends_at_unix: date.ends_at_unix,
            },
            None => SpaceStatus::Offline,
        }
    }

    /// What `space` requires: what its live node enforces, or else what it required when it last ran.
    /// `None` if it never ran. Those of a creator's Space are known from its start.
    pub fn requirements(
        &self,
        space: &Space,
        room: Option<&HostedSpace>,
    ) -> Result<Option<SpaceRequirements>, StoreError> {
        if let Some(room) = room.filter(|_| space.made.is_none()) {
            return Ok(Some(room.requirements.clone()));
        }
        Ok(self.last_required()?.remove(&space.space_id))
    }

    /// What each Shared Space required when it last ran, by its ID.
    fn last_required(&self) -> Result<BTreeMap<String, SpaceRequirements>, StoreError> {
        let kept = self.store.requirements()?.into_iter();
        Ok(kept
            .filter_map(|(space_id, json)| {
                let required = read_requirements(&json, self.config.allow_loopback_http_manifests);
                Some((space_id, required?))
            })
            .collect())
    }

    /// How `space` stands with every open galaxy, for whoever makes it.
    pub fn reach(&self, space: &Space, now: u64) -> Result<SpaceReach, StoreError> {
        let required = self.requirements(space, self.room(space, now).as_ref())?;
        self.reach_of(&space.space_id, required.as_ref())
    }

    /// How a Shared Space with these requirements would stand with every open galaxy.
    pub fn reach_of(
        &self,
        space_id: &str,
        required: Option<&SpaceRequirements>,
    ) -> Result<SpaceReach, StoreError> {
        let open = self.config.galaxies.iter().filter(|g| g.is_open());
        Ok(SpaceReach {
            requires: required.map(Into::into),
            galaxies: open
                .map(|galaxy| {
                    let standing = Standing::load(&self.config, &*self.store, &galaxy.galaxy_id)?;
                    Ok(GalaxyReach {
                        galaxy_id: galaxy.galaxy_id.clone(),
                        allowed: standing.allows(space_id),
                        support: verdict(&standing.support, required),
                    })
                })
                .collect::<Result<_, StoreError>>()?,
        })
    }

    /// Every Shared Space with what the galaxy decided about it and what the galaxy lacks for it.
    pub fn origin_spaces(&self, galaxy_id: &str, now: u64) -> Result<Vec<OriginSpace>, StoreError> {
        let standing = Standing::load(&self.config, &*self.store, galaxy_id)?;
        let mut last_required = self.last_required()?;
        let all = self.all()?;
        let spaces = all.iter().map(|space| {
            let space_id = &space.space_id;
            let last = last_required.remove(space_id);
            let room = self.room(space, now).filter(|_| space.made.is_none());
            let required = room.map(|room| room.requirements).or(last);
            OriginSpace {
                space_id: space_id.clone(),
                name: space.name.clone(),
                requires: required.as_ref().map(Into::into),
                allowed: standing.allows(space_id),
                entry_rule: standing.entry_rule(space_id),
                on_terminals: space.is_for_terminals() && standing.advertises(space_id),
                terminal_rule: standing.terminal_rule(space_id),
                support: verdict(&standing.support, required.as_ref()),
            }
        });
        Ok(spaces.collect())
    }

    /// The Spaces that `shown` picks, as `galaxy` sees them, in the order of [`list_position`]. Of
    /// those that `told` does not pick, nothing is said about the way in. A host is named only while
    /// its listing is public.
    fn describe(
        &self,
        shown: impl Fn(&Space) -> bool,
        galaxy: Option<&Standing>,
        told: impl Fn(&Space) -> bool,
        now: u64,
    ) -> Result<Vec<SpaceRow>, StoreError> {
        let mut spaces = self.all()?;
        spaces.retain(|space| shown(space));
        let dates = self.store.dates(now)?;
        let hosts = spaces
            .iter()
            .filter_map(|space| space.hosted_by.as_deref())
            .collect();
        let host_names = self.store.public_names(&hosts, now)?;
        let mut last_required = match galaxy {
            Some(_) => self.last_required()?,
            None => BTreeMap::new(),
        };
        let mut rows = spaces
            .iter()
            .map(|space| {
                let (room, since) = self
                    .live_room(space, now)
                    .map(|room| (room.hosted, room.since))
                    .unzip();
                let last = last_required.remove(&space.space_id);
                let reported = room.as_ref().filter(|_| space.made.is_none());
                let required = reported.map(|room| &room.requirements);
                let entry = galaxy
                    .filter(|_| told(space))
                    .map(|galaxy| galaxy.entry(&space.space_id, required.or(last.as_ref())));
                let status = self.status(space, room.as_ref(), &dates, now);
                let since = match &space.made {
                    // It is open from its start, asleep or not.
                    Some(made) => made.started_at_unix,
                    None => since,
                };
                let opened_at_unix = since
                    .filter(|_| matches!(status, SpaceStatus::Open { .. }))
                    .map(|since| self.opened_at(space, since, now))
                    .transpose()?;
                Ok(SpaceRow {
                    space_id: space.space_id.clone(),
                    name: space.name.clone(),
                    blurb: space.blurb.clone(),
                    status,
                    opened_at_unix,
                    // What a creator's Space started with is known without its node.
                    scene_id: reported
                        .map_or(&space.scene_id, |room| &room.scene_id)
                        .clone(),
                    hosted_by: space.hosted_by.as_ref().and_then(|slug| {
                        Some(CommunityRef {
                            slug: slug.clone(),
                            name: host_names.get(slug)?.clone(),
                        })
                    }),
                    access: space.access.clone(),
                    entry,
                    by_creator: space.made.is_some(),
                })
            })
            .collect::<Result<Vec<SpaceRow>, StoreError>>()?;
        rows.sort_by_key(|row| list_position(&row.status));
        Ok(rows)
    }

    fn standing(&self, galaxy_id: Option<&str>) -> Result<Option<Standing>, StoreError> {
        galaxy_id
            .map(|galaxy_id| Standing::load(&self.config, &*self.store, galaxy_id))
            .transpose()
    }

    fn nodes(&self) -> MutexGuard<'_, BTreeMap<String, Node>> {
        self.nodes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Open Spaces come first, then by date, then those that are offline.
pub fn list_position(status: &SpaceStatus) -> (u8, u64) {
    match status {
        SpaceStatus::Open { .. } => (0, 0),
        SpaceStatus::Scheduled { starts_at_unix, .. } => (1, *starts_at_unix),
        SpaceStatus::Offline => (2, 0),
    }
}

impl SpaceDirectory for LiveSpaces {
    fn rows(&self, galaxy_id: Option<&str>, now_unix: u64) -> Result<Vec<SpaceRow>, StoreError> {
        let galaxy = self.standing(galaxy_id)?;
        let listed = |space: &Space| space.listed;
        self.describe(listed, galaxy.as_ref(), |space| space.is_public(), now_unix)
    }

    fn terminal_rows(&self, galaxy_id: &str, now_unix: u64) -> Result<Vec<SpaceRow>, StoreError> {
        let galaxy = Standing::load(&self.config, &*self.store, galaxy_id)?;
        let shown = |space: &Space| space.is_for_terminals() && galaxy.advertises(&space.space_id);
        self.describe(shown, Some(&galaxy), |_| true, now_unix)
    }

    fn terminal_preview(
        &self,
        galaxy_id: &str,
        now_unix: u64,
    ) -> Result<Vec<SpaceRow>, StoreError> {
        let galaxy = Standing::load(&self.config, &*self.store, galaxy_id)?;
        // That a terminal shows a Space says that its galaxy allows it.
        let shown = |space: &Space| space.is_public() && galaxy.advertises(&space.space_id);
        self.describe(shown, Some(&galaxy), |space| space.is_public(), now_unix)
    }

    fn row(
        &self,
        space_id: &str,
        galaxy_id: Option<&str>,
        now_unix: u64,
    ) -> Result<Option<SpaceRow>, StoreError> {
        let galaxy = self.standing(galaxy_id)?;
        let shown = |space: &Space| space.space_id == space_id;
        let mut rows = self.describe(shown, galaxy.as_ref(), |s| s.is_public(), now_unix)?;
        Ok(rows.pop())
    }

    fn next_date(&self, space_id: &str, now_unix: u64) -> Result<Option<u64>, StoreError> {
        let dates = self.store.dates(now_unix)?;
        Ok(dates
            .iter()
            .filter(|date| date.space_id == space_id)
            .map(|date| date.starts_at_unix)
            .find(|starts_at| *starts_at > now_unix))
    }

    fn nights_hosted(&self, account_id: &str) -> Result<u32, StoreError> {
        self.store.hosted_nights(account_id)
    }
}
