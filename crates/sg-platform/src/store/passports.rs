//! Reads of a Passport and of an account's export. Each works on a transaction it is given, so a
//! view is put together from one state of the database.
//!
//! Functions named `public_*` are for everyone and start from the `public_*` views, which leave
//! hidden characters out. Functions named `own_*` are for the owner alone.

use std::collections::BTreeMap;

use rusqlite::{named_params, params, OptionalExtension, Row, Transaction};
use serde_json::json;
use sg_platform_api::{
    AttestationProof, HistoryEntry, Link, LinkEvent, OwnedCharacter, OwnerPassport, Person,
    PersonRef, Provenance, PublicCharacter, PublicPassport, Tag, MAX_PAGE,
};
use sg_proto::CharacterShell;

use super::accounts::{PeopleFilter, Profile};
use super::identities::{own_identities, OwnIdentity};
use super::{directory, spaces};
use crate::tags;

/// Most changes to links that a Passport tells its owner about.
const MAX_EVENTS: u32 = 20;

/// A character with everything its galaxy sent.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnedShell {
    pub shell_id: String,
    pub shell: CharacterShell,
    pub origin_guild_id: Option<String>,
    pub public: bool,
    /// Set while the owner has unlinked it.
    pub unlinked_at: Option<u64>,
}

/// Everything an account holds, for its owner.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountExport {
    pub passport: OwnerPassport,
    pub sign_in_methods: Vec<OwnIdentity>,
    pub link_events: Vec<LinkEvent>,
    pub shells: Vec<OwnedShell>,
    pub proofs: Vec<AttestationProof>,
    /// What the directory holds.
    pub directory: serde_json::Value,
}

pub(super) fn public_profile(db: &Transaction, handle: &str) -> rusqlite::Result<Option<Profile>> {
    db.query_row(
        "SELECT * FROM public_accounts WHERE handle = ?1",
        [handle],
        profile,
    )
    .optional()
}

pub(super) fn public_passport(
    db: &Transaction,
    handle: &str,
) -> rusqlite::Result<Option<PublicPassport>> {
    public_profile(db, handle)?
        .map(|profile| public_view(db, profile))
        .transpose()
}

/// What everyone sees of a profile. The owner's preview is built here too, so the two cannot
/// differ.
fn public_view(db: &Transaction, profile: Profile) -> rusqlite::Result<PublicPassport> {
    let id = &profile.account_id;
    let mut history = public_attested_history(db, id)?;
    if profile.show_hosted {
        history.extend(nights_hosted(spaces::hosted_nights(db, id)?));
    }
    history.extend(self_history(db, id)?);
    Ok(PublicPassport {
        communities: directory::passport_communities(db, id)?,
        characters: public_characters(db, id)?,
        interests: interests(db, "public_passport_tags", id)?,
        history,
        handle: profile.handle,
        display_name: profile.display_name,
        role: profile.role,
        tagline: profile.tagline,
        plays_as: profile.plays_as,
        around: profile.around,
    })
}

/// What the network itself recorded. It has no signature, and no galaxy to name.
fn nights_hosted(nights: u32) -> Option<HistoryEntry> {
    let title = match nights {
        0 => return None,
        1 => "1 Shared Space event hosted".to_owned(),
        _ => format!("{nights} Shared Space events hosted"),
    };
    Some(HistoryEntry {
        entry_id: "nights-hosted".to_owned(),
        title,
        when: String::new(),
        provenance: Provenance::SharedSpaces,
    })
}

fn public_characters(db: &Transaction, account_id: &str) -> rusqlite::Result<Vec<PublicCharacter>> {
    db.prepare("SELECT * FROM public_shells WHERE account_id = ?1 ORDER BY seq")?
        .query_map([account_id], character)?
        .collect()
}

/// What an account is interested in, as `table` has it: `public_passport_tags` for everyone, and
/// `passport_tags` for the owner alone.
fn interests(db: &Transaction, table: &str, account_id: &str) -> rusqlite::Result<Vec<Tag>> {
    let network = directory::read_network_tags(db)?;
    db.prepare_cached(&format!(
        "SELECT tag_id FROM {table} WHERE account_id = ?1 ORDER BY pos"
    ))?
    .query_map([account_id], |row| {
        let tag_id: String = row.get(0)?;
        Ok(tags::to_tag(&tag_id, &network))
    })?
    .collect()
}

