//! Which characters belong to an account, and how that changes.
//!
//! A character is known by its galaxy and its canonical ID. It has one row, so it has one account at
//! most, whatever happens at the same time. Unlinking marks the row and keeps it, linking again
//! clears the mark, and a proof by another account moves the row to that account.
//!
//! Galaxies answer in their own time, so whatever happens has a number, and the end is the same in
//! whatever order the answers arrive:
//!
//! - The last proof decides who has a character.
//! - The account that has it links it with any proof that it started after its last unlink in that
//!   galaxy, that is later than anybody else's, and after which its game account has not left the
//!   character out on the galaxy's website.

use rusqlite::{params, OptionalExtension, Transaction};
use sg_platform_api::signed::{encode_public_key, Opened};
use sg_platform_api::{HistoryAttestation, StoreError};
use sg_proto::CharacterShell;

use super::identities::account_of;
use super::SqliteStore;
use crate::auth::{random_id, TokenHash};

/// Longer than any proof is on its way, a sign-up that waits for a handle included.
const PROOF_SECS: u64 = 60 * 60;

/// A link the player started. The galaxy's answer must come back to the same session.
#[derive(Clone)]
pub struct LinkAttempt {
    pub state: TokenHash,
    pub session: TokenHash,
    pub galaxy_id: String,
    /// The PKCE code verifier.
    pub verifier: String,
    /// From [`LinkStore::next_number`].
    pub started: u64,
    pub expires_at_unix: u64,
}

/// Where an answer of a galaxy stands among everything that is numbered by
/// [`LinkStore::next_number`].
#[derive(Clone, Copy, Debug)]
pub struct Asked {
    /// When the player set out. What they unlinked after that stays unlinked.
    pub started: u64,
    /// When the galaxy was asked. Of two proofs about one character, the later counts.
    pub proof: u64,
}

/// Characters that a galaxy says are the player's.
pub struct NewLink {
    pub galaxy_id: String,
    /// The game account that consented. A code from inside the game does not name one.
    pub subject: Option<String>,
    pub characters: Vec<NewShell>,
    pub proved_at: u64,
    /// `None` if the proof is made as it is stored, as with a code.
    pub asked: Option<Asked>,
}

pub struct NewShell {
    pub shell: CharacterShell,
    pub origin_guild_id: Option<String>,
    pub history: Vec<NewAttestation>,
}

/// An attestation whose signature, galaxy and character have been checked.
pub struct NewAttestation {
    /// The text as the galaxy sent it.
    pub signed: String,
    pub opened: Opened<HistoryAttestation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkOutcome {
    Linked,
    /// The player signed out or deleted the Platform Account meanwhile.
    SignedOut,
    /// The player unlinked something of the galaxy after starting, or the game account has said
    /// something later. What the answer proved belongs to the account and is not linked by it.
    Superseded,
}

/// A code that links one character from inside the game.
pub struct LinkCode {
    pub code: TokenHash,
    /// What its owner asks about it with.
    pub code_id: String,
    pub session: TokenHash,
    /// `None` lets any galaxy take it.
    pub galaxy_id: Option<String>,
    pub expires_at_unix: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepCodeOutcome {
    Kept,
    SignedOut,
    /// Another session has the same code. Nothing was changed for that one.
    Taken,
}

/// What became of a Link Code that has not ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeState {
    Waiting,
    /// With the name of the character that was linked.
    Used(String),
}

pub trait LinkStore: Send + Sync {
    /// The number of something that happens now. It is higher than every one before.
    fn next_number(&self) -> Result<u64, StoreError>;
    /// Remembers an attempt in the place of an earlier one by the same session for this galaxy.
    fn start_link(&self, attempt: &LinkAttempt, now: u64) -> Result<(), StoreError>;
    /// Hands an attempt out once and forgets it.
    fn take_link_attempt(&self, state: &TokenHash) -> Result<Option<LinkAttempt>, StoreError>;
    /// Stores a galaxy's answer for the account of the session that asked. The answer is everything
    /// that its game account shares, so what that account shared before and leaves out now is
    /// unlinked.
    fn save_link(
        &self,
        link: &NewLink,
        session: &TokenHash,
        now: u64,
    ) -> Result<LinkOutcome, StoreError>;

