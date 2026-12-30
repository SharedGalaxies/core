//! Accounts, sessions, Passports and history.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{named_params, params, OptionalExtension, Transaction};
use serde::Deserialize;
use sg_platform_api::{
    AttestationProof, OwnedCharacter, OwnerPassport, Person, PublicPassport, StoreError,
};

use super::links::{forget_characters, next_number};
use super::passports::{self, AccountExport};
use super::SqliteStore;
use crate::auth::{random_id, TokenHash};

/// Most entries a player can write about themselves.
pub const MAX_SELF_HISTORY: u32 = 20;

pub struct NewSession {
    pub token: TokenHash,
    pub expires_at: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionAccount {
    pub account_id: String,
    pub handle: String,
}

/// The part of a Passport that its owner writes.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub account_id: String,
    pub handle: String,
    pub display_name: String,
    pub role: String,
    pub tagline: String,
    pub plays_as: Vec<String>,
    pub around: String,
    pub published: bool,
    pub show_hosted: bool,
    pub discoverable: bool,
}

/// `None` leaves a field as it is.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileEdit {
    pub display_name: Option<String>,
    pub role: Option<String>,
    pub tagline: Option<String>,
    pub plays_as: Option<Vec<String>>,
    pub around: Option<String>,
    pub published: Option<bool>,
    pub show_hosted: Option<bool>,
    /// Whether others find the player among people.
    pub discoverable: Option<bool>,
    /// Tag IDs, which the store takes as they are.
    pub interests: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditProfileOutcome {
    Saved,
    /// An interest is a tag of this galaxy, which the account has no link to. Nothing was saved.
    GalaxyNotLinked(String),
}

/// `None` does not filter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeopleFilter {
    /// Someone interested in one of these, which are the IDs of tags that mean the same.
    pub tags: Option<Vec<String>>,
    /// Someone who shows a character of this galaxy.
    pub galaxy: Option<String>,
    /// Part of a handle, of a name or of the name of a character they show.
    pub q: Option<String>,
}

/// What the operator can remove from public reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HiddenKind {
    Passport,
    Listing,
    Story,
    Event,
}

impl HiddenKind {
    /// As in `hidden_items.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passport => "passport",
            Self::Listing => "listing",
            Self::Story => "story",
            Self::Event => "event",
        }
    }
}

/// Methods named `public_*` are for everyone and leave hidden characters out in SQL. Methods named
/// `own_*` are for the owner alone.
pub trait AccountStore: Send + Sync {
    /// Deletes the account and everything it owns.
    fn delete_account(&self, account_id: &str, now: u64) -> Result<(), StoreError>;
    fn session(&self, token: &TokenHash, now: u64) -> Result<Option<SessionAccount>, StoreError>;

    /// The guilds of the account's characters, hidden ones too, each with its galaxy's ID first.
    /// Only those that the galaxy named after `confirmed_after`, since it does not say when a
    /// character leaves its guild. This is for what the account itself may see.
    fn own_guilds(
        &self,
        account_id: &str,
        confirmed_after: u64,
    ) -> Result<BTreeSet<(String, String)>, StoreError>;
    fn close_session(&self, token: &TokenHash) -> Result<(), StoreError>;

    /// A Passport that is published and that the operator has not removed.
    fn public_profile(&self, handle: &str) -> Result<Option<Profile>, StoreError>;
    /// The whole Passport from one state of the database, so that nothing in it can contradict what
    /// its owner showed or hid.
    fn public_passport(&self, handle: &str) -> Result<Option<PublicPassport>, StoreError>;
    /// People who chose to be found, by handle. The filter compares only what is public, so somebody
    /// with a hidden character is found, or not, as if they did not have it. Returns the handle to
    /// go on after, if there are more.
    fn public_people(
        &self,
        filter: &PeopleFilter,
        limit: u32,
        after: Option<&str>,
    ) -> Result<(Vec<Person>, Option<String>), StoreError>;
    /// The proof for an entry of a public character on a public Passport.
    fn public_proof(&self, entry_id: &str) -> Result<Option<AttestationProof>, StoreError>;

