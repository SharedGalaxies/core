//! Who may create Shared Spaces, and the Spaces that they made.

use std::collections::BTreeMap;

use rusqlite::{named_params, params, OptionalExtension, Row, Transaction};
use sg_modules::SpaceRequirements;
use sg_platform_api::hosting::{
    Catalogue, HostingState, InvitedCreator, Lifecycle, LogEntry, NodeSync, SpaceAccess,
    SpaceBuild, WantedSpace, MAX_REASON_CHARS,
};
use sg_platform_api::StoreError;

use super::passports::from_json;
use super::spaces::keep_required;
use super::SqliteStore;
use crate::hosting::{MadeSpace, Started};
use crate::text::to_line;

/// How many Spaces one creator can have.
pub const MAX_SPACES: u32 = 10;
/// How many of the latest entries of a Space's log are kept, apart from the operator's.
const MAX_LOG: u32 = 50;

/// What a creator saves about a Space, after the node's catalogue has been asked about it.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedSpace {
    pub space_id: String,
    pub account_id: String,
    pub name: String,
    pub blurb: String,
    pub build: SpaceBuild,
    /// Those of the scene in `build`.
    pub scene_id: String,
    pub max_visitors: u32,
    pub access: SpaceAccess,
    pub listed: bool,
}

/// What it takes to start a Space.
#[derive(Clone, Debug, PartialEq)]
pub struct Start {
    pub with: Started,
    /// What the build requires of visitors.
    pub requirements: SpaceRequirements,
    /// How many Spaces its node can keep awake.
    pub max_awake: u32,
}

impl Start {
    /// What `build` is on a node with this catalogue, or why it cannot run there.
    pub fn new(catalogue: &Catalogue, build: &SpaceBuild) -> Result<Self, String> {
        let requirements = catalogue.resolve(build)?.requirements;
        let scene = catalogue
            .scene(&build.scene)
            .expect("the build was checked");
        Ok(Self {
            with: Started {
                build: build.clone(),
                scene_id: scene.scene_id.clone(),
                max_visitors: scene.max_visitors,
            },
            requirements,
            max_awake: catalogue.max_spaces,
        })
    }
}

/// Why nothing was done to a Space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceRefusal {
    /// There is none, or it is someone else's.
    NotFound,
    /// The operator has not invited the account to create Spaces, or not any more.
    NotInvited,
    /// The account has [`MAX_SPACES`].
    TooMany,
    /// It can be opened only to a guild that the creator listed.
    NotYourCommunity,
    TakenDown,
    /// Its node keeps as many Spaces awake as it can.
    HostingFull,
    /// It is not open, so nothing can wake it.
    NotOpen,
    /// Its creator saved something else than what it was about to start with.
    Changed,
}

type Outcome<T = ()> = Result<T, SpaceRefusal>;

pub trait CreatorStore: Send + Sync {
    /// Lets the account with this handle create Spaces, or not any more, which stops those it has.
    /// Returns whether there is such an account.
    fn set_creator(&self, handle: &str, invited: bool, now: u64) -> Result<bool, StoreError>;

    fn is_creator(&self, account_id: &str) -> Result<bool, StoreError>;

    fn creators(&self) -> Result<Vec<InvitedCreator>, StoreError>;

    /// Every Space that a creator made, oldest first.
    fn made_spaces(&self) -> Result<Vec<MadeSpace>, StoreError>;

    fn made_space(&self, space_id: &str) -> Result<Option<MadeSpace>, StoreError>;

    /// How many Spaces of each node are awake, by its ID. A node with none may be missing.
    fn awake_spaces(&self) -> Result<BTreeMap<String, u32>, StoreError>;

    /// Latest first.
    fn space_log(&self, space_id: &str) -> Result<Vec<LogEntry>, StoreError>;

    /// Adds a Space on `node_id`, and starts it if `start` is given. If it cannot start, it is not
    /// added either.
    fn create_space(
        &self,
        space: &SavedSpace,
        node_id: &str,
        start: Option<&Start>,
        now: u64,
    ) -> Result<Outcome, StoreError>;