    /// Keeps a code in the place of the session's earlier one.
    fn keep_link_code(&self, code: &LinkCode, now: u64) -> Result<KeepCodeOutcome, StoreError>;
    /// Uses a code up and links the one character in `link` to the account it was made for. Changes
    /// nothing and returns `false` if the code is unknown, too old or for another galaxy.
    fn claim_link(&self, code: &TokenHash, link: &NewLink, now: u64) -> Result<bool, StoreError>;

    /// What became of a code that this session got. `None` if it ended or a later one took its place.
    fn link_code(
        &self,
        session: &TokenHash,
        code_id: &str,
        now: u64,
    ) -> Result<Option<CodeState>, StoreError>;

    /// Unlinks all characters of a galaxy. They leave every public view and keep their history and
    /// visibility for when the account links them again. Overtakes every link and sign-in with this
    /// galaxy that is under way. Whether there were any characters.
    fn unlink_galaxy(
        &self,
        account_id: &str,
        galaxy_id: &str,
        now: u64,
    ) -> Result<bool, StoreError>;
    /// The same for one character.
    fn unlink_character(
        &self,
        account_id: &str,
        shell_id: &str,
        now: u64,
    ) -> Result<bool, StoreError>;
}

impl LinkStore for SqliteStore {
    fn next_number(&self) -> Result<u64, StoreError> {
        self.write(next_number)
    }

    fn start_link(&self, attempt: &LinkAttempt, now: u64) -> Result<(), StoreError> {
        self.write(|db| {
            db.execute("DELETE FROM link_attempts WHERE expires_at <= ?1", [now])?;
            db.execute(
                "INSERT OR REPLACE INTO link_attempts
                     (state_hash, session_hash, galaxy_id, verifier, expires_at, started)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    attempt.state.as_bytes(),
                    attempt.session.as_bytes(),
                    attempt.galaxy_id,
                    attempt.verifier,
                    attempt.expires_at_unix,
                    attempt.started,
                ],
            )?;
            Ok(())
        })
    }

    fn take_link_attempt(&self, state: &TokenHash) -> Result<Option<LinkAttempt>, StoreError> {
        self.write(|db| {
            db.query_row(
                "DELETE FROM link_attempts WHERE state_hash = ?1
                 RETURNING session_hash, galaxy_id, verifier, expires_at, started",
                [state.as_bytes()],
                |row| {
                    Ok(LinkAttempt {
                        state: *state,
                        session: TokenHash::from_bytes(row.get(0)?),
                        galaxy_id: row.get(1)?,
                        verifier: row.get(2)?,
                        expires_at_unix: row.get(3)?,
                        started: row.get(4)?,
                    })
                },
            )
            .optional()
        })
    }

    fn save_link(
        &self,
        link: &NewLink,
        session: &TokenHash,
        now: u64,
    ) -> Result<LinkOutcome, StoreError> {
        self.write(|db| {
            // The galaxy may have taken its time, so what held when it was asked is checked again.
            let Some(account_id) = account_of(db, session, now)? else {
                return Ok(LinkOutcome::SignedOut);
            };
            forget_old(db, &account_id, &link.galaxy_id, now)?;
            let asked = asked(db, link)?;
            let mut is_current = !is_cancelled(db, &account_id, link, asked)?;
            if let Some(subject) = &link.subject {
                is_current &= select(db, &account_id, link, subject, asked.proof, now)?;
            }
            store_characters(db, &account_id, link, asked, now)?;
            Ok(if is_current {
                LinkOutcome::Linked
            } else {
                LinkOutcome::Superseded
            })
        })
    }

