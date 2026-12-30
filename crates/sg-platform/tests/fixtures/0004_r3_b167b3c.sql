-- Names that nobody can take over, the order of link consents, heartbeat watermarks, when a reminder
-- was set, and stories and tags in the order of the feed.

-- A slug outlives its listing in links, open reply forms and `platform.toml`. It is never given out
-- again, so none of those can come to mean somebody else's community.
CREATE TABLE retired_slugs (
    slug TEXT PRIMARY KEY
) STRICT;

-- This also runs for listings that go with their owner's account.
CREATE TRIGGER retire_slug AFTER DELETE ON listings
BEGIN
    INSERT OR IGNORE INTO retired_slugs (slug) VALUES (old.slug);
END;

-- Every slug of a deleted listing that this database still mentions.
INSERT INTO retired_slugs (slug)
    SELECT id FROM (
        SELECT target_kind AS kind, target_id AS id FROM follows
        UNION SELECT target_kind, target_id FROM reminders
        UNION SELECT target_kind, target_id FROM inbox_reminders
        UNION SELECT 'community', listing_slug FROM notice_replies
        UNION SELECT 'community', id FROM hidden_items WHERE kind = 'listing'
    )
    WHERE kind = 'community' AND id NOT IN (SELECT slug FROM listings);

-- Replies, follows and reminders belong to a listing by its `seq`, which AUTOINCREMENT never gives
-- out twice, and go when it goes. Rows whose listing is gone already are left behind here.
CREATE TABLE new_notice_replies (
    seq                  INTEGER PRIMARY KEY AUTOINCREMENT,
    reply_id             TEXT NOT NULL UNIQUE,
    listing_seq          INTEGER NOT NULL REFERENCES listings (seq) ON DELETE CASCADE,
    listing_slug         TEXT NOT NULL,
    listing_name         TEXT NOT NULL,
    recipient_account_id TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    sender_account_id    TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    sender_handle        TEXT NOT NULL,
    message              TEXT NOT NULL,
    created_at           INTEGER NOT NULL,
    UNIQUE (listing_seq, sender_account_id)
) STRICT;
INSERT INTO new_notice_replies
    SELECT r.seq, r.reply_id, l.seq, r.listing_slug, r.listing_name, r.recipient_account_id,
           r.sender_account_id, r.sender_handle, r.message, r.created_at
    FROM notice_replies r
    JOIN listings l ON l.slug = r.listing_slug AND l.owner_account_id = r.recipient_account_id
    WHERE r.created_at >= l.created_at;
DROP TABLE notice_replies;
ALTER TABLE new_notice_replies RENAME TO notice_replies;
CREATE INDEX notice_replies_by_recipient
    ON notice_replies (recipient_account_id, created_at DESC, seq DESC);

CREATE TABLE new_follows (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id  TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('tag', 'galaxy', 'community', 'space')),
    target_id   TEXT NOT NULL,
    listing_seq INTEGER REFERENCES listings (seq) ON DELETE CASCADE,
    UNIQUE (account_id, target_kind, target_id),
    CHECK ((target_kind = 'community') = (listing_seq IS NOT NULL))
) STRICT;
INSERT INTO new_follows
    SELECT f.seq, f.account_id, f.target_kind, f.target_id, l.seq
    FROM follows f LEFT JOIN listings l ON f.target_kind = 'community' AND l.slug = f.target_id
    WHERE f.target_kind != 'community' OR l.seq IS NOT NULL;
DROP TABLE follows;
ALTER TABLE new_follows RENAME TO follows;
CREATE INDEX follows_by_account ON follows (account_id, seq);
CREATE INDEX follows_by_listing ON follows (listing_seq);

-- A reminder is about the dates that start after it was set. `inbox_reminders` knows which of them
-- have been delivered.
CREATE TABLE new_reminders (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id  TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('community', 'space')),
    target_id   TEXT NOT NULL,
    listing_seq INTEGER REFERENCES listings (seq) ON DELETE CASCADE,
    created_at  INTEGER NOT NULL,
    UNIQUE (account_id, target_kind, target_id),
    CHECK ((target_kind = 'community') = (listing_seq IS NOT NULL))
) STRICT;
INSERT INTO new_reminders
    SELECT r.seq, r.account_id, r.target_kind, r.target_id, l.seq, unixepoch()
    FROM reminders r LEFT JOIN listings l ON r.target_kind = 'community' AND l.slug = r.target_id
    WHERE r.target_kind != 'community' OR l.seq IS NOT NULL;