    /// Changes a Space, and starts it again if `start` is given. If it cannot start, nothing changes.
    fn edit_space(
        &self,
        space: &SavedSpace,
        start: Option<&Start>,
        now: u64,
    ) -> Result<Outcome, StoreError>;

    /// Starts a Space, again if it is open already. `start` has to be with the build that is saved.
    fn start_space(
        &self,
        space_id: &str,
        account_id: &str,
        start: &Start,
        now: u64,
    ) -> Result<Outcome, StoreError>;

    fn stop_space(&self, space_id: &str, account_id: &str, now: u64)
        -> Result<Outcome, StoreError>;

    /// Removes a Space, unless the operator took it down.
    fn delete_space(&self, space_id: &str, account_id: &str) -> Result<Outcome, StoreError>;

    /// Closes a Space with a reason until it is given back with `None`. It is stopped then. Returns
    /// whether there is such a Space.
    fn take_down(&self, space_id: &str, reason: Option<&str>, now: u64)
        -> Result<bool, StoreError>;

    /// Has the node run an open Space that sleeps. `max_awake` is as in [`Start`].
    fn wake_space(&self, space_id: &str, max_awake: u32) -> Result<Outcome, StoreError>;

    /// Takes in what a node says about its Spaces, and returns those that it should run. One that has
    /// been empty for as long as `catalogue` says goes to sleep, unless someone is `expected` there.
    ///
    /// `catalogue` is the one of this start of the node, if it is known. What the node's open Spaces
    /// require is brought in line with it first, since that is what the node will enforce.
    fn settle_spaces(
        &self,
        sync: &NodeSync,
        catalogue: Option<&Catalogue>,
        expected: &dyn Fn(&str) -> bool,
        now: u64,
    ) -> Result<Vec<WantedSpace>, StoreError>;
}

