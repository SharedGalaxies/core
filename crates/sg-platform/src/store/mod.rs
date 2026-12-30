//! Storage behind one repository trait for each subject. Handlers never see SQL, and public and owner reads are
//! different methods.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, Transaction, TransactionBehavior};
use sg_platform_api::StoreError;

use crate::app::Clock;

mod accounts;
mod creators;
mod directory;
mod identities;
mod legacy;
mod links;
mod passports;
mod spaces;

pub use accounts::{
    AccountStore, EditProfileOutcome, HiddenKind, NewSession, PeopleFilter, Profile, ProfileEdit,
    SessionAccount, MAX_SELF_HISTORY,
};
pub use creators::{CreatorStore, SavedSpace, SpaceRefusal, Start, MAX_SPACES};
pub use directory::DirectoryStore;
pub use identities::{
    AttachOutcome, CreateOutcome, DetachOutcome, HeldSignUp, Identity, IdentityStore, NewAccount,
    OwnIdentity, ProviderRef, SignInAttempt, SignInOutcome,
};
pub use links::{
    Asked, CodeState, KeepCodeOutcome, LinkAttempt, LinkCode, LinkOutcome, LinkStore,
    NewAttestation, NewLink, NewShell,
};
pub use passports::{AccountExport, OwnedShell};
pub use spaces::{Choice, PolicySnapshot, SpaceStore};

/// Applied in order and counted in `PRAGMA user_version`. Never change one that has been released.
const MIGRATIONS: [&str; 10] = [
    include_str!("../../migrations/0001_accounts.sql"),
    include_str!("../../migrations/0002_directory.sql"),
    include_str!("../../migrations/0003_spaces.sql"),
    include_str!("../../migrations/0004_names_and_replay.sql"),
    include_str!("../../migrations/0005_immutable_identities.sql"),
    include_str!("../../migrations/0006_people_and_recovery.sql"),
    include_str!("../../migrations/0007_requirements_and_policies.sql"),
    include_str!("../../migrations/0008_creator_spaces.sql"),
    include_str!("../../migrations/0009_unified_names.sql"),
    include_str!("../../migrations/0010_identities_and_link_codes.sql"),
];

/// Upgrade path for interim version 4 databases that already contain `scheduler_bindings`.
const MIGRATION_0005_FROM_INTERIM_V4: &str =
    include_str!("../../migrations/0005_immutable_identities_from_r3.sql");

/// Everything the Platform keeps.
pub trait Store:
    AccountStore + IdentityStore + LinkStore + DirectoryStore + SpaceStore + CreatorStore
{
}

impl<T> Store for T where
    T: AccountStore + IdentityStore + LinkStore + DirectoryStore + SpaceStore + CreatorStore
{
}

/// All repositories in one SQLite database. Each method is one transaction, and a write is on
/// disk when its method returns.
pub struct SqliteStore {
    connection: Mutex<Connection>,
    /// For reads whose trait gives them no time.
    clock: Clock,
}

impl SqliteStore {
    /// Tells the time by `clock` instead of the system's.
    pub fn with_clock(self, clock: Clock) -> Self {
        Self { clock, ..self }
    }

