//! Sign-in Methods, and what happens between starting to sign in and having a session.
//!
//! Nothing here knows how any provider proves who somebody is. Callers check that first and pass on
//! the [`Identity`] that was proved.

use rusqlite::{params, OptionalExtension, Row, Transaction};
use sg_platform_api::StoreError;

use super::accounts::{insert_session, NewSession};
use super::links::{add_characters, NewLink};
use super::SqliteStore;
use crate::auth::{random_id, TokenHash};

/// How often what came back can differ from what was sent out before a new start is needed.
const MAX_MISSES: u32 = 5;

/// One provider that can prove who somebody is, such as `external` and `discord`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRef {
    pub kind: String,
    pub id: String,
}

/// Somebody as one provider knows them. Only code that has just checked the proof makes one.
#[derive(Clone, PartialEq)]
pub struct Identity {
    pub provider: ProviderRef,
    /// The provider's own ID for them, which never changes.
    pub subject: String,
    /// How they recognise it among their methods.
    pub label: String,
    pub verified_email: Option<String>,
    /// What the next check needs, in a form that only the provider's code reads.
    pub credential: String,
}

/// An [`Identity`] that belongs to an account, as its owner sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnIdentity {
    pub identity_id: String,
    pub provider: ProviderRef,
    pub subject: String,
    pub label: String,
    pub created_at: u64,
    pub last_used_at: u64,
}

/// A sign-in that a browser started. Whatever comes back must come to the same browser.
#[derive(Clone)]
pub struct SignInAttempt {
    pub browser: TokenHash,
    /// Of what has to come back: an OAuth state, a passkey challenge or the code in a mail.
    pub state: TokenHash,
    /// Set if this attaches a method to the account of that session.
    pub session: Option<TokenHash>,
    pub provider: ProviderRef,
    pub payload: String,
    /// From [`super::LinkStore::next_number`].
    pub started: u64,
    pub expires_at_unix: u64,
}

/// Somebody who proved who they are and has no account yet.
#[derive(Clone)]
pub struct HeldSignUp {
    /// What the page that shows it calls it, so that a page never finishes another one.
    pub held_id: String,
    pub identity: Identity,
    /// The answer of the Origin Galaxy they came from, as JSON.
    pub characters: Option<String>,
    /// The number of that answer, from [`super::LinkStore::next_number`].
    pub proof: Option<u64>,
    pub proved_at: u64,
}

