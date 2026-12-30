-- Sign-in Methods of any provider in the place of sign-in keys and recovery codes, codes that link a
-- character from inside the game, and characters that outlive being unlinked.

DROP TABLE recovery_codes;
DROP TABLE sign_in_keys;

-- How players prove that an account is theirs. `provider_kind` says which code checks it,
-- `provider_id` which of its providers it is, and `subject` is that provider's own ID for the person.
-- `credential` holds what the check needs, if anything, in a form that only that code reads.
CREATE TABLE identity_links (
    identity_id    TEXT NOT NULL UNIQUE,
    provider_kind  TEXT NOT NULL,
    provider_id    TEXT NOT NULL,
    subject        TEXT NOT NULL,
    account_id     TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    label          TEXT NOT NULL DEFAULT '', -- how the owner recognises it
    verified_email TEXT,
    credential     TEXT NOT NULL DEFAULT '',
    created_at     INTEGER NOT NULL,
    last_used_at   INTEGER NOT NULL,
    PRIMARY KEY (provider_kind, provider_id, subject)
) STRICT;
CREATE INDEX identity_links_by_account ON identity_links (account_id);

-- A sign-in that a browser started and has not finished. `state_hash` is of what has to come back:
-- an OAuth state, a passkey challenge or the code in a mail. With a session, it attaches a method to
-- that session's account. `payload` is what the provider's code needs at the end.
CREATE TABLE sign_in_attempts (
    browser_hash  BLOB PRIMARY KEY,
    state_hash    BLOB NOT NULL,
    session_hash  BLOB REFERENCES sessions ON DELETE CASCADE,
    provider_kind TEXT NOT NULL,
    provider_id   TEXT NOT NULL,
    payload       TEXT NOT NULL,
    started       INTEGER NOT NULL, -- its number
    misses        INTEGER NOT NULL DEFAULT 0,
    expires_at    INTEGER NOT NULL
) STRICT;
CREATE INDEX sign_in_attempts_by_session ON sign_in_attempts (session_hash);

-- Somebody who proved who they are, has no account yet and is choosing a handle. `characters` is the
-- answer of the Origin Galaxy they came from, as JSON.
CREATE TABLE held_sign_ups (
    browser_hash   BLOB PRIMARY KEY,
    held_id        TEXT NOT NULL, -- what the page that shows it calls it
    provider_kind  TEXT NOT NULL,
    provider_id    TEXT NOT NULL,
    subject        TEXT NOT NULL,
    label          TEXT NOT NULL,
    verified_email TEXT,
    credential     TEXT NOT NULL,
    characters     TEXT,
    proof          INTEGER, -- its number, if there are characters
    proved_at      INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL
) STRICT;

-- One per session, and it ends with it. Without a `galaxy_id`, any galaxy can take it. A code that was
-- used stays until it would have ended, so that its owner's page can tell.
CREATE TABLE link_codes (
    code_hash    BLOB PRIMARY KEY,
    code_id      TEXT NOT NULL UNIQUE,
    session_hash BLOB NOT NULL UNIQUE REFERENCES sessions ON DELETE CASCADE,
    galaxy_id    TEXT,
    linked_name  TEXT, -- of the character that it was used for
    expires_at   INTEGER NOT NULL
) STRICT;

-- Numbers what decides who has which character, in the order in which it happens, which a clock of
-- whole seconds that can be set back does not: links and sign-ins as they start, proofs as a galaxy is
-- asked or a code is entered, and unlinks. Answers can arrive in any order and lead to the same end.
CREATE TABLE order_counter (
    only_row INTEGER PRIMARY KEY CHECK (only_row = 1),
    last     INTEGER NOT NULL
) STRICT;
INSERT INTO order_counter VALUES (1, 1); -- the links from before count as the first

-- The last time that an account unlinked anything of a galaxy. What it started before links nothing
-- of that galaxy any more.
CREATE TABLE unlinks (
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    galaxy_id  TEXT NOT NULL,
    number     INTEGER NOT NULL,
    PRIMARY KEY (account_id, galaxy_id)
) STRICT;