impl CreatorStore for SqliteStore {
    fn set_creator(&self, handle: &str, invited: bool, now: u64) -> Result<bool, StoreError> {
        self.write(|db| {
            let account: Option<String> = db
                .query_row(
                    "SELECT account_id FROM accounts WHERE handle = ?1",
                    [handle],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(account_id) = account else {
                return Ok(false);
            };
            if invited {
                db.execute(
                    "INSERT OR IGNORE INTO creators (account_id, invited_at) VALUES (?1, ?2)",
                    params![account_id, now],
                )?;
                return Ok(true);
            }
            db.execute("DELETE FROM creators WHERE account_id = ?1", [&account_id])?;
            let open: Vec<String> = db
                .prepare(
                    "SELECT space_id FROM creator_spaces WHERE account_id = ?1
                     AND state IN ('starting', 'running', 'idle_sleeping')",
                )?
                .query_map([&account_id], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            for space_id in open {
                let note = "The invitation to create Shared Spaces ended.";
                stop(db, &space_id, Some(note))?;
                log(db, &space_id, now, "operator", "stopped", note)?;
            }
            Ok(true)
        })
    }

    fn is_creator(&self, account_id: &str) -> Result<bool, StoreError> {
        self.read(|db| is_creator(db, account_id))
    }

    fn creators(&self) -> Result<Vec<InvitedCreator>, StoreError> {
        self.read(|db| {
            db.prepare(
                "SELECT handle, invited_at,
                     (SELECT count(*) FROM creator_spaces s WHERE s.account_id = c.account_id)
                 FROM creators c JOIN accounts USING (account_id) ORDER BY handle",
            )?
            .query_map([], |row| {
                Ok(InvitedCreator {
                    handle: row.get(0)?,
                    invited_at_unix: row.get(1)?,
                    spaces: row.get(2)?,
                })
            })?
            .collect()
        })
    }

    fn made_spaces(&self) -> Result<Vec<MadeSpace>, StoreError> {
        self.read(|db| {
            db.prepare_cached(&format!("{MADE_SPACES} ORDER BY seq"))?
                .query_map([], made_space)?
                .collect()
        })
    }

    fn made_space(&self, space_id: &str) -> Result<Option<MadeSpace>, StoreError> {
        self.read(|db| one(db, space_id))
    }

    fn awake_spaces(&self) -> Result<BTreeMap<String, u32>, StoreError> {
        self.read(|db| {
            db.prepare_cached(
                "SELECT node_id, count(*) FROM creator_spaces
                 WHERE state IN ('starting', 'running') GROUP BY node_id",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
        })
    }

    fn space_log(&self, space_id: &str) -> Result<Vec<LogEntry>, StoreError> {
        self.read(|db| {
            db.prepare_cached(
                "SELECT at, actor, what, note FROM creator_space_log
                 WHERE space_id = ?1 ORDER BY seq DESC",
            )?
            .query_map([space_id], |row| {
                Ok(LogEntry {
                    at_unix: row.get(0)?,
                    by: row.get(1)?,
                    what: row.get(2)?,
                    note: row.get(3)?,
                })
            })?
            .collect()
        })
    }

    fn create_space(
        &self,
        space: &SavedSpace,
        node_id: &str,
        start: Option<&Start>,
        now: u64,
    ) -> Result<Outcome, StoreError> {
        self.write_or_refuse(|db| {
            if !is_creator(db, &space.account_id)? {
                return Ok(Err(SpaceRefusal::NotInvited));
            }
            let owned: u32 = db.query_row(
                "SELECT count(*) FROM creator_spaces WHERE account_id = ?1",
                [&space.account_id],
                |row| row.get(0),
            )?;
            if owned >= MAX_SPACES {
                return Ok(Err(SpaceRefusal::TooMany));
            }
            db.execute(
                "INSERT INTO creator_spaces (space_id, account_id, node_id, name, blurb, build,
                     scene_id, max_visitors, access, listed)
                 VALUES (?1, ?2, ?3, '', '', '', '', 0, 'public', 0)",
                [&space.space_id, &space.account_id, node_id],
            )?;
            log(db, &space.space_id, now, "creator", "created", "")?;
            save(db, space, start, now)
        })
    }

    fn edit_space(
        &self,
        space: &SavedSpace,
        start: Option<&Start>,
        now: u64,
    ) -> Result<Outcome, StoreError> {
        self.write_or_refuse(|db| {
            if let Err(refusal) = may_run(db, &space.space_id, &space.account_id)? {
                return Ok(Err(refusal));
            }
            log(db, &space.space_id, now, "creator", "changed", "")?;
            save(db, space, start, now)
        })
    }

    fn start_space(
        &self,
        space_id: &str,
        account_id: &str,
        begin: &Start,
        now: u64,
    ) -> Result<Outcome, StoreError> {
        self.write_or_refuse(|db| match may_run(db, space_id, account_id)? {
            Ok(space) if space.build != begin.with.build => Ok(Err(SpaceRefusal::Changed)),
            Ok(_) => start(db, space_id, begin, now),
            Err(refusal) => Ok(Err(refusal)),
        })
    }

    fn stop_space(
        &self,
        space_id: &str,
        account_id: &str,
        now: u64,
    ) -> Result<Outcome, StoreError> {
        self.write_or_refuse(|db| {
            let Some(space) = owned(db, space_id, account_id)? else {
                return Ok(Err(SpaceRefusal::NotFound));
            };
            if space.state == Lifecycle::TakenDown {
                return Ok(Err(SpaceRefusal::TakenDown));
            }
            if space.state.is_open() {
                stop(db, space_id, None)?;
                log(db, space_id, now, "creator", "stopped", "")?;
            }
            Ok(Ok(()))
        })
    }

    fn delete_space(&self, space_id: &str, account_id: &str) -> Result<Outcome, StoreError> {
        self.write_or_refuse(|db| {
            let Some(space) = owned(db, space_id, account_id)? else {
                return Ok(Err(SpaceRefusal::NotFound));
            };
            if space.state == Lifecycle::TakenDown {
                return Ok(Err(SpaceRefusal::TakenDown));
            }
            db.execute("DELETE FROM creator_spaces WHERE space_id = ?1", [space_id])?;
            Ok(Ok(()))
        })
    }

    fn take_down(
        &self,
        space_id: &str,
        reason: Option<&str>,
        now: u64,
    ) -> Result<bool, StoreError> {
        self.write(|db| {
            let Some(space) = one(db, space_id)? else {
                return Ok(false);
            };
            if reason.is_none() && space.state != Lifecycle::TakenDown {
                return Ok(true);
            }
            let state = if reason.is_some() {
                "taken_down"
            } else {
                "stopped"
            };
            db.execute(
                "UPDATE creator_spaces SET state = ?2, takedown_reason = ?3, problem = NULL
                 WHERE space_id = ?1",
                params![space_id, state, reason],
            )?;
            let what = if reason.is_some() {
                "taken_down"
            } else {
                "restored"
            };
            let note = reason.unwrap_or_default();
            log(db, space_id, now, "operator", what, note)?;
            Ok(true)
        })
    }

    fn wake_space(&self, space_id: &str, max_awake: u32) -> Result<Outcome, StoreError> {
        self.write_or_refuse(|db| {
            let space = one(db, space_id)?;
            let Some(space) = space.filter(|space| space.state.is_open()) else {
                return Ok(Err(SpaceRefusal::NotOpen));
            };
            if space.state != Lifecycle::IdleSleeping {
                return Ok(Ok(()));
            }
            if !has_room(db, &space, max_awake)? {
                return Ok(Err(SpaceRefusal::HostingFull));
            }
            db.execute(
                "UPDATE creator_spaces SET state = 'starting' WHERE space_id = ?1",
                [space_id],
            )?;
            Ok(Ok(()))
        })
    }

    fn settle_spaces(
        &self,
        sync: &NodeSync,
        catalogue: Option<&Catalogue>,
        expected: &dyn Fn(&str) -> bool,
        now: u64,
    ) -> Result<Vec<WantedSpace>, StoreError> {
        // Without a catalogue, nobody knows when a Space of the node may sleep.
        let sleep_after_secs = catalogue.map_or(u64::MAX, |c| c.sleep_after_secs);
        // Those that sleep have to be looked at only when the node offers something new.
        let with_sleepers = sync.catalogue.is_some();
        self.write(|db| {
            let mut wanted = Vec::new();
            let open: Vec<MadeSpace> = db
                .prepare_cached(&format!(
                    "{MADE_SPACES} WHERE node_id = ?1 AND (state IN ('starting', 'running')
                         OR ?2 AND state = 'idle_sleeping')
                     ORDER BY seq"
                ))?
                .query_map(params![sync.node_id, with_sleepers], made_space)?
                .collect::<Result<_, _>>()?;
            for space in open {
                let space_id = &space.space_id;
                // An open Space has a build that it started with.
                let Some(started) = &space.started else {
                    continue;
                };
                // If the node does not have what it takes any more, it says so when it is to run it.
                let begin = catalogue.map(|catalogue| Start::new(catalogue, &started.build));
                if let Some(Ok(begin)) = begin {
                    keep_required(db, space_id, &begin.requirements)?;
                    if begin.with != *started {
                        keep_started(db, space_id, &begin.with)?;
                    }
                }
                if !space.state.is_awake() {
                    continue;
                }
                let report = sync.spaces.iter().find(|report| {
                    report.space_id == *space_id && report.revision == space.revision
                });
                match report.map(|report| &report.state) {
                    Some(HostingState::Failed { reason }) => {
                        let reason = to_line(reason, MAX_REASON_CHARS);
                        stop(db, space_id, Some(&reason))?;
                        log(db, space_id, now, "node", "failed", &reason)?;
                        continue;
                    }
                    Some(HostingState::Running { idle_secs })
                        if *idle_secs >= sleep_after_secs && !expected(space_id) =>
                    {
                        set_state(db, space_id, "idle_sleeping")?;
                        continue;
                    }
                    Some(HostingState::Running { .. }) if space.state == Lifecycle::Starting => {
                        set_state(db, space_id, "running")?;
                    }
                    _ => {}
                }
                wanted.push(WantedSpace {
                    space_id: space_id.clone(),
                    revision: space.revision,
                    build: started.build.clone(),
                });
            }
            Ok(wanted)
        })
    }
}

impl SqliteStore {
    /// As [`Self::write`], but a refusal writes nothing either.
    fn write_or_refuse(
        &self,
        work: impl FnOnce(&Transaction) -> rusqlite::Result<Outcome>,
    ) -> Result<Outcome, StoreError> {
        self.write(|db| {
            db.execute_batch("SAVEPOINT refusable")?;
            let outcome = work(db)?;
            if outcome.is_err() {
                db.execute_batch("ROLLBACK TO refusable")?;
            }
            db.execute_batch("RELEASE refusable")?;
            Ok(outcome)
        })
    }
}

const MADE_SPACES: &str =
    "SELECT creator_spaces.*, handle FROM creator_spaces JOIN accounts USING (account_id)";

fn made_space(row: &Row) -> rusqlite::Result<MadeSpace> {
    let access: String = row.get("access")?;
    let slug: Option<String> = row.get("community_slug")?;
    let started: Option<String> = row.get("started_scene_id")?;
    let state: String = row.get("state")?;
    Ok(MadeSpace {
        space_id: row.get("space_id")?,
        account_id: row.get("account_id")?,
        owner: row.get("handle")?,
        node_id: row.get("node_id")?,
        name: row.get("name")?,
        blurb: row.get("blurb")?,
        build: from_json(row, "build")?,
        scene_id: row.get("scene_id")?,
        max_visitors: row.get("max_visitors")?,
        access: match (access.as_str(), slug) {
            (_, Some(slug)) => SpaceAccess::Community { slug },
            ("link", None) => SpaceAccess::Link,
            _ => SpaceAccess::Public,
        },
        listed: row.get("listed")?,
        state: match state.as_str() {
            "draft" => Lifecycle::Draft,
            "starting" => Lifecycle::Starting,
            "running" => Lifecycle::Running,
            "idle_sleeping" => Lifecycle::IdleSleeping,
            "taken_down" => Lifecycle::TakenDown,
            _ => Lifecycle::Stopped,
        },
        revision: row.get("revision")?,
        started: started
            .map(|scene_id| {
                Ok::<_, rusqlite::Error>(Started {
                    build: from_json(row, "started_build")?,
                    scene_id,
                    max_visitors: row.get("started_max_visitors")?,
                })
            })
            .transpose()?,
        started_at_unix: row.get("started_at")?,
        problem: row.get("problem")?,
        takedown_reason: row.get("takedown_reason")?,
    })
}

fn one(db: &Transaction, space_id: &str) -> rusqlite::Result<Option<MadeSpace>> {
    db.prepare_cached(&format!("{MADE_SPACES} WHERE space_id = ?1"))?
        .query_row([space_id], made_space)
        .optional()
}

fn owned(
    db: &Transaction,
    space_id: &str,
    account_id: &str,
) -> rusqlite::Result<Option<MadeSpace>> {
    let space = one(db, space_id)?;
    Ok(space.filter(|space| space.account_id == account_id))
}

fn is_creator(db: &Transaction, account_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM creators WHERE account_id = ?1)",
        [account_id],
        |row| row.get(0),
    )
}