pub struct NewAccount {
    pub handle: String,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateOutcome {
    Created,
    HandleTaken,
    /// Nobody proved who they are in this browser, or it was too long ago.
    NothingProved,
    /// The method got an account meanwhile.
    MethodInUse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInOutcome {
    SignedIn,
    /// No account has this method.
    Unknown,
    /// The credential was used at the same time elsewhere.
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachOutcome {
    Attached,
    /// The session has ended.
    SignedOut,
    /// The method belongs to another account. Which one is not said.
    InUse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetachOutcome {
    Detached,
    /// The session has ended.
    SignedOut,
    /// The account has no such method.
    Unknown,
    /// Nothing else would let the player in.
    LastOne,
}

pub trait IdentityStore: Send + Sync {
    /// Remembers an attempt in the place of an earlier one by the same browser.
    fn start_sign_in(&self, attempt: &SignInAttempt, now: u64) -> Result<(), StoreError>;
    /// Hands the browser's attempt out once and forgets it, if `state` is what it waits for. After
    /// a few that are not, it is forgotten as well, so a short code cannot be guessed.
    fn take_sign_in(
        &self,
        browser: &TokenHash,
        state: &TokenHash,
        now: u64,
    ) -> Result<Option<SignInAttempt>, StoreError>;

    /// The credential of an identity that some account has.
    fn credential(
        &self,
        provider: &ProviderRef,
        subject: &str,
    ) -> Result<Option<String>, StoreError>;
    /// Opens a session for the account with this identity, and adds the characters that came with
    /// the proof. `checked_with` is the credential that the proof was checked with, if there is one:
    /// a proof counts only while that is the current one.
    fn sign_in(
        &self,
        identity: &Identity,
        checked_with: Option<&str>,
        link: Option<&NewLink>,
        session: &NewSession,
        now: u64,
    ) -> Result<SignInOutcome, StoreError>;

    /// Keeps a proof for a browser until its player has chosen a handle.
    fn hold_sign_up(
        &self,
        browser: &TokenHash,
        held: &HeldSignUp,
        expires_at: u64,
        now: u64,
    ) -> Result<(), StoreError>;
    fn held_sign_up(&self, browser: &TokenHash, now: u64)
        -> Result<Option<HeldSignUp>, StoreError>;
    /// Creates an account with the held identity as its first method and the characters in `link`,
    /// and signs its player in. If the handle is taken, the proof stays for another try.
    fn create_account(
        &self,
        new: &NewAccount,
        browser: &TokenHash,
        link: Option<&NewLink>,
        session: &NewSession,
        now: u64,
    ) -> Result<CreateOutcome, StoreError>;

    fn own_identities(&self, account_id: &str) -> Result<Vec<OwnIdentity>, StoreError>;
    /// Gives the session's account one more method, and the characters that came with its proof.
    /// One that the account has already is brought up to date, unless its credential is another.
    fn attach_identity(
        &self,
        session: &TokenHash,
        identity: &Identity,
        link: Option<&NewLink>,
        now: u64,
    ) -> Result<AttachOutcome, StoreError>;
    /// Takes a method away if another one of a `usable` provider remains, and closes the account's
    /// other sessions, which that method may have opened.
    fn detach_identity(
        &self,
        session: &TokenHash,
        identity_id: &str,
        usable: &[ProviderRef],
        now: u64,
    ) -> Result<DetachOutcome, StoreError>;
}

impl IdentityStore for SqliteStore {
    fn start_sign_in(&self, attempt: &SignInAttempt, now: u64) -> Result<(), StoreError> {
        self.write(|db| {
            db.execute("DELETE FROM sign_in_attempts WHERE expires_at <= ?1", [now])?;
            db.execute("DELETE FROM held_sign_ups WHERE expires_at <= ?1", [now])?;
            db.execute(
                "DELETE FROM forgotten_characters WHERE expires_at <= ?1",
                [now],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO sign_in_attempts
                     (browser_hash, state_hash, session_hash, provider_kind, provider_id, payload,
                      expires_at, started)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    attempt.browser.as_bytes(),
                    attempt.state.as_bytes(),
                    attempt.session.as_ref().map(TokenHash::as_bytes),
                    attempt.provider.kind,
                    attempt.provider.id,
                    attempt.payload,
                    attempt.expires_at_unix,
                    attempt.started,
                ],
            )?;
            Ok(())
        })
    }

    fn take_sign_in(
        &self,
        browser: &TokenHash,
        state: &TokenHash,
        now: u64,
    ) -> Result<Option<SignInAttempt>, StoreError> {
        self.write(|db| {
            let taken = db
                .query_row(
                    "DELETE FROM sign_in_attempts
                     WHERE browser_hash = ?1 AND state_hash = ?2 AND expires_at > ?3
                     RETURNING session_hash, provider_kind, provider_id, payload, expires_at,
                               started",
                    params![browser.as_bytes(), state.as_bytes(), now],
                    |row| {
                        let session: Option<[u8; 32]> = row.get(0)?;
                        Ok(SignInAttempt {
                            browser: *browser,
                            state: *state,
                            session: session.map(TokenHash::from_bytes),
                            provider: ProviderRef {
                                kind: row.get(1)?,
                                id: row.get(2)?,
                            },
                            payload: row.get(3)?,
                            expires_at_unix: row.get(4)?,
                            started: row.get(5)?,
                        })
                    },
                )
                .optional()?;
            if taken.is_none() {
                db.execute(
                    "UPDATE sign_in_attempts SET misses = misses + 1 WHERE browser_hash = ?1",
                    [browser.as_bytes()],
                )?;
                db.execute(
                    "DELETE FROM sign_in_attempts WHERE browser_hash = ?1 AND misses >= ?2",
                    params![browser.as_bytes(), MAX_MISSES],
                )?;
            }
            Ok(taken)
        })
    }

    fn credential(
        &self,
        provider: &ProviderRef,
        subject: &str,
    ) -> Result<Option<String>, StoreError> {
        self.read(|db| {
            db.query_row(
                "SELECT credential FROM identity_links
                 WHERE provider_kind = ?1 AND provider_id = ?2 AND subject = ?3",
                [&provider.kind, &provider.id, subject],
                |row| row.get(0),
            )
            .optional()
        })
    }

    fn sign_in(
        &self,
        identity: &Identity,
        checked_with: Option<&str>,
        link: Option<&NewLink>,
        session: &NewSession,
        now: u64,
    ) -> Result<SignInOutcome, StoreError> {
        self.write(|db| {
            let Some((account_id, credential)) = owner(db, identity)? else {
                return Ok(SignInOutcome::Unknown);
            };
            if checked_with.is_some_and(|checked_with| checked_with != credential) {
                return Ok(SignInOutcome::Stale);
            }
            refresh(db, identity, now)?;
            if let Some(link) = link {
                add_characters(db, &account_id, link, now)?;
            }
            insert_session(db, &account_id, session, now)?;
            Ok(SignInOutcome::SignedIn)
        })
    }

    fn hold_sign_up(
        &self,
        browser: &TokenHash,
        held: &HeldSignUp,
        expires_at: u64,
        now: u64,
    ) -> Result<(), StoreError> {
        let identity = &held.identity;
        self.write(|db| {
            db.execute("DELETE FROM held_sign_ups WHERE expires_at <= ?1", [now])?;
            db.execute(
                "INSERT OR REPLACE INTO held_sign_ups
                     (browser_hash, provider_kind, provider_id, subject, label, verified_email,
                      credential, characters, proof, proved_at, expires_at, held_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    browser.as_bytes(),
                    identity.provider.kind,
                    identity.provider.id,
                    identity.subject,
                    identity.label,
                    identity.verified_email,
                    identity.credential,
                    held.characters,
                    held.proof,
                    held.proved_at,
                    expires_at,
                    held.held_id,
                ],
            )?;
            Ok(())
        })
    }

    fn held_sign_up(
        &self,
        browser: &TokenHash,
        now: u64,
    ) -> Result<Option<HeldSignUp>, StoreError> {
        self.read(|db| read_held(db, browser, now))
    }

    fn create_account(
        &self,
        new: &NewAccount,
        browser: &TokenHash,
        link: Option<&NewLink>,
        session: &NewSession,
        now: u64,
    ) -> Result<CreateOutcome, StoreError> {
        self.write(|db| {
            let Some(held) = read_held(db, browser, now)? else {
                return Ok(CreateOutcome::NothingProved);
            };
            if owner(db, &held.identity)?.is_some() {
                return Ok(CreateOutcome::MethodInUse);
            }
            let account_id = random_id();
            let created = db.execute(
                "INSERT INTO accounts (account_id, handle, display_name, created_at)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT (handle) DO NOTHING",
                params![account_id, new.handle, new.display_name, now],
            )?;
            if created == 0 {
                return Ok(CreateOutcome::HandleTaken);
            }
            db.execute(
                "DELETE FROM held_sign_ups WHERE browser_hash = ?1",
                [browser.as_bytes()],
            )?;
            insert_identity(db, &account_id, &held.identity, now)?;
            if let Some(link) = link {
                add_characters(db, &account_id, link, now)?;
            }
            insert_session(db, &account_id, session, now)?;
            Ok(CreateOutcome::Created)
        })
    }

    fn own_identities(&self, account_id: &str) -> Result<Vec<OwnIdentity>, StoreError> {
        self.read(|db| own_identities(db, account_id))
    }

    fn attach_identity(
        &self,
        session: &TokenHash,
        identity: &Identity,
        link: Option<&NewLink>,
        now: u64,
    ) -> Result<AttachOutcome, StoreError> {
        self.write(|db| {
            let Some(account_id) = account_of(db, session, now)? else {
                return Ok(AttachOutcome::SignedOut);
            };
            match owner(db, identity)? {
                Some((owner, credential))
                    if owner != account_id || credential != identity.credential =>
                {
                    return Ok(AttachOutcome::InUse)
                }
                Some(_) => refresh(db, identity, now)?,
                None => insert_identity(db, &account_id, identity, now)?,
            }
            if let Some(link) = link {
                add_characters(db, &account_id, link, now)?;
            }
            Ok(AttachOutcome::Attached)
        })
    }

    fn detach_identity(
        &self,
        session: &TokenHash,
        identity_id: &str,
        usable: &[ProviderRef],
        now: u64,
    ) -> Result<DetachOutcome, StoreError> {
        self.write(|db| {
            let Some(account_id) = account_of(db, session, now)? else {
                return Ok(DetachOutcome::SignedOut);
            };
            let identities = own_identities(db, &account_id)?;
            if !identities.iter().any(|own| own.identity_id == identity_id) {
                return Ok(DetachOutcome::Unknown);
            }
            let another = identities
                .iter()
                .any(|own| own.identity_id != identity_id && usable.contains(&own.provider));
            if !another {
                return Ok(DetachOutcome::LastOne);
            }
            db.execute(
                "DELETE FROM identity_links WHERE identity_id = ?1 AND account_id = ?2",
                [identity_id, &account_id],
            )?;
            db.execute(
                "DELETE FROM sessions WHERE account_id = ?1 AND token_hash != ?2",
                params![account_id, session.as_bytes()],
            )?;
            Ok(DetachOutcome::Detached)
        })
    }
}

/// The account that is signed in with this session.
pub(super) fn account_of(
    db: &Transaction,
    session: &TokenHash,
    now: u64,
) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT account_id FROM sessions WHERE token_hash = ?1 AND expires_at > ?2",
        params![session.as_bytes(), now],
        |row| row.get(0),
    )
    .optional()
}

/// The account that has this identity, and the credential kept with it.
fn owner(db: &Transaction, identity: &Identity) -> rusqlite::Result<Option<(String, String)>> {
    db.query_row(
        "SELECT account_id, credential FROM identity_links
         WHERE provider_kind = ?1 AND provider_id = ?2 AND subject = ?3",
        [
            &identity.provider.kind,
            &identity.provider.id,
            &identity.subject,
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

fn insert_identity(
    db: &Transaction,
    account_id: &str,
    identity: &Identity,
    now: u64,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO identity_links (identity_id, provider_kind, provider_id, subject, account_id,
                                     label, verified_email, credential, created_at, last_used_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            random_id(),
            identity.provider.kind,
            identity.provider.id,
            identity.subject,
            account_id,
            identity.label,
            identity.verified_email,
            identity.credential,
            now,
        ],
    )?;
    Ok(())
}

/// Takes over what the provider said this time.
fn refresh(db: &Transaction, identity: &Identity, now: u64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE identity_links
         SET label = ?4, verified_email = ?5, credential = ?6, last_used_at = ?7
         WHERE provider_kind = ?1 AND provider_id = ?2 AND subject = ?3",
        params![
            identity.provider.kind,
            identity.provider.id,
            identity.subject,
            identity.label,
            identity.verified_email,
            identity.credential,
            now,
        ],
    )?;
    Ok(())
}

fn read_held(
    db: &Transaction,
    browser: &TokenHash,
    now: u64,
) -> rusqlite::Result<Option<HeldSignUp>> {
    db.query_row(
        "SELECT * FROM held_sign_ups WHERE browser_hash = ?1 AND expires_at > ?2",
        params![browser.as_bytes(), now],
        |row| {
            Ok(HeldSignUp {
                held_id: row.get("held_id")?,
                identity: Identity {
                    provider: provider(row)?,
                    subject: row.get("subject")?,
                    label: row.get("label")?,
                    verified_email: row.get("verified_email")?,
                    credential: row.get("credential")?,
                },
                characters: row.get("characters")?,
                proof: row.get("proof")?,
                proved_at: row.get("proved_at")?,
            })
        },
    )
    .optional()
}

pub(super) fn own_identities(
    db: &Transaction,
    account_id: &str,
) -> rusqlite::Result<Vec<OwnIdentity>> {
    db.prepare("SELECT * FROM identity_links WHERE account_id = ?1 ORDER BY created_at, rowid")?
        .query_map([account_id], |row| {
            Ok(OwnIdentity {
                identity_id: row.get("identity_id")?,
                provider: provider(row)?,
                subject: row.get("subject")?,
                label: row.get("label")?,
                created_at: row.get("created_at")?,
                last_used_at: row.get("last_used_at")?,
            })
        })?
        .collect()
}

fn provider(row: &Row) -> rusqlite::Result<ProviderRef> {
    Ok(ProviderRef {
        kind: row.get("provider_kind")?,
        id: row.get("provider_id")?,
    })
}