DROP TABLE reminders;
ALTER TABLE new_reminders RENAME TO reminders;
CREATE INDEX reminders_by_account ON reminders (account_id, seq);
CREATE INDEX reminders_by_listing ON reminders (listing_seq);

-- Has a row while accounts that were deleted before this version could still be schedulers in
-- `platform.toml`. The database cannot tell which those are, so the next start looks for them.
CREATE TABLE unreconciled_names (
    since INTEGER NOT NULL
) STRICT;

INSERT INTO unreconciled_names (since)
    SELECT user_version FROM pragma_user_version WHERE user_version > 0;

-- `platform.toml` names schedulers by handle. That means the first account which registered it, also
-- after it is deleted and somebody else has the handle. Every account is in here, since the operator
-- can name any of them later. An empty `account_id` stands for one that may have been deleted before
-- this table kept track, and only the operator can put its successor there.
CREATE TABLE scheduler_bindings (
    handle     TEXT PRIMARY KEY,
    account_id TEXT NOT NULL
) STRICT;

INSERT INTO scheduler_bindings (handle, account_id) SELECT handle, account_id FROM accounts;

CREATE TRIGGER bind_handle AFTER INSERT ON accounts
BEGIN
    INSERT OR IGNORE INTO scheduler_bindings (handle, account_id) VALUES (
        new.handle,
        CASE WHEN EXISTS (SELECT 1 FROM unreconciled_names) THEN '' ELSE new.account_id END
    );
END;

-- Links to one galaxy count up as the player starts them. `settled` is the last one that a finished
-- link or an unlink has overtaken, so an answer that was under way before then changes nothing.
CREATE TABLE link_consents (
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    galaxy_id  TEXT NOT NULL,
    started    INTEGER NOT NULL,
    settled    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, galaxy_id)
) STRICT;

DELETE FROM link_attempts;
ALTER TABLE link_attempts ADD COLUMN number INTEGER NOT NULL DEFAULT 0;

-- The last heartbeat that was taken from each node. A signed one stays valid for a minute, which is
-- longer than a restart of the Platform takes.
CREATE TABLE node_watermarks (
    node_id TEXT PRIMARY KEY,
    boot_id TEXT NOT NULL,
    seq     INTEGER NOT NULL,
    sent_at INTEGER NOT NULL
) STRICT;

CREATE TABLE node_ended_boots (
    seq     INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id TEXT NOT NULL,
    boot_id TEXT NOT NULL,
    UNIQUE (node_id, boot_id)
) STRICT;

-- The feed's order next to everything that it can be filtered by, so that a page of any combination
-- reads only the stories it shows. A story keeps its galaxy and both parts of the order for good, and
-- its tags are written again whenever its community changes.
ALTER TABLE story_tags ADD COLUMN galaxy_id TEXT NOT NULL DEFAULT '';
ALTER TABLE story_tags ADD COLUMN community_slug TEXT;
ALTER TABLE story_tags ADD COLUMN published_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE story_tags ADD COLUMN story_seq INTEGER NOT NULL DEFAULT 0;
UPDATE story_tags SET (galaxy_id, community_slug, published_at, story_seq) =
    (SELECT s.galaxy_id, s.community_slug, s.published_at, s.seq
     FROM stories s WHERE s.story_id = story_tags.story_id);
DROP INDEX story_tags_by_tag;
CREATE INDEX story_tags_by_tag ON story_tags (tag_id, published_at DESC, story_seq DESC);
CREATE INDEX story_tags_by_tag_and_galaxy
    ON story_tags (tag_id, galaxy_id, published_at DESC, story_seq DESC);
CREATE INDEX story_tags_by_tag_and_community
    ON story_tags (tag_id, community_slug, published_at DESC, story_seq DESC);
CREATE INDEX story_tags_by_tag_galaxy_and_community
    ON story_tags (tag_id, galaxy_id, community_slug, published_at DESC, story_seq DESC);
CREATE INDEX stories_by_galaxy_and_community
    ON stories (galaxy_id, community_slug, published_at DESC, seq DESC);

-- Dates that no calendar can show: before 1970 or after 9999.
DELETE FROM playgroup_sessions WHERE starts_at NOT BETWEEN 0 AND 253402300799;
DELETE FROM space_events
    WHERE starts_at NOT BETWEEN 0 AND 253402300799 OR ends_at NOT BETWEEN 0 AND 253402300799;