/// The Space, if this account may change it and run it.
fn may_run(
    db: &Transaction,
    space_id: &str,
    account_id: &str,
) -> rusqlite::Result<Outcome<MadeSpace>> {
    let Some(space) = owned(db, space_id, account_id)? else {
        return Ok(Err(SpaceRefusal::NotFound));
    };
    if space.state == Lifecycle::TakenDown {
        return Ok(Err(SpaceRefusal::TakenDown));
    }
    if !is_creator(db, account_id)? {
        return Ok(Err(SpaceRefusal::NotInvited));
    }
    Ok(Ok(space))
}

fn save(
    db: &Transaction,
    space: &SavedSpace,
    begin: Option<&Start>,
    now: u64,
) -> rusqlite::Result<Outcome> {
    let (access, slug) = match &space.access {
        SpaceAccess::Public => ("public", None),
        SpaceAccess::Link => ("link", None),
        SpaceAccess::Community { slug } => ("community", Some(slug)),
    };
    if let Some(slug) = slug {
        let is_own: bool = db.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM listings
                 WHERE slug = ?1 AND owner_account_id = ?2 AND kind = 'guild'
             )",
            [slug, &space.account_id],
            |row| row.get(0),
        )?;
        if !is_own {
            return Ok(Err(SpaceRefusal::NotYourCommunity));
        }
    }
    db.execute(
        "UPDATE creator_spaces SET name = :name, blurb = :blurb, build = :build,
             scene_id = :scene_id, max_visitors = :max_visitors, access = :access,
             community_slug = :slug, listed = :listed
         WHERE space_id = :space_id",
        named_params! {
            ":space_id": space.space_id,
            ":name": space.name,
            ":blurb": space.blurb,
            ":build": build_json(&space.build),
            ":scene_id": space.scene_id,
            ":max_visitors": space.max_visitors,
            ":access": access,
            ":slug": slug,
            ":listed": space.listed && space.access != SpaceAccess::Link,
        },
    )?;
    match begin {
        Some(begin) => start(db, &space.space_id, begin, now),
        None => Ok(Ok(())),
    }
}