    /// Opens or creates the file, which only this user can read, and brings it up to date.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        // SQLite gives its `-wal` and `-shm` files the permissions of the database.
        crate::config::private_file()
            .append(true)
            .create(true)
            .open(path)
            .map_err(|error| StoreError(format!("cannot open {}: {error}", path.display())))?;
        let connection = Connection::open(path).map_err(sql)?;
        let mode: String = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(sql)?;
        if mode != "wal" {
            return Err(StoreError(format!("no WAL journal, but `{mode}`")));
        }
        Self::prepare(connection)
    }

    /// A store that is gone when dropped.
    pub fn in_memory() -> Result<Self, StoreError> {
        Self::prepare(Connection::open_in_memory().map_err(sql)?)
    }

    fn prepare(mut connection: Connection) -> Result<Self, StoreError> {
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(sql)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(sql)?;
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(sql)?;
        migrate(&mut connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
            clock: Clock::system(),
        })
    }

    /// Runs `work` in one transaction that sees one state of the database.
    fn read<T>(
        &self,
        work: impl FnOnce(&Transaction) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        self.transaction(TransactionBehavior::Deferred, work)
    }

    /// Runs `work` in one transaction. If it fails, nothing was written.
    fn write<T>(
        &self,
        work: impl FnOnce(&Transaction) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        self.transaction(TransactionBehavior::Immediate, work)
    }

    fn transaction<T>(
        &self,
        behavior: TransactionBehavior,
        work: impl FnOnce(&Transaction) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let mut connection = self.lock();
        let transaction = connection
            .transaction_with_behavior(behavior)
            .map_err(sql)?;
        let value = work(&transaction).map_err(sql)?;
        transaction.commit().map_err(sql)?;
        Ok(value)
    }

    /// A panic in `work` rolls its transaction back, so the connection stays usable.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn migrate(connection: &mut Connection) -> Result<(), StoreError> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let applied: usize = transaction
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(sql)?;
    let Some(missing) = MIGRATIONS.get(applied..) else {
        return Err(StoreError(format!(
            "the database has version {applied}, and this program knows only {}",
            MIGRATIONS.len()
        )));
    };
    for (offset, migration) in missing.iter().enumerate() {
        let step = applied + offset + 1;
        if step == 5 && applied == 4 && table_exists(&transaction, "scheduler_bindings")? {
            transaction
                .execute_batch(MIGRATION_0005_FROM_INTERIM_V4)
                .map_err(sql)?;
        } else {
            transaction.execute_batch(migration).map_err(sql)?;
        }
        if step == 7 {
            legacy::carry_declarations(&transaction).map_err(sql)?;
        }
        if step == 9 {
            legacy::rename_requirements(&transaction)?;
        }
    }
    transaction
        .pragma_update(None, "user_version", MIGRATIONS.len())
        .map_err(sql)?;
    transaction.commit().map_err(sql)
}

fn table_exists(transaction: &Transaction, name: &str) -> Result<bool, StoreError> {
    transaction
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .map_err(sql)
}

fn sql(error: rusqlite::Error) -> StoreError {
    StoreError(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_is_on_disk_when_it_is_answered() {
        let path = std::env::temp_dir().join(format!("sg-{}.sqlite", crate::auth::random_id()));
        let store = SqliteStore::open(&path).unwrap();
        let pragma = |name: &str| -> String {
            let query = format!("SELECT CAST({name} AS TEXT) FROM pragma_{name}");
            store
                .read(|db| db.query_row(&query, [], |row| row.get(0)))
                .unwrap()
        };
        assert_eq!(pragma("journal_mode"), "wal");
        assert_eq!(pragma("synchronous"), "2"); // FULL
        assert_eq!(pragma("foreign_keys"), "1");
        drop(store);
        // Opening it again applies no migration twice.
        SqliteStore::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_database_from_a_newer_program_is_refused() {
        let connection = Connection::open_in_memory().unwrap();
        connection.pragma_update(None, "user_version", 99).unwrap();
        assert!(SqliteStore::prepare(connection).is_err());
    }

    #[test]
    fn the_store_survives_a_panic_in_a_transaction() {
        let store = SqliteStore::in_memory().unwrap();
        let hide = "INSERT INTO hidden_items VALUES ('story', 's1')";
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.write(|db| {
                db.execute(hide, [])?;
                panic!("on purpose");
                #[allow(unreachable_code)]
                Ok(())
            })
        }));
        assert!(panicked.is_err());
        let rows: u32 = store
            .read(|db| db.query_row("SELECT count(*) FROM hidden_items", [], |row| row.get(0)))
            .unwrap();
        assert_eq!(rows, 0);
        store.write(|db| db.execute(hide, [])).unwrap();
    }
}