    /// `None` if the account is gone.
    fn own_passport(&self, account_id: &str) -> Result<Option<OwnerPassport>, StoreError>;
    /// Everything the account holds, from one state of the database. Reminders that have fallen due
    /// are in its inbox, whether or not the player has looked there. `space_names` are those of the
    /// configuration, by ID.
    fn own_export(
        &self,
        account_id: &str,
        space_names: &BTreeMap<String, String>,
        now: u64,
    ) -> Result<Option<AccountExport>, StoreError>;
    fn edit_profile(
        &self,
        account_id: &str,
        edit: &ProfileEdit,
    ) -> Result<EditProfileOutcome, StoreError>;
    fn own_characters(&self, account_id: &str) -> Result<Vec<OwnedCharacter>, StoreError>;
    /// Whether the account has such a character.
    fn set_character_public(
        &self,
        account_id: &str,
        shell_id: &str,
        public: bool,
    ) -> Result<bool, StoreError>;
    /// Returns the new entry's ID, or `None` if there are [`MAX_SELF_HISTORY`] already.
    fn add_self_history(
        &self,
        account_id: &str,
        title: &str,
        when: &str,
    ) -> Result<Option<String>, StoreError>;
    /// Whether the account had such an entry.
    fn remove_self_history(&self, account_id: &str, entry_id: &str) -> Result<bool, StoreError>;

    /// Takes something out of public reads, or puts it back.
    fn set_hidden(&self, kind: HiddenKind, id: &str, hidden: bool) -> Result<(), StoreError>;
}

impl AccountStore for SqliteStore {
    fn delete_account(&self, account_id: &str, now: u64) -> Result<(), StoreError> {
        // Everything an account owns refers to it with ON DELETE CASCADE.
        self.write(|db| {
            forget_characters(db, account_id, now)?;
            db.execute("DELETE FROM accounts WHERE account_id = ?1", [account_id])?;
            Ok(())
        })
    }

    fn own_guilds(
        &self,
        account_id: &str,
        confirmed_after: u64,
    ) -> Result<BTreeSet<(String, String)>, StoreError> {
        self.read(|db| {
            db.prepare(
                "SELECT galaxy_id, origin_guild_id FROM shells
                 WHERE account_id = ?1 AND confirmed_at > ?2 AND origin_guild_id IS NOT NULL
                   AND unlinked_at IS NULL",
            )?
            .query_map(params![account_id, confirmed_after], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect()
        })
    }

    fn session(&self, token: &TokenHash, now: u64) -> Result<Option<SessionAccount>, StoreError> {
        self.read(|db| {
            db.query_row(
                "SELECT account_id, handle FROM sessions JOIN accounts USING (account_id)
                 WHERE token_hash = ?1 AND expires_at > ?2",
                params![token.as_bytes(), now],
                |row| {
                    Ok(SessionAccount {
                        account_id: row.get(0)?,
                        handle: row.get(1)?,
                    })
                },
            )
            .optional()
        })
    }

    fn close_session(&self, token: &TokenHash) -> Result<(), StoreError> {
        self.write(|db| {
            db.execute(
                "DELETE FROM sessions WHERE token_hash = ?1",
                [token.as_bytes()],
            )?;
            Ok(())
        })
    }

    fn public_profile(&self, handle: &str) -> Result<Option<Profile>, StoreError> {
        self.read(|db| passports::public_profile(db, handle))
    }

    fn public_passport(&self, handle: &str) -> Result<Option<PublicPassport>, StoreError> {
        self.read(|db| passports::public_passport(db, handle))
    }

    fn public_people(
        &self,
        filter: &PeopleFilter,
        limit: u32,
        after: Option<&str>,
    ) -> Result<(Vec<Person>, Option<String>), StoreError> {
        self.read(|db| passports::public_people(db, filter, limit, after))
    }

    fn public_proof(&self, entry_id: &str) -> Result<Option<AttestationProof>, StoreError> {
        self.read(|db| passports::public_proof(db, entry_id))
    }

    fn own_passport(&self, account_id: &str) -> Result<Option<OwnerPassport>, StoreError> {
        self.read(|db| passports::own_passport(db, account_id))
    }

    fn own_export(
        &self,
        account_id: &str,
        space_names: &BTreeMap<String, String>,
        now: u64,
    ) -> Result<Option<AccountExport>, StoreError> {
        self.write(|db| passports::own_export(db, account_id, space_names, now))
    }

    fn edit_profile(
        &self,
        account_id: &str,
        edit: &ProfileEdit,
    ) -> Result<EditProfileOutcome, StoreError> {
        let plays_as = edit.plays_as.as_ref().map(serde_json::to_string);
        let plays_as = plays_as
            .transpose()
            .map_err(|error| StoreError(error.to_string()))?;
        self.write(|db| {
            if let Some(interests) = &edit.interests {
                if let Some(galaxy_id) = write_interests(db, account_id, interests)? {
                    return Ok(EditProfileOutcome::GalaxyNotLinked(galaxy_id));
                }
            }
            db.execute(
                "UPDATE accounts SET
                     display_name = coalesce(:display_name, display_name),
                     role = coalesce(:role, role),
                     tagline = coalesce(:tagline, tagline),
                     plays_as = coalesce(:plays_as, plays_as),
                     around = coalesce(:around, around),
                     published = coalesce(:published, published),
                     show_hosted = coalesce(:show_hosted, show_hosted),
                     discoverable = coalesce(:discoverable, discoverable)
                 WHERE account_id = :account_id",
                named_params! {
                    ":display_name": edit.display_name,
                    ":role": edit.role,
                    ":tagline": edit.tagline,
                    ":plays_as": plays_as,
                    ":around": edit.around,
                    ":published": edit.published,
                    ":show_hosted": edit.show_hosted,
                    ":discoverable": edit.discoverable,
                    ":account_id": account_id,
                },
            )?;
            Ok(EditProfileOutcome::Saved)
        })
    }

    fn own_characters(&self, account_id: &str) -> Result<Vec<OwnedCharacter>, StoreError> {
        self.read(|db| passports::own_characters(db, account_id, true))
    }

    fn set_character_public(
        &self,
        account_id: &str,
        shell_id: &str,
        public: bool,
    ) -> Result<bool, StoreError> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE shells SET public = ?3, choice = ?4
                 WHERE account_id = ?1 AND shell_id = ?2 AND unlinked_at IS NULL",
                params![account_id, shell_id, public, next_number(db)?],
            )?;
            Ok(changed == 1)
        })
    }

    fn add_self_history(
        &self,
        account_id: &str,
        title: &str,
        when: &str,
    ) -> Result<Option<String>, StoreError> {
        self.write(|db| {
            let entry_id = random_id();
            let added = db.execute(
                "INSERT INTO self_history (entry_id, account_id, title, occurred)
                 SELECT ?1, ?2, ?3, ?4
                 WHERE (SELECT count(*) FROM self_history WHERE account_id = ?2) < ?5",
                params![entry_id, account_id, title, when, MAX_SELF_HISTORY],
            )?;
            Ok((added == 1).then_some(entry_id))
        })
    }

    fn remove_self_history(&self, account_id: &str, entry_id: &str) -> Result<bool, StoreError> {
        self.write(|db| {
            let removed = db.execute(
                "DELETE FROM self_history WHERE account_id = ?1 AND entry_id = ?2",
                [account_id, entry_id],
            )?;
            Ok(removed == 1)
        })
    }

    fn set_hidden(&self, kind: HiddenKind, id: &str, hidden: bool) -> Result<(), StoreError> {
        self.write(|db| {
            let change = if hidden {
                "INSERT OR IGNORE INTO hidden_items (kind, id) VALUES (?1, ?2)"
            } else {
                "DELETE FROM hidden_items WHERE kind = ?1 AND id = ?2"
            };
            db.execute(change, [kind.as_str(), id])?;
            Ok(())
        })
    }
}