fn start(db: &Transaction, space_id: &str, begin: &Start, now: u64) -> rusqlite::Result<Outcome> {
    let Some(space) = one(db, space_id)? else {
        return Ok(Err(SpaceRefusal::NotFound));
    };
    if !has_room(db, &space, begin.max_awake)? {
        return Ok(Err(SpaceRefusal::HostingFull));
    }
    db.execute(
        "UPDATE creator_spaces SET state = 'starting', revision = revision + 1,
             started_build = ?2, started_scene_id = ?3, started_max_visitors = ?4,
             started_at = ?5, problem = NULL
         WHERE space_id = ?1",
        params![
            space_id,
            build_json(&begin.with.build),
            begin.with.scene_id,
            begin.with.max_visitors,
            now
        ],
    )?;
    keep_required(db, space_id, &begin.requirements)?;
    log(db, space_id, now, "creator", "started", "")?;
    Ok(Ok(()))
}

/// Notes what the scene of a Space's start is on its node now.
fn keep_started(db: &Transaction, space_id: &str, started: &Started) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE creator_spaces SET started_scene_id = ?2, started_max_visitors = ?3
         WHERE space_id = ?1",
        params![space_id, started.scene_id, started.max_visitors],
    )?;
    Ok(())
}

/// Whether the node of `space` can run it besides the others that are awake.
fn has_room(db: &Transaction, space: &MadeSpace, max_awake: u32) -> rusqlite::Result<bool> {
    let others: u32 = db.query_row(
        "SELECT count(*) FROM creator_spaces
         WHERE node_id = ?1 AND space_id <> ?2 AND state IN ('starting', 'running')",
        [&space.node_id, &space.space_id],
        |row| row.get(0),
    )?;
    Ok(others < max_awake)
}

fn stop(db: &Transaction, space_id: &str, problem: Option<&str>) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE creator_spaces SET state = 'stopped', problem = ?2 WHERE space_id = ?1",
        params![space_id, problem],
    )?;
    Ok(())
}

fn set_state(db: &Transaction, space_id: &str, state: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE creator_spaces SET state = ?2 WHERE space_id = ?1",
        [space_id, state],
    )?;
    Ok(())
}

fn log(
    db: &Transaction,
    space_id: &str,
    now: u64,
    actor: &str,
    what: &str,
    note: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO creator_space_log (space_id, at, actor, what, note)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![space_id, now, actor, what, note],
    )?;
    db.execute(
        "DELETE FROM creator_space_log WHERE space_id = ?1 AND actor <> 'operator' AND seq NOT IN (
             SELECT seq FROM creator_space_log WHERE space_id = ?1 AND actor <> 'operator'
             ORDER BY seq DESC LIMIT ?2
         )",
        params![space_id, MAX_LOG],
    )?;
    Ok(())
}

fn build_json(build: &SpaceBuild) -> String {
    serde_json::to_string(build).expect("a build came as JSON")
}