/// The page of people after the handle `after`, and the last handle on it if there are more. What is
/// compared, shown and counted comes from the `public_*` views alone, so nothing here differs for
/// somebody who also has a hidden character.
pub(super) fn public_people(
    db: &Transaction,
    filter: &PeopleFilter,
    limit: u32,
    after: Option<&str>,
) -> rusqlite::Result<(Vec<Person>, Option<String>)> {
    let limit = limit.clamp(1, MAX_PAGE) as usize;
    let q = filter.q.as_deref().filter(|q| !q.is_empty());
    let tags = filter.tags.as_ref().map(|ids| json!(ids).to_string());
    let q = q.map(|q| format!("%{}%", directory::escape_like(&q.to_lowercase())));
    let mut found: Vec<(String, PersonRef)> = db
        .prepare_cached(
            "SELECT a.account_id, a.handle, a.display_name FROM discoverable_accounts a
             WHERE (:after IS NULL OR a.handle > :after)
               AND (:galaxy IS NULL OR EXISTS (
                   SELECT 1 FROM public_shells s
                   WHERE s.account_id = a.account_id AND s.galaxy_id = :galaxy
               ))
               AND (:tags IS NULL OR EXISTS (
                   SELECT 1 FROM public_passport_tags t
                   WHERE t.account_id = a.account_id
                     AND t.tag_id IN (SELECT value FROM json_each(:tags))
               ))
               AND (:q IS NULL
                   OR a.handle LIKE :q ESCAPE '\\'
                   OR LOWER(a.display_name) LIKE :q ESCAPE '\\'
                   OR EXISTS (
                       SELECT 1 FROM public_shells s
                       WHERE s.account_id = a.account_id AND LOWER(s.name) LIKE :q ESCAPE '\\'
                   ))
             ORDER BY a.handle LIMIT :limit_plus_one",
        )?
        .query_map(
            named_params! {
                ":after": after,
                ":galaxy": filter.galaxy,
                ":tags": tags,
                ":q": q,
                ":limit_plus_one": (limit + 1) as i64,
            },
            |row| {
                let person = PersonRef {
                    handle: row.get(1)?,
                    name: row.get(2)?,
                };
                Ok((row.get(0)?, person))
            },
        )?
        .collect::<Result<_, _>>()?;
    let has_more = found.len() > limit;
    found.truncate(limit);
    let next = found.last().filter(|_| has_more);
    let next = next.map(|(_, person)| person.handle.clone());
    let people = found.into_iter().map(|(account_id, person)| {
        Ok(Person {
            person,
            characters: public_characters(db, &account_id)?,
            interests: interests(db, "public_passport_tags", &account_id)?,
        })
    });
    Ok((people.collect::<rusqlite::Result<_>>()?, next))
}

/// What galaxies signed about the public characters, oldest first.
fn public_attested_history(
    db: &Transaction,
    account_id: &str,
) -> rusqlite::Result<Vec<HistoryEntry>> {
    db.prepare(
        "SELECT a.* FROM attestations a JOIN public_shells s ON s.shell_id = a.shell_id
         WHERE s.account_id = ?1 ORDER BY a.occurred, a.seq",
    )?
    .query_map([account_id], attested)?
    .collect()
}

pub(super) fn public_proof(
    db: &Transaction,
    entry_id: &str,
) -> rusqlite::Result<Option<AttestationProof>> {
    db.query_row(
        "SELECT a.* FROM attestations a
         JOIN public_shells s ON s.shell_id = a.shell_id
         JOIN public_accounts p ON p.account_id = s.account_id
         WHERE a.entry_id = ?1",
        [entry_id],
        proof,
    )
    .optional()
}

/// What the player says, which is as public as the Passport.
fn self_history(db: &Transaction, account_id: &str) -> rusqlite::Result<Vec<HistoryEntry>> {
    db.prepare("SELECT * FROM self_history WHERE account_id = ?1 ORDER BY seq")?
        .query_map([account_id], |row| {
            Ok(HistoryEntry {
                entry_id: row.get("entry_id")?,
                title: row.get("title")?,
                when: row.get("occurred")?,
                provenance: Provenance::SelfAuthored,
            })
        })?
        .collect()
}

