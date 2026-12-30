-- Interests on a Passport, the choice to be found by them, and codes for a lost sign-in key.

-- Being found is off for everyone who has not asked for it, also for those who are here already.
ALTER TABLE accounts ADD COLUMN discoverable INTEGER NOT NULL DEFAULT 0;

-- `galaxy_id` is set for a galaxy's own tag. Only a player with a link to that galaxy has one, and it
-- goes with the last such link.
CREATE TABLE passport_tags (
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    pos        INTEGER NOT NULL,
    tag_id     TEXT NOT NULL,
    galaxy_id  TEXT,
    PRIMARY KEY (account_id, tag_id)
) STRICT;
CREATE INDEX passport_tags_by_tag ON passport_tags (tag_id, account_id);

-- Every public read starts here. A galaxy's own tag says that its player is on that galaxy, so it is
-- public only while one of their characters there is.
CREATE VIEW public_passport_tags AS
    SELECT * FROM passport_tags t
    WHERE t.galaxy_id IS NULL
       OR EXISTS (
           SELECT 1 FROM public_shells s
           WHERE s.account_id = t.account_id AND s.galaxy_id = t.galaxy_id
       );

-- People who agreed to be found and show a character to be found with.
CREATE VIEW discoverable_accounts AS
    SELECT * FROM public_accounts a
    WHERE a.discoverable = 1
      AND EXISTS (SELECT 1 FROM public_shells s WHERE s.account_id = a.account_id);
CREATE INDEX accounts_by_discoverable ON accounts (handle) WHERE discoverable = 1;

-- `code_hash` is the SHA-256 of 100 random bits. A code is shown once, is not kept, and its row goes
-- when it is used.
CREATE TABLE recovery_codes (
    code_hash  BLOB PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX recovery_codes_by_account ON recovery_codes (account_id);