    fn keep_link_code(&self, code: &LinkCode, now: u64) -> Result<KeepCodeOutcome, StoreError> {
        self.write(|db| {
            db.execute("DELETE FROM link_codes WHERE expires_at <= ?1", [now])?;
            if account_of(db, &code.session, now)?.is_none() {
                return Ok(KeepCodeOutcome::SignedOut);
            }
            db.execute(
                "DELETE FROM link_codes WHERE session_hash = ?1",
                [code.session.as_bytes()],
            )?;
            let kept = db.execute(
                "INSERT INTO link_codes (code_hash, code_id, session_hash, galaxy_id, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (code_hash) DO NOTHING",
                params![
                    code.code.as_bytes(),
                    code.code_id,
                    code.session.as_bytes(),
                    code.galaxy_id,
                    code.expires_at_unix,
                ],
            )?;
            Ok(if kept == 1 {
                KeepCodeOutcome::Kept
            } else {
                KeepCodeOutcome::Taken
            })
        })
    }

    fn claim_link(&self, code: &TokenHash, link: &NewLink, now: u64) -> Result<bool, StoreError> {
        let [character] = &link.characters[..] else {
            return Ok(false);
        };
        self.write(|db| {
            let session: Option<[u8; 32]> = db
                .query_row(
                    "UPDATE link_codes SET linked_name = ?4
                     WHERE code_hash = ?1 AND (galaxy_id IS NULL OR galaxy_id = ?2)
                       AND expires_at > ?3 AND linked_name IS NULL
                     RETURNING session_hash",
                    params![
                        code.as_bytes(),
                        link.galaxy_id,
                        now,
                        character.shell.display_name
                    ],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(session) = session.map(TokenHash::from_bytes) else {
                return Ok(false);
            };
            let Some(account_id) = account_of(db, &session, now)? else {
                return Ok(false);
            };
            add_characters(db, &account_id, link, now)?;
            Ok(true)
        })
    }

    fn link_code(
        &self,
        session: &TokenHash,
        code_id: &str,
        now: u64,
    ) -> Result<Option<CodeState>, StoreError> {
        self.read(|db| {
            db.query_row(
                "SELECT linked_name FROM link_codes
                 WHERE session_hash = ?1 AND code_id = ?2 AND expires_at > ?3",
                params![session.as_bytes(), code_id, now],
                |row| {
                    let name: Option<String> = row.get(0)?;
                    Ok(name.map_or(CodeState::Waiting, CodeState::Used))
                },
            )
            .optional()
        })
    }

    fn unlink_galaxy(
        &self,
        account_id: &str,
        galaxy_id: &str,
        now: u64,
    ) -> Result<bool, StoreError> {
        self.write(|db| {
            let changed = unlink(db, account_id, galaxy_id, None, now)?;
            count_unlink(db, account_id, galaxy_id)?;
            Ok(changed)
        })
    }

    fn unlink_character(
        &self,
        account_id: &str,
        shell_id: &str,
        now: u64,
    ) -> Result<bool, StoreError> {
        self.write(|db| {
            let galaxy_id: Option<String> = db
                .query_row(
                    "SELECT galaxy_id FROM shells
                     WHERE account_id = ?1 AND shell_id = ?2 AND unlinked_at IS NULL",
                    [account_id, shell_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(galaxy_id) = galaxy_id else {
                return Ok(false);
            };
            count_unlink(db, account_id, &galaxy_id)?;
            unlink(db, account_id, &galaxy_id, Some(shell_id), now)
        })
    }
}

pub(super) fn next_number(db: &Transaction) -> rusqlite::Result<u64> {
    db.query_row(
        "UPDATE order_counter SET last = last + 1 RETURNING last",
        [],
        |row| row.get(0),
    )
}

fn count_unlink(db: &Transaction, account_id: &str, galaxy_id: &str) -> rusqlite::Result<()> {
    let number = next_number(db)?;
    db.execute(
        "INSERT INTO unlinks (account_id, galaxy_id, number) VALUES (?1, ?2, ?3)
         ON CONFLICT DO UPDATE SET number = excluded.number",
        params![account_id, galaxy_id, number],
    )?;
    Ok(())
}

fn asked(db: &Transaction, link: &NewLink) -> rusqlite::Result<Asked> {
    match link.asked {
        Some(asked) => Ok(asked),
        None => next_number(db).map(|now| Asked {
            started: now,
            proof: now,
        }),
    }
}

/// Whether the player has unlinked something of the galaxy after starting this.
fn is_cancelled(
    db: &Transaction,
    account_id: &str,
    link: &NewLink,
    asked: Asked,
) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM unlinks WHERE account_id = ?1 AND galaxy_id = ?2 AND number > ?3
         )",
        params![account_id, link.galaxy_id, asked.started],
        |row| row.get(0),
    )
}

