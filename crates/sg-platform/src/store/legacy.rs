//! The parts of a migration that SQL cannot do.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Transaction};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use sg_modules::{AssetPackId, GalaxySupport, RequirementId, SpaceRequirements};
use sg_platform_api::hosting::SpaceBuild;

use super::{sql, StoreError};

/// What a galaxy's adapter sent before version 7, with the names of that time.
#[derive(Deserialize)]
struct Declaration {
    #[serde(default)]
    capabilities: BTreeSet<String>,
    #[serde(default)]
    local_content_modules: BTreeSet<String>,
}

/// Completes migration 7: every galaxy keeps the support it declared, under today's names.
///
/// A name that is no Capability is left out, as nothing could ever require it. So is an asset pack
/// whose old name has no valid one today, and a whole declaration that cannot be read. The configuration then counts until the adapter sends its
/// support again.
pub(super) fn carry_declarations(db: &Transaction) -> rusqlite::Result<()> {
    let declared: Vec<(String, String)> = db
        .prepare("SELECT galaxy_id, declaration FROM galaxy_declarations")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (galaxy_id, json) in declared {
        let declaration: Declaration = match serde_json::from_str(&json) {
            Ok(declaration) => declaration,
            Err(error) => {
                tracing::warn!(galaxy_id, %error, "dropped a declaration that cannot be read");
                continue;
            }
        };
        let current = |id: &String| match RequirementId::parse_legacy(id) {
            Ok(id) => Some(id),
            Err(_) => {
                tracing::warn!(
                    galaxy_id,
                    id,
                    "dropped a declared name that is no Capability"
                );
                None
            }
        };
        let current_pack = |id: &String| match AssetPackId::parse_legacy(id) {
            Ok(id) => Some(id),
            Err(_) => {
                tracing::warn!(
                    galaxy_id,
                    id,
                    "dropped a declared asset pack without a valid name"
                );
                None
            }
        };
        let packs = declaration.local_content_modules.iter();
        let support = GalaxySupport {
            supports: declaration
                .capabilities
                .iter()
                .filter_map(current)
                .collect(),
            asset_packs: packs.filter_map(current_pack).collect(),
        };
        let support = serde_json::to_string(&support).expect("IDs are strings");
        db.execute(
            "INSERT INTO galaxy_support (galaxy_id, support) VALUES (?1, ?2)",
            params![galaxy_id, support],
        )?;
    }
    db.execute_batch("DROP TABLE galaxy_declarations")
}

/// Migration 9: everything that is required, supported or picked goes by its name of ADR-0013. What
/// a creator picked before could not be read any more otherwise.
///
/// Fails if a record could not be read back under its new names, or if two of its names are the same
/// today, as one of the two would get lost. The caller then leaves the database as it was.
pub(super) fn rename_requirements(db: &Transaction) -> Result<(), StoreError> {
    // Nothing but names and what pins a pack.
    rewrite::<GalaxySupport>(db, "galaxy_support", "galaxy_id", "support", rename_all)?;
    rewrite::<SpaceRequirements>(
        db,
        "space_requirements",
        "space_id",
        "requirements",
        rename_all,
    )?;
    for column in ["build", "started_build"] {
        rewrite::<SpaceBuild>(db, "creator_spaces", "space_id", column, rename_picks)?;
    }
    Ok(())
}

/// Creators chose the texts among the options, so only the modules have names.
fn rename_picks(mut build: Value) -> Result<Value, String> {
    let picks = build.get_mut("modules").and_then(Value::as_array_mut);
    let ids = picks
        .into_iter()
        .flatten()
        .filter_map(|pick| pick.get_mut("id"));
    let mut renamed = Renamed::default();
    for id in ids {
        let old = id.take();
        *id = rename_all(old.clone())?;
        renamed.check(&old, id)?;
    }
    Ok(build)
}

/// Changes the JSON of a `column`, which has to be a `T` afterwards. The rows are named by their `key`.
fn rewrite<T: DeserializeOwned>(
    db: &Transaction,
    table: &str,
    key: &str,
    column: &str,
    change: impl Fn(Value) -> Result<Value, String>,
) -> Result<(), StoreError> {
    let query = format!("SELECT rowid, {key}, {column} FROM {table} WHERE {column} IS NOT NULL");
    let rows: Vec<(i64, String, String)> = db
        .prepare(&query)
        .and_then(|mut query| {
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect()
        })
        .map_err(sql)?;
    let update = format!("UPDATE {table} SET {column} = ?1 WHERE rowid = ?2");
    for (row, id, json) in rows {
        let changed = serde_json::from_str(&json)
            .map_err(|error| error.to_string())
            .and_then(&change)
            .and_then(|changed| {
                let read = T::deserialize(&changed);
                read.map(|_| changed).map_err(|error| error.to_string())
            })
            .map_err(|why| {
                StoreError(format!(
                    "the database cannot be brought up to date, and nothing in it was changed: in \
                     the table `{table}`, `{column}` of the row whose `{key}` is `{id}` cannot take \
                     the names of today: {why}. Correct or delete that row, and start again"
                ))
            })?;
        db.execute(&update, params![changed.to_string(), row])
            .map_err(sql)?;
    }
    Ok(())
}

/// Gives every text and key that is a name from before ADR-0013 its current one.
fn rename_all(value: Value) -> Result<Value, String> {
    let mut renamed = Renamed::default();
    Ok(match value {
        Value::String(text) => Value::String(current(text)?),
        Value::Array(items) => {
            let mut changed = Vec::with_capacity(items.len());
            for old in items {
                let new = rename_all(old.clone())?;
                // The entries of a list are names, or have one.
                renamed.check(old.get("id").unwrap_or(&old), new.get("id").unwrap_or(&new))?;
                changed.push(new);
            }
            Value::Array(changed)
        }
        Value::Object(fields) => {
            let mut changed = serde_json::Map::new();
            for (old, value) in fields {
                let new = current(old.clone())?;
                renamed.check(&Value::from(old), &Value::from(new.clone()))?;
                changed.insert(new, rename_all(value)?);
            }
            Value::Object(changed)
        }
        other => other,
    })
}

/// The names of one list or map, to find two that have become the same.
#[derive(Default)]
struct Renamed(BTreeMap<String, String>);

impl Renamed {
    fn check(&mut self, old: &Value, new: &Value) -> Result<(), String> {
        let (Some(old), Some(new)) = (old.as_str(), new.as_str()) else {
            return Ok(());
        };
        match self.0.insert(new.to_owned(), old.to_owned()) {
            Some(other) if other != old => Err(format!(
                "`{other}` and `{old}` would both be `{new}`, and one of them would get lost"
            )),
            _ => Ok(()),
        }
    }
}

fn current(name: String) -> Result<String, String> {
    if RequirementId::parse(&name).is_ok() || AssetPackId::parse(&name).is_ok() {
        return Ok(name);
    }
    match RequirementId::parse_legacy(&name) {
        Ok(id) => Ok(id.to_string()),
        Err(_) => AssetPackId::parse_legacy(&name)
            .map(|id| id.to_string())
            .map_err(|error| error.to_string()),
    }
}
