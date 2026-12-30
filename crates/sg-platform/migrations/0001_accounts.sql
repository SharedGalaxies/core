-- Accounts, links to Origin Galaxies, Character Shells and history.

CREATE TABLE accounts (
    account_id   TEXT PRIMARY KEY,
    handle       TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    role         TEXT NOT NULL DEFAULT '',
    tagline      TEXT NOT NULL DEFAULT '',
    plays_as     TEXT NOT NULL DEFAULT '[]', -- JSON array of strings
    around       TEXT NOT NULL DEFAULT '',
    published    INTEGER NOT NULL DEFAULT 0,
    show_hosted  INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL
) STRICT;

-- `secret_hash` is the SHA-256 of 160 random bits. The key itself is shown once and not kept.
CREATE TABLE sign_in_keys (
    secret_hash BLOB PRIMARY KEY,
    account_id  TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    created_at  INTEGER NOT NULL
) STRICT;
CREATE INDEX sign_in_keys_by_account ON sign_in_keys (account_id);

CREATE TABLE sessions (
    token_hash BLOB PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
) STRICT;
CREATE INDEX sessions_by_account ON sessions (account_id);

-- A link that a player started and the galaxy has not answered. One per session and galaxy.
CREATE TABLE link_attempts (
    state_hash   BLOB PRIMARY KEY,
    session_hash BLOB NOT NULL REFERENCES sessions ON DELETE CASCADE,
    galaxy_id    TEXT NOT NULL,
    verifier     TEXT NOT NULL,
    expires_at   INTEGER NOT NULL,
    UNIQUE (session_hash, galaxy_id)
) STRICT;

CREATE TABLE links (
    link_id      TEXT PRIMARY KEY,
    account_id   TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    galaxy_id    TEXT NOT NULL,
    subject      TEXT NOT NULL,
    linked_at    INTEGER NOT NULL,
    refreshed_at INTEGER NOT NULL,
    UNIQUE (galaxy_id, subject)
) STRICT;
CREATE INDEX links_by_account ON links (account_id);

-- `seq` orders a player's characters. It never leaves the database.
CREATE TABLE shells (
    seq                    INTEGER PRIMARY KEY,
    shell_id               TEXT NOT NULL UNIQUE,
    link_id                TEXT NOT NULL REFERENCES links ON DELETE CASCADE,
    galaxy_id              TEXT NOT NULL,
    canonical_character_id TEXT NOT NULL,
    name                   TEXT NOT NULL,
    title                  TEXT NOT NULL,
    origin_guild_id        TEXT,
    shell                  TEXT NOT NULL, -- the whole CharacterShell as JSON
    public                 INTEGER NOT NULL DEFAULT 0,
    UNIQUE (galaxy_id, canonical_character_id)
) STRICT;
CREATE INDEX shells_by_link ON shells (link_id);

-- `signed` is what the galaxy sent, unchanged, and `public_key` verified it.
CREATE TABLE attestations (
    seq         INTEGER PRIMARY KEY,
    entry_id    TEXT NOT NULL UNIQUE,
    shell_id    TEXT NOT NULL REFERENCES shells (shell_id) ON DELETE CASCADE,
    galaxy_id   TEXT NOT NULL,
    record_id   TEXT NOT NULL,
    revision    INTEGER NOT NULL,
    title       TEXT NOT NULL,
    occurred    TEXT NOT NULL,
    signed      TEXT NOT NULL,
    public_key  TEXT NOT NULL,
    UNIQUE (galaxy_id, record_id)
) STRICT;
CREATE INDEX attestations_by_shell ON attestations (shell_id);

CREATE TABLE self_history (
    seq        INTEGER PRIMARY KEY,
    entry_id   TEXT NOT NULL UNIQUE,
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    title      TEXT NOT NULL,
    occurred   TEXT NOT NULL
) STRICT;
CREATE INDEX self_history_by_account ON self_history (account_id);

-- What the operator removed from public reads. `kind` is passport, listing, story or event, and a
-- passport's `id` is its handle.
CREATE TABLE hidden_items (
    kind TEXT NOT NULL,
    id   TEXT NOT NULL,
    PRIMARY KEY (kind, id)
) STRICT;

-- Every public read starts from these two views, so none can forget to leave something out.
CREATE VIEW public_accounts AS
    SELECT * FROM accounts
    WHERE published = 1
      AND NOT EXISTS (
          SELECT 1 FROM hidden_items WHERE kind = 'passport' AND id = accounts.handle
      );

CREATE VIEW public_shells AS
    SELECT shells.*, links.account_id
    FROM shells JOIN links ON links.link_id = shells.link_id
    WHERE shells.public = 1;