/// Remembers which characters a game account shares, and unlinks those that it leaves out. Whether it
/// has said nothing later. A character that was only ever linked by code is not known to be that
/// account's, and stays.
fn select(
    db: &Transaction,
    account_id: &str,
    link: &NewLink,
    subject: &str,
    proof: u64,
    now: u64,
) -> rusqlite::Result<bool> {
    let shared = link.characters.iter();
    let shared: Vec<&str> = shared
        .map(|new| new.shell.canonical_character_id.as_str())
        .collect();
    db.execute(
        "INSERT INTO selections (account_id, galaxy_id, subject, proof, shared, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            account_id,
            link.galaxy_id,
            subject,
            proof,
            to_json(&shared)?,
            now + PROOF_SECS
        ],
    )?;
    let last: u64 = db.query_row(
        "SELECT max(proof) FROM selections
         WHERE account_id = ?1 AND galaxy_id = ?2 AND subject = ?3",
        [account_id, &link.galaxy_id, subject],
        |row| row.get(0),
    )?;
    let own: Vec<String> = db
        .prepare(
            "SELECT shell_id FROM shells WHERE account_id = ?1 AND galaxy_id = ?2 ORDER BY seq",
        )?
        .query_map([account_id, &link.galaxy_id], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for shell_id in own {
        settle(db, &shell_id, "restored", now)?;
    }
    Ok(last == proof)
}

/// Drops what no answer can need any more. What an old selection left out stays unlinked without it.
fn forget_old(
    db: &Transaction,
    account_id: &str,
    galaxy_id: &str,
    now: u64,
) -> rusqlite::Result<()> {
    let of = params![account_id, galaxy_id, now];
    db.execute(
        "UPDATE shells SET linked_with = 0
         WHERE account_id = ?1 AND galaxy_id = ?2 AND EXISTS (
             SELECT 1 FROM left_out l
             WHERE l.shell_id = shells.shell_id AND l.proof > shells.linked_with
               AND l.expires_at <= ?3
         )",
        of,
    )?;
    db.execute(
        "DELETE FROM selections WHERE account_id = ?1 AND galaxy_id = ?2 AND expires_at <= ?3",
        of,
    )?;
    db.execute(
        "DELETE FROM game_accounts AS g
         WHERE shell_id IN (SELECT shell_id FROM shells WHERE account_id = ?1 AND galaxy_id = ?2)
           AND EXISTS (
               SELECT 1 FROM game_accounts later
               WHERE later.shell_id = g.shell_id AND later.proof > g.proof
                 AND later.expires_at <= ?3 AND NOT EXISTS (
                     SELECT 1 FROM selections s
                     WHERE s.account_id = ?1 AND s.galaxy_id = ?2 AND s.proof < later.proof
                 )
           )",
        of,
    )?;
    Ok(())
}

