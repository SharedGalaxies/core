//! What galaxies support and allow, what Shared Spaces require, dates and hosted nights.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::types::Type;
use rusqlite::{named_params, params, OptionalExtension, Row, Transaction};
use serde::de::DeserializeOwned;
use serde_json::Value;
use sg_modules::{GalaxySupport, SpaceRequirements};
use sg_platform_api::{DefaultPolicy, GalaxyPolicy, NodeHeartbeat, Rule, StoreError};

use super::SqliteStore;
use crate::live::{DateRefusal, NewDate, SpaceDate};

/// How many dates one Shared Space may have ahead of it.
pub const MAX_DATES: u32 = 12;
/// Starts of a node that are remembered as over.
const MAX_ENDED_BOOTS: u32 = 256;

/// Which of its two choices a galaxy's rule is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Whether its players may enter.
    Entry,
    /// Whether its terminals show the Space.
    Terminal,
}

impl Choice {
    fn word(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Terminal => "terminal",
        }
    }
}

/// Everything a galaxy chose, as it was at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PolicySnapshot {
    /// As [`SpaceStore::support`].
    pub support: Option<GalaxySupport>,
    /// As [`SpaceStore::policy`].
    pub policy: Option<GalaxyPolicy>,
    /// As [`SpaceStore::rules`].
    pub entry_rules: BTreeMap<String, Rule>,
    pub terminal_rules: BTreeMap<String, Rule>,
}

pub trait SpaceStore: Send + Sync {
    /// Support, policy and rules from one transaction. Whoever decides by more than one of them
    /// needs this: read one after another, they can be from before and after a change, and allow
    /// what the galaxy never allowed.
    fn policy_snapshot(&self, galaxy_id: &str) -> Result<PolicySnapshot, StoreError>;

    /// What the galaxy's adapter last said it supports.
    fn support(&self, galaxy_id: &str) -> Result<Option<GalaxySupport>, StoreError>;

    fn set_support(&self, galaxy_id: &str, support: &GalaxySupport) -> Result<(), StoreError>;

    /// What the galaxy last chose to do with Shared Spaces that it has no rule for.
    fn policy(&self, galaxy_id: &str) -> Result<Option<GalaxyPolicy>, StoreError>;

    fn set_policy(&self, galaxy_id: &str, policy: GalaxyPolicy) -> Result<(), StoreError>;

    /// The galaxy's rules for single Shared Spaces, by their IDs.
    fn rules(&self, galaxy_id: &str, choice: Choice) -> Result<BTreeMap<String, Rule>, StoreError>;

    /// Without a rule, the galaxy's policy decides.
    fn set_rule(
        &self,
        galaxy_id: &str,
        choice: Choice,
        space_id: &str,
        rule: Option<Rule>,
    ) -> Result<(), StoreError>;

    /// What each Shared Space required when it last ran, as JSON, by its ID.
    fn requirements(&self) -> Result<BTreeMap<String, String>, StoreError>;

    fn keep_requirements(&self, spaces: &[(&str, &SpaceRequirements)]) -> Result<(), StoreError>;

    /// Public dates that have not ended, earliest first.
    fn dates(&self, now: u64) -> Result<Vec<SpaceDate>, StoreError>;

    /// When the dates that are on without a gap at `now` began, if one is on.
    fn dates_since(&self, space_id: &str, now: u64) -> Result<Option<u64>, StoreError>;

    /// Settles who the `schedulers` of the configuration are after an upgrade from a version that
    /// kept no track of deleted accounts. Any handle may have changed hands before then, so whoever
    /// has it is no scheduler until [`bind_scheduler`](Self::bind_scheduler). Returns the handles
    /// that wait for that.
    fn reconcile_schedulers(&self, schedulers: &BTreeSet<&str>) -> Result<Vec<String>, StoreError>;

    /// Makes the account that has `handle` now its scheduler, if the handle waits for one after an
    /// upgrade. Returns whether the account is the scheduler.
    fn bind_scheduler(&self, handle: &str) -> Result<bool, StoreError>;