pub(super) fn own_passport(
    db: &Transaction,
    account_id: &str,
) -> rusqlite::Result<Option<OwnerPassport>> {
    let profile = db
        .query_row(
            "SELECT * FROM accounts WHERE account_id = ?1",
            [account_id],
            profile,
        )
        .optional()?;
    let Some(profile) = profile else {
        return Ok(None);
    };
    Ok(Some(OwnerPassport {
        published: profile.published,
        show_hosted: profile.show_hosted,
        discoverable: profile.discoverable,
        interests: interests(db, "passport_tags", account_id)?,
        as_others_see_it: public_view(db, profile)?,
        characters: own_characters(db, account_id, true)?,
        unlinked: own_characters(db, account_id, false)?,
        links: own_links(db, account_id)?,
        link_events: own_link_events(db, account_id, Some(MAX_EVENTS))?,
    }))
}

pub(super) fn own_export(
    db: &Transaction,
    account_id: &str,
    space_names: &BTreeMap<String, String>,
    now: u64,
) -> rusqlite::Result<Option<AccountExport>> {
    let Some(passport) = own_passport(db, account_id)? else {
        return Ok(None);
    };
    Ok(Some(AccountExport {
        passport,
        sign_in_methods: own_identities(db, account_id)?,
        link_events: own_link_events(db, account_id, None)?,
        shells: own_shells(db, account_id)?,
        proofs: own_proofs(db, account_id)?,
        directory: directory::export(db, account_id, space_names, now)?,
    }))
}

pub(super) fn own_characters(
    db: &Transaction,
    account_id: &str,
    linked: bool,
) -> rusqlite::Result<Vec<OwnedCharacter>> {
    let mut history =
        db.prepare("SELECT * FROM attestations WHERE shell_id = ?1 ORDER BY occurred, seq")?;
    db.prepare(
        "SELECT * FROM shells WHERE account_id = ?1 AND (unlinked_at IS NULL) = ?2 ORDER BY seq",
    )?
    .query_map(params![account_id, linked], |row| {
        let character = character(row)?;
        let history = history
            .query_map([&character.shell_id], attested)?
            .collect::<Result<_, _>>()?;
        Ok(OwnedCharacter {
            character,
            public: row.get("public")?,
            history,
        })
    })?
    .collect()
}

fn own_shells(db: &Transaction, account_id: &str) -> rusqlite::Result<Vec<OwnedShell>> {
    db.prepare("SELECT * FROM shells WHERE account_id = ?1 ORDER BY seq")?
        .query_map([account_id], |row| {
            Ok(OwnedShell {
                shell_id: row.get("shell_id")?,
                shell: from_json(row, "shell")?,
                origin_guild_id: row.get("origin_guild_id")?,
                public: row.get("public")?,
                unlinked_at: row.get("unlinked_at")?,
            })
        })?
        .collect()
}

fn own_proofs(db: &Transaction, account_id: &str) -> rusqlite::Result<Vec<AttestationProof>> {
    db.prepare(
        "SELECT a.* FROM attestations a
         JOIN shells s ON s.shell_id = a.shell_id
         WHERE s.account_id = ?1 ORDER BY a.seq",
    )?
    .query_map([account_id], proof)?
    .collect()
}

fn own_links(db: &Transaction, account_id: &str) -> rusqlite::Result<Vec<Link>> {
    db.prepare(
        "SELECT galaxy_id, min(linked_at), max(confirmed_at) FROM shells
         WHERE account_id = ?1 AND unlinked_at IS NULL GROUP BY galaxy_id ORDER BY min(seq)",
    )?
    .query_map([account_id], |row| {
        Ok(Link {
            galaxy_id: row.get(0)?,
            linked_at_unix: row.get(1)?,
            refreshed_at_unix: row.get(2)?,
        })
    })?
    .collect()
}

/// The latest changes to the account's links first, up to `limit`.
fn own_link_events(
    db: &Transaction,
    account_id: &str,
    limit: Option<u32>,
) -> rusqlite::Result<Vec<LinkEvent>> {
    db.prepare(
        "SELECT galaxy_id, name, event, at FROM link_events
         WHERE account_id = ?1 ORDER BY seq DESC LIMIT ?2",
    )?
    .query_map(params![account_id, limit.map_or(-1, i64::from)], |row| {
        Ok(LinkEvent {
            galaxy_id: row.get(0)?,
            name: row.get(1)?,
            event: row.get(2)?,
            at_unix: row.get(3)?,
        })
    })?
    .collect()
}