/// Links or unlinks a character as its numbers say, and notes that as `linking` or as unlinked. It is
/// linked if its account linked it later than anybody else proved it, and the game account that has it
/// has not left it out since.
fn settle(db: &Transaction, shell_id: &str, linking: &str, now: u64) -> rusqlite::Result<()> {
    let (is_linked, should_be): (bool, bool) = db.query_row(
        "SELECT unlinked_at IS NULL, linked_with > contested AND NOT EXISTS (
             SELECT 1 FROM left_out l WHERE l.shell_id = c.shell_id AND l.proof > c.linked_with
         )
         FROM shells c WHERE shell_id = ?1",
        [shell_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if should_be && !is_linked {
        db.execute(
            "UPDATE shells SET unlinked_at = NULL, linked_at = ?2 WHERE shell_id = ?1",
            params![shell_id, now],
        )?;
        note_change(db, shell_id, linking, now)?;
    } else if is_linked && !should_be {
        note_change(db, shell_id, "unlinked", now)?;
        db.execute(
            "UPDATE shells SET unlinked_at = ?2 WHERE shell_id = ?1",
            params![shell_id, now],
        )?;
    }
    Ok(())
}

/// Takes in every character of an answer, and leaves the account's others alone.
pub(super) fn add_characters(
    db: &Transaction,
    account_id: &str,
    link: &NewLink,
    now: u64,
) -> rusqlite::Result<()> {
    forget_old(db, account_id, &link.galaxy_id, now)?;
    let asked = asked(db, link)?;
    store_characters(db, account_id, link, asked, now)
}

fn store_characters(
    db: &Transaction,
    account_id: &str,
    link: &NewLink,
    asked: Asked,
    now: u64,
) -> rusqlite::Result<()> {
    let can_link = !is_cancelled(db, account_id, link, asked)?;
    for character in &link.characters {
        let shell_id =
            store_character(db, account_id, link, asked.proof, can_link, character, now)?;
        let Some(shell_id) = shell_id else {
            continue;
        };
        // Signed records are about the character, whoever has it.
        for attestation in &character.history {
            save_attestation(db, &shell_id, attestation)?;
        }
    }
    drop_tags_without_characters(db, account_id, &link.galaxy_id)
}

/// Remembers the proofs for the characters of an account that is about to be deleted. They can go to
/// somebody else at once, but not with an older proof.
pub(super) fn forget_characters(
    db: &Transaction,
    account_id: &str,
    now: u64,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO forgotten_characters
             (galaxy_id, canonical_character_id, proof, expires_at)
         SELECT galaxy_id, canonical_character_id, proof, ?2 FROM shells WHERE account_id = ?1",
        params![account_id, now + PROOF_SECS],
    )?;
    Ok(())
}

/// A character as it is stored.
struct Known {
    shell_id: String,
    account_id: String,
    proof: u64,
    linked_with: u64,
    contested: u64,
}

fn known(db: &Transaction, galaxy_id: &str, character_id: &str) -> rusqlite::Result<Option<Known>> {
    db.query_row(
        "SELECT * FROM shells WHERE galaxy_id = ?1 AND canonical_character_id = ?2",
        [galaxy_id, character_id],
        |row| {
            Ok(Known {
                shell_id: row.get("shell_id")?,
                account_id: row.get("account_id")?,
                proof: row.get("proof")?,
                linked_with: row.get("linked_with")?,
                contested: row.get("contested")?,
            })
        },
    )
    .optional()
}