-- What a game account said on the galaxy's website that it shares: the IDs of its characters, as a
-- JSON list. Whatever it left out is unlinked, unless it was linked with a later proof. Each stays for
-- as long as an earlier proof can still arrive, and its effect stays after that.
CREATE TABLE selections (
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    galaxy_id  TEXT NOT NULL,
    subject    TEXT NOT NULL,
    proof      INTEGER NOT NULL,
    shared     TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (account_id, galaxy_id, subject, proof)
) STRICT;

-- The last proof for a character whose account was deleted, for as long as an earlier one can still
-- arrive.
CREATE TABLE forgotten_characters (
    galaxy_id              TEXT NOT NULL,
    canonical_character_id TEXT NOT NULL,
    proof                  INTEGER NOT NULL,
    expires_at             INTEGER NOT NULL,
    PRIMARY KEY (galaxy_id, canonical_character_id)
) STRICT;

DROP TABLE link_consents;
DELETE FROM link_attempts;
ALTER TABLE link_attempts RENAME COLUMN number TO started;

-- What happened to an account's own links. It never names another account.
CREATE TABLE link_events (
    seq                    INTEGER PRIMARY KEY,
    account_id             TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    galaxy_id              TEXT NOT NULL,
    canonical_character_id TEXT NOT NULL,
    name                   TEXT NOT NULL,
    event                  TEXT NOT NULL, -- linked, unlinked, restored or taken_over
    at                     INTEGER NOT NULL
) STRICT;
CREATE INDEX link_events_by_account ON link_events (account_id, seq);

-- A character belongs to an account directly. `links` tied it to one game account, which a code from
-- inside the game does not name. The tables that refer to `shells` are copied and dropped before it,
-- since dropping a table deletes what refers to its rows.
DROP VIEW discoverable_accounts;
DROP VIEW public_passport_tags;
DROP VIEW public_shells;

-- There is one row for each character of a galaxy, so it has one account at most. `unlinked_at` hides
-- it and keeps the rest. `confirmed_at` is when its galaxy last vouched for the player.
--
-- The other numbers are of proofs too. `proof` is the last one, and its account has the character.
-- `linked_with` is the last one that could link it, which one that was started before an unlink
-- cannot, and 0 once that does not count any more. `contested` is the last one by anybody else: nothing from before it counts for the account
-- that has the character now. `choice` numbers when that account last chose whether to show it.
CREATE TABLE new_shells (
    seq                    INTEGER PRIMARY KEY,
    shell_id               TEXT NOT NULL UNIQUE,
    account_id             TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    galaxy_id              TEXT NOT NULL,
    canonical_character_id TEXT NOT NULL,
    name                   TEXT NOT NULL,
    title                  TEXT NOT NULL,
    origin_guild_id        TEXT,
    shell                  TEXT NOT NULL, -- the whole CharacterShell as JSON
    public                 INTEGER NOT NULL DEFAULT 0,
    linked_at              INTEGER NOT NULL,
    confirmed_at           INTEGER NOT NULL,
    unlinked_at            INTEGER,
    proof                  INTEGER NOT NULL DEFAULT 0,
    linked_with            INTEGER NOT NULL DEFAULT 0,
    contested              INTEGER NOT NULL DEFAULT 0,
    choice                 INTEGER NOT NULL DEFAULT 0,
    UNIQUE (galaxy_id, canonical_character_id)
) STRICT;
INSERT INTO new_shells
    SELECT s.seq, s.shell_id, l.account_id, s.galaxy_id, s.canonical_character_id, s.name, s.title,
           s.origin_guild_id, s.shell, s.public, l.linked_at, l.refreshed_at, NULL, 1, 1, 0, 1
    FROM shells s JOIN links l ON l.link_id = s.link_id;