    /// Whether the account is the one that its handle is bound to as a scheduler. Which Spaces that
    /// is for, the configuration says.
    fn is_scheduler(&self, account_id: &str) -> Result<bool, StoreError>;

    /// Adds a date unless it overlaps another one or the Space has enough of them. An account that
    /// took over the handle of a deleted one is no scheduler, whatever the configuration says.
    fn add_date(&self, new: &NewDate, now: u64) -> Result<Result<(), DateRefusal>, StoreError>;

    /// Cancels a date that this account added and that has not ended. One that has already begun
    /// ends now instead of disappearing, so its elapsed time stays recorded (and counted if it was
    /// already a hosted night) and cannot be claimed retroactively. Returns whether there was such
    /// a date.
    fn cancel_date(
        &self,
        space_id: &str,
        event_id: &str,
        account_id: &str,
        now: u64,
    ) -> Result<bool, StoreError>;

    /// Counts the public date that the Space has at `at` as a hosted night if `is_present` says so of
    /// the galaxy and ID of a public character of whoever set it. Nothing can cancel or replace the
    /// date between the question and the count. Returns whether a night was counted, which each date
    /// is once.
    fn count_hosted_night(
        &self,
        space_id: &str,
        at: u64,
        is_present: &dyn Fn(&str, &str) -> bool,
    ) -> Result<bool, StoreError>;

    fn hosted_nights(&self, account_id: &str) -> Result<u32, StoreError>;

    /// Remembers a heartbeat as the last one of its node, unless it repeats or precedes one that was
    /// taken before, by this process or an earlier one. Returns whether it was taken.
    fn take_heartbeat(&self, heartbeat: &NodeHeartbeat) -> Result<bool, StoreError>;
}

/// Writes only if something is new.
pub(super) fn keep_required(
    db: &Transaction,
    space_id: &str,
    required: &SpaceRequirements,
) -> rusqlite::Result<()> {
    let json = serde_json::to_string(required).expect("requirements are strings");
    db.prepare_cached(
        "INSERT INTO space_requirements (space_id, requirements) VALUES (?1, ?2)
         ON CONFLICT (space_id) DO UPDATE SET requirements = excluded.requirements
         WHERE requirements <> excluded.requirements",
    )?
    .execute([space_id, &json])?;
    Ok(())
}

impl SpaceStore for SqliteStore {
    fn policy_snapshot(&self, galaxy_id: &str) -> Result<PolicySnapshot, StoreError> {
        self.read(|db| {
            Ok(PolicySnapshot {
                support: support(db, galaxy_id)?,
                policy: policy(db, galaxy_id)?,
                entry_rules: rules(db, galaxy_id, Choice::Entry)?,
                terminal_rules: rules(db, galaxy_id, Choice::Terminal)?,
            })
        })
    }

    fn support(&self, galaxy_id: &str) -> Result<Option<GalaxySupport>, StoreError> {
        self.read(|db| support(db, galaxy_id))
    }

    fn set_support(&self, galaxy_id: &str, support: &GalaxySupport) -> Result<(), StoreError> {
        let json = serde_json::to_string(support).expect("IDs are strings");
        self.write(|db| {
            db.execute(
                "INSERT INTO galaxy_support (galaxy_id, support) VALUES (?1, ?2)
                 ON CONFLICT (galaxy_id) DO UPDATE SET support = excluded.support",
                params![galaxy_id, json],
            )?;
            Ok(())
        })
    }

    fn policy(&self, galaxy_id: &str) -> Result<Option<GalaxyPolicy>, StoreError> {
        self.read(|db| policy(db, galaxy_id))
    }

    fn set_policy(&self, galaxy_id: &str, policy: GalaxyPolicy) -> Result<(), StoreError> {
        let word = |default| match default {
            DefaultPolicy::DefaultAllow => "default_allow",
            DefaultPolicy::DefaultDeny => "default_deny",
        };
        self.write(|db| {
            db.execute(
                "INSERT OR REPLACE INTO galaxy_policies (galaxy_id, entry, terminal)
                 VALUES (?1, ?2, ?3)",
                [galaxy_id, word(policy.entry), word(policy.terminal)],
            )?;
            Ok(())
        })
    }