fn profile(row: &Row) -> rusqlite::Result<Profile> {
    Ok(Profile {
        account_id: row.get("account_id")?,
        handle: row.get("handle")?,
        display_name: row.get("display_name")?,
        role: row.get("role")?,
        tagline: row.get("tagline")?,
        plays_as: from_json(row, "plays_as")?,
        around: row.get("around")?,
        published: row.get("published")?,
        show_hosted: row.get("show_hosted")?,
        discoverable: row.get("discoverable")?,
    })
}

fn character(row: &Row) -> rusqlite::Result<PublicCharacter> {
    Ok(PublicCharacter {
        shell_id: row.get("shell_id")?,
        galaxy_id: row.get("galaxy_id")?,
        name: row.get("name")?,
        title: row.get("title")?,
    })
}

fn attested(row: &Row) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        entry_id: row.get("entry_id")?,
        title: row.get("title")?,
        when: row.get("occurred")?,
        provenance: Provenance::Origin {
            galaxy_id: row.get("galaxy_id")?,
        },
    })
}

/// The claims are read back from the signed text, so they cannot differ from it.
fn proof(row: &Row) -> rusqlite::Result<AttestationProof> {
    let signed: String = row.get("signed")?;
    let public_key: String = row.get("public_key")?;
    let claims = sg_platform_api::signed::parse_public_key(&public_key)
        .and_then(|key| sg_platform_api::signed::open(&signed, &[key]).ok())
        .map(|opened| opened.record)
        .ok_or_else(|| conversion_error(row, "signed", "a stored signature does not verify"))?;
    Ok(AttestationProof {
        entry_id: row.get("entry_id")?,
        signed,
        public_key,
        claims,
    })
}

pub(super) fn from_json<T: serde::de::DeserializeOwned>(
    row: &Row,
    column: &str,
) -> rusqlite::Result<T> {
    let text: String = row.get(column)?;
    serde_json::from_str(&text).map_err(|error| conversion_error(row, column, error))
}

fn conversion_error(
    row: &Row,
    column: &str,
    error: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> rusqlite::Error {
    let index = row.as_ref().column_index(column).unwrap_or_default();
    rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, error.into())
}

#[cfg(test)]
mod tests {
    use crate::store::{AccountStore, SqliteStore};

    /// Mirren shows one character with one signed entry.
    const MIRREN: &str = "
        INSERT INTO accounts (account_id, handle, display_name, published, created_at)
            VALUES ('a', 'mirren', 'Mirren', 1, 0);
        INSERT INTO shells VALUES
            (1, 's', 'a', 'lowlight', '1', 'Vos', '', NULL, '{}', 1, 0, 0, NULL, 0, 0, 0, 0);
        INSERT INTO attestations
            VALUES (1, 'e', 's', 'lowlight', 'r', 1, 'Master Musician', '2025', '', '');";

    #[test]
    fn a_passport_is_read_from_one_state_of_the_database() {
        let path = std::env::temp_dir().join(format!("sg-{}.sqlite", crate::auth::random_id()));
        let store = SqliteStore::open(&path).unwrap();
        store.write(|db| db.execute_batch(MIRREN)).unwrap();
        let owner = SqliteStore::open(&path).unwrap();

        let shown = store.public_passport("mirren").unwrap().unwrap();
        assert_eq!((shown.characters.len(), shown.history.len()), (1, 1));
        // The owner hides the character between two reads of the same view.
        let view = store
            .read(|db| {
                let profile = super::public_profile(db, "mirren")?.unwrap();
                assert!(owner.set_character_public("a", "s", false).unwrap());
                super::public_view(db, profile)
            })
            .unwrap();
        assert_eq!(view, shown);
        let hidden = store.public_passport("mirren").unwrap().unwrap();
        assert_eq!((hidden.characters.len(), hidden.history.len()), (0, 0));

        // The same through the public method, while the owner never stops.
        std::thread::scope(|scope| {
            let toggling = scope.spawn(|| {
                for turn in 0..200 {
                    owner.set_character_public("a", "s", turn % 2 == 0).unwrap();
                }
            });
            while !toggling.is_finished() {
                let view = store.public_passport("mirren").unwrap().unwrap();
                assert_eq!(view.characters.len(), view.history.len());
            }
        });
        drop((store, owner));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