/// Takes in a proof that the account has a character. `can_link` says whether it can link it as well.
/// Returns the shell's ID, or `None` if the character's account was deleted after a later proof.
fn store_character(
    db: &Transaction,
    account_id: &str,
    link: &NewLink,
    proof: u64,
    can_link: bool,
    new: &NewShell,
    now: u64,
) -> rusqlite::Result<Option<String>> {
    let character_id = &new.shell.canonical_character_id;
    let mut event = "restored";
    let own = match known(db, &link.galaxy_id, character_id)? {
        None => {
            let contested: Option<u64> = db
                .query_row(
                    "SELECT proof FROM forgotten_characters
                     WHERE galaxy_id = ?1 AND canonical_character_id = ?2",
                    [&link.galaxy_id, character_id],
                    |row| row.get(0),
                )
                .optional()?;
            let contested = contested.unwrap_or_default();
            if contested > proof {
                return Ok(None);
            }
            event = "linked";
            insert(db, account_id, link, character_id, contested, now)?
        }
        Some(known) if known.account_id == account_id => known,
        Some(known) if known.proof < proof => {
            note_change(db, &known.shell_id, "taken_over", now)?;
            let shell_id = hand_over(db, &known, account_id, now)?;
            drop_tags_without_characters(db, &known.account_id, &link.galaxy_id)?;
            event = "linked";
            Known {
                shell_id,
                account_id: account_id.to_owned(),
                proof: 0,
                linked_with: 0,
                contested: known.proof,
            }
        }
        Some(known) => {
            contest(db, &known, &link.galaxy_id, proof, now)?;
            return Ok(Some(known.shell_id));
        }
    };
    let shell_id = own.shell_id;
    if proof < own.contested {
        return Ok(Some(shell_id));
    }
    if let Some(subject) = &link.subject {
        db.execute(
            "INSERT OR REPLACE INTO game_accounts (shell_id, proof, subject, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![shell_id, proof, subject, now + PROOF_SECS],
        )?;
    }
    if proof > own.proof {
        db.execute(
            "UPDATE shells SET name = ?2, title = ?3, origin_guild_id = ?4, shell = ?5,
                 confirmed_at = ?6, proof = ?7
             WHERE shell_id = ?1",
            params![
                shell_id,
                new.shell.display_name,
                new.shell.title,
                new.origin_guild_id,
                to_json(&new.shell)?,
                link.proved_at,
                proof,
            ],
        )?;
    }
    if can_link && proof > own.linked_with {
        db.execute(
            "UPDATE shells SET linked_with = ?2 WHERE shell_id = ?1",
            params![shell_id, proof],
        )?;
    }
    settle(db, &shell_id, event, now)?;
    Ok(Some(shell_id))
}

/// A character that nobody has, for the account and not linked yet.
fn insert(
    db: &Transaction,
    account_id: &str,
    link: &NewLink,
    character_id: &str,
    contested: u64,
    now: u64,
) -> rusqlite::Result<Known> {
    let shell_id = random_id();
    db.execute(
        "INSERT INTO shells (shell_id, account_id, galaxy_id, canonical_character_id, name, title,
                             shell, linked_at, confirmed_at, unlinked_at, contested)
         VALUES (?1, ?2, ?3, ?4, '', '', '{}', ?5, ?6, ?5, ?7)",
        params![
            shell_id,
            account_id,
            link.galaxy_id,
            character_id,
            now,
            link.proved_at,
            contested
        ],
    )?;
    Ok(Known {
        shell_id,
        account_id: account_id.to_owned(),
        proof: 0,
        linked_with: 0,
        contested,
    })
}

/// Somebody else's proof arrives after a later one by the account that has the character. In time, it
/// would have moved the character away and the later one back, so what the account chose, what it
/// joined and which game account it had before that proof do not count any more.
fn contest(
    db: &Transaction,
    known: &Known,
    galaxy_id: &str,
    proof: u64,
    now: u64,
) -> rusqlite::Result<()> {
    if proof <= known.contested {
        return Ok(());
    }
    let since = params![known.shell_id, proof];
    db.execute(
        "DELETE FROM memberships WHERE shell_id = ?1 AND choice < ?2",
        since,
    )?;
    db.execute(
        "DELETE FROM game_accounts WHERE shell_id = ?1 AND proof < ?2",
        since,
    )?;
    db.execute(
        "UPDATE shells SET contested = ?2, public = iif(choice < ?2, 0, public)
         WHERE shell_id = ?1",
        since,
    )?;
    settle(db, &known.shell_id, "restored", now)?;
    drop_tags_without_characters(db, &known.account_id, galaxy_id)
}

fn to_json(value: &impl serde::Serialize) -> rusqlite::Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))
}