-- Which game account had a character as of which proof, whenever the galaxy said so. A character can
-- move to another one. The last stays, and the others for as long as a selection can need them.
CREATE TABLE game_accounts (
    shell_id   TEXT NOT NULL REFERENCES new_shells (shell_id) ON UPDATE CASCADE ON DELETE CASCADE,
    proof      INTEGER NOT NULL,
    subject    TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (shell_id, proof)
) STRICT;
INSERT INTO game_accounts
    SELECT s.shell_id, 1, l.subject, 0 FROM shells s JOIN links l ON l.link_id = s.link_id;

-- `signed` is what the galaxy sent, unchanged, and `public_key` verified it. A record is about the
-- character and goes with it to whoever holds that.
CREATE TABLE new_attestations (
    seq         INTEGER PRIMARY KEY,
    entry_id    TEXT NOT NULL UNIQUE,
    shell_id    TEXT NOT NULL REFERENCES new_shells (shell_id) ON UPDATE CASCADE ON DELETE CASCADE,
    galaxy_id   TEXT NOT NULL,
    record_id   TEXT NOT NULL,
    revision    INTEGER NOT NULL,
    title       TEXT NOT NULL,
    occurred    TEXT NOT NULL,
    signed      TEXT NOT NULL,
    public_key  TEXT NOT NULL,
    UNIQUE (galaxy_id, record_id)
) STRICT;
INSERT INTO new_attestations
    SELECT seq, entry_id, shell_id, galaxy_id, record_id, revision, title, occurred, signed, public_key
    FROM attestations;

CREATE TABLE new_memberships (
    seq          INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id   TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    listing_slug TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    shell_id     TEXT REFERENCES new_shells (shell_id) ON DELETE CASCADE,
    on_roster    INTEGER NOT NULL DEFAULT 0,
    on_passport  INTEGER NOT NULL DEFAULT 0,
    choice       INTEGER NOT NULL DEFAULT 0, -- numbers when the player last chose this
    UNIQUE (account_id, listing_slug)
) STRICT;
INSERT INTO new_memberships
    SELECT seq, account_id, listing_slug, shell_id, on_roster, on_passport, 1 FROM memberships;

DROP TABLE memberships;
DROP TABLE attestations;
DROP TABLE shells;
DROP TABLE links;
ALTER TABLE new_shells RENAME TO shells;
ALTER TABLE new_attestations RENAME TO attestations;
ALTER TABLE new_memberships RENAME TO memberships;
CREATE INDEX shells_by_account ON shells (account_id, galaxy_id);
CREATE INDEX attestations_by_shell ON attestations (shell_id);
CREATE INDEX memberships_by_listing ON memberships (listing_slug, on_roster);
CREATE INDEX memberships_by_shell ON memberships (shell_id);

-- Which selections left out which characters. A selection is about what its game account had then, which
-- is what the galaxy had last said before it. What it says later does not change what was meant.
CREATE VIEW left_out AS
    SELECT c.shell_id, s.proof, s.expires_at
    FROM shells c JOIN selections s USING (account_id, galaxy_id)
    WHERE c.canonical_character_id NOT IN (SELECT value FROM json_each(s.shared))
      AND s.subject = (
          SELECT g.subject FROM game_accounts g
          WHERE g.shell_id = c.shell_id AND g.proof < s.proof ORDER BY g.proof DESC LIMIT 1
      );

-- Every public read of a character starts here, so none can forget to leave one out.
CREATE VIEW public_shells AS
    SELECT * FROM shells WHERE public = 1 AND unlinked_at IS NULL;

CREATE VIEW public_passport_tags AS
    SELECT * FROM passport_tags t
    WHERE t.galaxy_id IS NULL
       OR EXISTS (
           SELECT 1 FROM public_shells s
           WHERE s.account_id = t.account_id AND s.galaxy_id = t.galaxy_id
       );

CREATE VIEW discoverable_accounts AS
    SELECT * FROM public_accounts a
    WHERE a.discoverable = 1
      AND EXISTS (SELECT 1 FROM public_shells s WHERE s.account_id = a.account_id);

-- A galaxy's own tag is for players with a character there.
DELETE FROM passport_tags
    WHERE galaxy_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM shells s
        WHERE s.account_id = passport_tags.account_id AND s.galaxy_id = passport_tags.galaxy_id
    );