pub(super) fn insert_session(
    db: &Transaction,
    account_id: &str,
    session: &NewSession,
    now: u64,
) -> rusqlite::Result<()> {
    db.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
    db.execute(
        "INSERT INTO sessions (token_hash, account_id, expires_at) VALUES (?1, ?2, ?3)",
        params![session.token.as_bytes(), account_id, session.expires_at],
    )?;
    Ok(())
}

/// Puts these tags in the place of all earlier ones. If one is of a galaxy that the account has no
/// character on, it writes nothing and returns that galaxy.
fn write_interests(
    db: &Transaction,
    account_id: &str,
    tag_ids: &[String],
) -> rusqlite::Result<Option<String>> {
    let galaxy_of = |tag_id: &str| {
        tag_id
            .split_once('/')
            .map(|(galaxy_id, _)| galaxy_id.to_owned())
    };
    for galaxy_id in tag_ids.iter().filter_map(|tag_id| galaxy_of(tag_id)) {
        let linked: bool = db.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM shells
                 WHERE account_id = ?1 AND galaxy_id = ?2 AND unlinked_at IS NULL
             )",
            [account_id, &galaxy_id],
            |row| row.get(0),
        )?;
        if !linked {
            return Ok(Some(galaxy_id));
        }
    }
    db.execute(
        "DELETE FROM passport_tags WHERE account_id = ?1",
        [account_id],
    )?;
    for (pos, tag_id) in tag_ids.iter().enumerate() {
        db.execute(
            "INSERT INTO passport_tags (account_id, pos, tag_id, galaxy_id)
             VALUES (?1, ?2, ?3, ?4)",
            params![account_id, pos as i64, tag_id, galaxy_of(tag_id)],
        )?;
    }
    Ok(None)
}
