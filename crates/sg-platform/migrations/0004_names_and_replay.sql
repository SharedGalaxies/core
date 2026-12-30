-- Names that nobody can take over, the order of link consents, heartbeat watermarks, when a reminder
-- was set, and tags in the order of the feed.

-- A slug outlives its listing in links, follows, open reply forms and `platform.toml`. It is never
-- given out again, so none of those can come to mean somebody else's community.
CREATE TABLE retired_slugs (
    slug TEXT PRIMARY KEY
) STRICT;

INSERT INTO retired_slugs (slug)
    SELECT target_id FROM (
        SELECT target_kind, target_id FROM follows
        UNION SELECT target_kind, target_id FROM reminders
        UNION SELECT target_kind, target_id FROM inbox_reminders
    )
    WHERE target_kind = 'community' AND target_id NOT IN (SELECT slug FROM listings);

DELETE FROM follows
    WHERE target_kind = 'community' AND target_id IN (SELECT slug FROM retired_slugs);
DELETE FROM reminders
    WHERE target_kind = 'community' AND target_id IN (SELECT slug FROM retired_slugs);

-- This also runs for listings that go with their owner's account.
CREATE TRIGGER retire_slug AFTER DELETE ON listings
BEGIN
    INSERT OR IGNORE INTO retired_slugs (slug) VALUES (old.slug);
    DELETE FROM follows WHERE target_kind = 'community' AND target_id = old.slug;
    DELETE FROM reminders WHERE target_kind = 'community' AND target_id = old.slug;
END;

-- `platform.toml` names schedulers by handle. A handle can be registered again after its account is
-- deleted, and whoever does that is not the person the operator named.
CREATE TABLE retired_handles (
    handle TEXT PRIMARY KEY
) STRICT;

CREATE TRIGGER retire_handle AFTER DELETE ON accounts
BEGIN
    INSERT OR IGNORE INTO retired_handles (handle) VALUES (old.handle);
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

-- A reminder is about the dates that start after it was set. `inbox_reminders` knows which of them
-- have been delivered.
ALTER TABLE reminders ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;
UPDATE reminders SET created_at = unixepoch();
ALTER TABLE reminders DROP COLUMN last_notified_for;

-- The feed's order next to each tag, so that a page of one tag's stories reads only those. A story
-- keeps both for good.
ALTER TABLE story_tags ADD COLUMN published_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE story_tags ADD COLUMN story_seq INTEGER NOT NULL DEFAULT 0;
UPDATE story_tags SET (published_at, story_seq) =
    (SELECT s.published_at, s.seq FROM stories s WHERE s.story_id = story_tags.story_id);
DROP INDEX story_tags_by_tag;
CREATE INDEX story_tags_by_tag ON story_tags (tag_id, published_at DESC, story_seq DESC);

-- Dates that no calendar can show.
DELETE FROM playgroup_sessions WHERE starts_at NOT BETWEEN 0 AND 253402300799;