    fn rules(&self, galaxy_id: &str, choice: Choice) -> Result<BTreeMap<String, Rule>, StoreError> {
        self.read(|db| rules(db, galaxy_id, choice))
    }

    fn set_rule(
        &self,
        galaxy_id: &str,
        choice: Choice,
        space_id: &str,
        rule: Option<Rule>,
    ) -> Result<(), StoreError> {
        let rule = rule.map(|rule| match rule {
            Rule::Allow => "allow",
            Rule::Block => "block",
        });
        self.write(|db| {
            match rule {
                Some(rule) => db.execute(
                    "INSERT OR REPLACE INTO space_rules (galaxy_id, choice, space_id, rule)
                     VALUES (?1, ?2, ?3, ?4)",
                    [galaxy_id, choice.word(), space_id, rule],
                )?,
                None => db.execute(
                    "DELETE FROM space_rules
                     WHERE galaxy_id = ?1 AND choice = ?2 AND space_id = ?3",
                    [galaxy_id, choice.word(), space_id],
                )?,
            };
            Ok(())
        })
    }

    fn requirements(&self) -> Result<BTreeMap<String, String>, StoreError> {
        self.read(|db| {
            db.prepare_cached("SELECT space_id, requirements FROM space_requirements")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
    }

    fn keep_requirements(&self, spaces: &[(&str, &SpaceRequirements)]) -> Result<(), StoreError> {
        self.write(|db| {
            for (space_id, required) in spaces {
                keep_required(db, space_id, required)?;
            }
            Ok(())
        })
    }

    fn dates(&self, now: u64) -> Result<Vec<SpaceDate>, StoreError> {
        self.read(|db| {
            db.prepare_cached(
                "SELECT event_id, space_id, starts_at, ends_at FROM public_space_events
                 WHERE ends_at > ?1 ORDER BY starts_at, event_id",
            )?
            .query_map([now], date)?
            .collect()
        })
    }

    fn dates_since(&self, space_id: &str, now: u64) -> Result<Option<u64>, StoreError> {
        self.read(|db| {
            db.prepare_cached(
                "WITH RECURSIVE run (starts_at) AS (
                     SELECT starts_at FROM public_space_events
                     WHERE space_id = ?1 AND starts_at <= ?2 AND ends_at > ?2
                     UNION
                     SELECT e.starts_at FROM run JOIN public_space_events e
                         ON e.space_id = ?1 AND e.ends_at >= run.starts_at
                             AND e.starts_at < run.starts_at
                 )
                 SELECT min(starts_at) FROM run",
            )?
            .query_row(params![space_id, now], |row| row.get(0))
        })
    }

    fn reconcile_schedulers(&self, schedulers: &BTreeSet<&str>) -> Result<Vec<String>, StoreError> {
        let schedulers = serde_json::json!(schedulers).to_string();
        self.write(|db| {
            db.execute(
                "INSERT OR IGNORE INTO scheduler_bindings (handle, account_id)
                 SELECT value, '' FROM json_each(?1)
                 WHERE EXISTS (SELECT 1 FROM unreconciled_names)",
                [&schedulers],
            )?;
            db.execute("DELETE FROM unreconciled_names", [])?;
            db.prepare(
                "SELECT handle FROM scheduler_bindings
                 WHERE account_id = '' AND handle IN (SELECT value FROM json_each(?1))
                 ORDER BY handle",
            )?
            .query_map([&schedulers], |row| row.get(0))?
            .collect()
        })
    }

    fn bind_scheduler(&self, handle: &str) -> Result<bool, StoreError> {
        self.write(|db| {
            db.execute(
                "UPDATE scheduler_bindings SET account_id = accounts.account_id
                 FROM accounts
                 WHERE accounts.handle = ?1 AND scheduler_bindings.handle = ?1
                   AND scheduler_bindings.account_id = ''",
                [handle],
            )?;
            db.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM accounts JOIN scheduler_bindings USING (handle, account_id)
                     WHERE handle = ?1
                 )",
                [handle],
                |row| row.get(0),
            )
        })
    }

    fn is_scheduler(&self, account_id: &str) -> Result<bool, StoreError> {
        self.read(|db| is_scheduler(db, account_id))
    }

    fn add_date(&self, new: &NewDate, now: u64) -> Result<Result<(), DateRefusal>, StoreError> {
        self.write(|db| {
            if !is_scheduler(db, &new.account_id)? {
                return Ok(Err(DateRefusal::NotAScheduler));
            }
            // A date the operator hid still takes its place, or showing it again could overlap,
            // and an ended date keeps its interval so a late-starting date cannot claim time that
            // already belonged to it.
            let floor = now.min(new.starts_at_unix);
            let (dates, overlapping): (u32, u32) = db.query_row(
                "SELECT count(*) FILTER (WHERE ends_at > :now),
                        count(*) FILTER (WHERE starts_at < :ends AND ends_at > :starts)
                 FROM space_events WHERE space_id = :space AND ends_at > :floor",
                named_params! {
                    ":space": new.space_id,
                    ":starts": new.starts_at_unix,
                    ":ends": new.ends_at_unix,
                    ":now": now,
                    ":floor": floor,
                },
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if overlapping > 0 {
                return Ok(Err(DateRefusal::Overlaps));
            }
            if dates >= MAX_DATES {
                return Ok(Err(DateRefusal::TooMany));
            }
            db.execute(
                "INSERT INTO space_events (event_id, space_id, account_id, starts_at, ends_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    new.event_id,
                    new.space_id,
                    new.account_id,
                    new.starts_at_unix,
                    new.ends_at_unix
                ],
            )?;
            Ok(Ok(()))
        })
    }

    fn cancel_date(
        &self,
        space_id: &str,
        event_id: &str,
        account_id: &str,
        now: u64,
    ) -> Result<bool, StoreError> {
        const THIS_DATE: &str =
            "WHERE space_id = ?1 AND event_id = ?2 AND account_id = ?3 AND ends_at > ?4";
        self.write(|db| {
            let which = params![space_id, event_id, account_id, now];
            let ended = db.execute(
                &format!(
                    "UPDATE space_events SET ends_at = ?4 {THIS_DATE} AND (hosted = 1 OR starts_at < ?4)"
                ),
                which,
            )?;
            let removed = db.execute(&format!("DELETE FROM space_events {THIS_DATE}"), which)?;
            Ok(ended + removed > 0)
        })
    }

    fn count_hosted_night(
        &self,
        space_id: &str,
        at: u64,
        is_present: &dyn Fn(&str, &str) -> bool,
    ) -> Result<bool, StoreError> {
        self.write(|db| {
            let date: Option<(String, String)> = db
                .prepare_cached(
                    "SELECT event_id, account_id FROM public_space_events
                     WHERE space_id = ?1 AND starts_at <= ?2 AND ends_at > ?2 AND hosted = 0",
                )?
                .query_row(params![space_id, at], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            let Some((event_id, account_id)) = date else {
                return Ok(false);
            };
            let characters: Vec<(String, String)> = db
                .prepare_cached(
                    "SELECT galaxy_id, canonical_character_id FROM public_shells
                     WHERE account_id = ?1",
                )?
                .query_map([&account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?;
            if !characters
                .iter()
                .any(|(galaxy_id, character_id)| is_present(galaxy_id, character_id))
            {
                return Ok(false);
            }
            let counted = db.execute(
                "UPDATE space_events SET hosted = 1
                 WHERE event_id = ?1 AND account_id = ?2 AND hosted = 0",
                [&event_id, &account_id],
            )?;
            Ok(counted == 1)
        })
    }

    fn hosted_nights(&self, account_id: &str) -> Result<u32, StoreError> {
        self.read(|db| hosted_nights(db, account_id))
    }

    fn take_heartbeat(&self, heartbeat: &NodeHeartbeat) -> Result<bool, StoreError> {
        let NodeHeartbeat {
            node_id, boot_id, ..
        } = heartbeat;
        self.write(|db| {
            let last: Option<(String, i64, u64)> = db
                .prepare_cached(
                    "SELECT boot_id, seq, sent_at FROM node_watermarks WHERE node_id = ?1",
                )?
                .query_row([node_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .optional()?;
            if let Some((last_boot, last_seq, last_sent_at)) = last {
                if last_boot == *boot_id {
                    // SQLite has no u64, so the column holds the same bits as an i64.
                    if heartbeat.seq <= last_seq as u64 {
                        return Ok(false);
                    }
                } else {
                    let ended: bool = db.query_row(
                        "SELECT EXISTS (
                             SELECT 1 FROM node_ended_boots WHERE node_id = ?1 AND boot_id = ?2
                         )",
                        [node_id, boot_id],
                        |row| row.get(0),
                    )?;
                    if ended || heartbeat.sent_at_unix <= last_sent_at {
                        return Ok(false);
                    }
                    db.execute(
                        "INSERT INTO node_ended_boots (node_id, boot_id) VALUES (?1, ?2)",
                        [node_id, &last_boot],
                    )?;
                    db.execute(
                        "DELETE FROM node_ended_boots WHERE node_id = ?1 AND seq NOT IN (
                             SELECT seq FROM node_ended_boots WHERE node_id = ?1
                             ORDER BY seq DESC LIMIT ?2
                         )",
                        params![node_id, MAX_ENDED_BOOTS],
                    )?;
                }
            }
            db.prepare_cached(
                "INSERT OR REPLACE INTO node_watermarks (node_id, boot_id, seq, sent_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![
                node_id,
                boot_id,
                heartbeat.seq as i64,
                heartbeat.sent_at_unix
            ])?;
            Ok(true)
        })
    }
}

pub(super) fn hosted_nights(db: &Transaction, account_id: &str) -> rusqlite::Result<u32> {
    db.query_row(
        "SELECT count(*) FROM public_space_events WHERE account_id = ?1 AND hosted = 1",
        [account_id],
        |row| row.get(0),
    )
}

fn support(db: &Transaction, galaxy_id: &str) -> rusqlite::Result<Option<GalaxySupport>> {
    db.prepare_cached("SELECT support FROM galaxy_support WHERE galaxy_id = ?1")?
        .query_row([galaxy_id], |row| {
            let json: String = row.get(0)?;
            serde_json::from_str(&json).map_err(|error| unreadable(0, error))
        })
        .optional()
}

fn policy(db: &Transaction, galaxy_id: &str) -> rusqlite::Result<Option<GalaxyPolicy>> {
    db.prepare_cached("SELECT entry, terminal FROM galaxy_policies WHERE galaxy_id = ?1")?
        .query_row([galaxy_id], |row| {
            Ok(GalaxyPolicy {
                entry: word(row, 0)?,
                terminal: word(row, 1)?,
            })
        })
        .optional()
}

fn rules(
    db: &Transaction,
    galaxy_id: &str,
    choice: Choice,
) -> rusqlite::Result<BTreeMap<String, Rule>> {
    db.prepare_cached(
        "SELECT space_id, rule FROM space_rules WHERE galaxy_id = ?1 AND choice = ?2",
    )?
    .query_map([galaxy_id, choice.word()], |row| {
        Ok((row.get(0)?, word(row, 1)?))
    })?
    .collect()
}

fn is_scheduler(db: &Transaction, account_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM accounts JOIN scheduler_bindings USING (handle, account_id)
             WHERE account_id = ?1
         )",
        [account_id],
        |row| row.get(0),
    )
}

/// Reads one word that a table keeps as the API writes it.
fn word<T: DeserializeOwned>(row: &Row, at: usize) -> rusqlite::Result<T> {
    let word: String = row.get(at)?;
    serde_json::from_value(Value::String(word)).map_err(|error| unreadable(at, error))
}

fn unreadable(at: usize, error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(at, Type::Text, error.into())
}

fn date(row: &Row) -> rusqlite::Result<SpaceDate> {
    Ok(SpaceDate {
        event_id: row.get(0)?,
        space_id: row.get(1)?,
        starts_at_unix: row.get(2)?,
        ends_at_unix: row.get(3)?,
    })
}