/// Moves a character to another account, hidden and not linked yet, with the records that its galaxy
/// signed. Everything gets a new ID, so no address that the earlier account gave out leads to the new
/// one, and what the earlier account joined with the character stays behind.
fn hand_over(
    db: &Transaction,
    known: &Known,
    account_id: &str,
    now: u64,
) -> rusqlite::Result<String> {
    let shell_id = &known.shell_id;
    db.execute("DELETE FROM memberships WHERE shell_id = ?1", [shell_id])?;
    db.execute("DELETE FROM game_accounts WHERE shell_id = ?1", [shell_id])?;
    let new_id = random_id();
    db.execute(
        "UPDATE shells SET shell_id = ?2, account_id = ?3, public = 0, unlinked_at = ?4,
             linked_at = ?4, contested = proof, proof = 0, linked_with = 0, choice = 0,
             seq = (SELECT max(seq) + 1 FROM shells)
         WHERE shell_id = ?1",
        params![shell_id, new_id, account_id, now],
    )?;
    let entries: Vec<String> = db
        .prepare("SELECT entry_id FROM attestations WHERE shell_id = ?1")?
        .query_map([&new_id], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for entry_id in entries {
        db.execute(
            "UPDATE attestations SET entry_id = ?2 WHERE entry_id = ?1",
            [entry_id, random_id()],
        )?;
    }
    Ok(new_id)
}

/// Forgets what linked the characters of an account in a galaxy, or one of them. Whether that unlinks
/// any.
fn unlink(
    db: &Transaction,
    account_id: &str,
    galaxy_id: &str,
    shell_id: Option<&str>,
    now: u64,
) -> rusqlite::Result<bool> {
    let shells: Vec<(String, bool)> = db
        .prepare(
            "UPDATE shells SET linked_with = 0
             WHERE account_id = ?1 AND galaxy_id = ?2 AND shell_id = ifnull(?3, shell_id)
             RETURNING shell_id, unlinked_at IS NULL",
        )?
        .query_map(params![account_id, galaxy_id, shell_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    for (shell_id, _) in &shells {
        settle(db, shell_id, "restored", now)?;
    }
    drop_tags_without_characters(db, account_id, galaxy_id)?;
    Ok(shells.iter().any(|(_, was_linked)| *was_linked))
}

/// Tells the account that has the character now what happens to it.
fn note_change(db: &Transaction, shell_id: &str, event: &str, now: u64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO link_events (account_id, galaxy_id, canonical_character_id, name, event, at)
         SELECT account_id, galaxy_id, canonical_character_id, name, ?2, ?3
         FROM shells WHERE shell_id = ?1",
        params![shell_id, event, now],
    )?;
    Ok(())
}

/// A galaxy's own interests are for players with a character there.
fn drop_tags_without_characters(
    db: &Transaction,
    account_id: &str,
    galaxy_id: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM passport_tags
         WHERE account_id = ?1 AND galaxy_id = ?2 AND NOT EXISTS (
             SELECT 1 FROM shells
             WHERE account_id = ?1 AND galaxy_id = ?2 AND unlinked_at IS NULL
         )",
        [account_id, galaxy_id],
    )?;
    Ok(())
}

/// Keeps the highest revision of a record. One that the galaxy has moved to another character gets
/// a new entry ID, so the old address does not lead to the new owner.
fn save_attestation(
    db: &Transaction,
    shell_id: &str,
    new: &NewAttestation,
) -> rusqlite::Result<()> {
    let record = &new.opened.record;
    let known: Option<(String, String, u32)> = db
        .query_row(
            "SELECT entry_id, shell_id, revision FROM attestations
             WHERE galaxy_id = ?1 AND record_id = ?2",
            [&record.origin_galaxy_id, &record.record_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let entry_id = match known {
        Some((_, _, revision)) if revision >= record.revision => return Ok(()),
        Some((entry_id, holder, _)) if holder == shell_id => entry_id,
        _ => random_id(),
    };
    db.execute(
        "INSERT INTO attestations (entry_id, shell_id, galaxy_id, record_id, revision, title,
                                   occurred, signed, public_key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (galaxy_id, record_id) DO UPDATE SET
             entry_id = excluded.entry_id, shell_id = excluded.shell_id,
             revision = excluded.revision, title = excluded.title, occurred = excluded.occurred,
             signed = excluded.signed, public_key = excluded.public_key",
        params![
            entry_id,
            shell_id,
            record.origin_galaxy_id,
            record.record_id,
            record.revision,
            record.title,
            record.when,
            new.signed,
            encode_public_key(&new.opened.key),
        ],
    )?;
    Ok(())
}
