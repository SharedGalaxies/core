-- Subscriptions and schedulers that belong to one listing and one account for good, not to whoever
-- has the name, and stories in the order of the feed.
--
-- Version 3 gave the names of deleted listings and accounts out again and kept no trace of it, and
-- version 4 took over what it found. What an upgrade cannot prove here, it does not assume.

DROP TRIGGER retire_slug;
CREATE TRIGGER retire_slug AFTER DELETE ON listings
BEGIN
    INSERT OR IGNORE INTO retired_slugs (slug) VALUES (old.slug);
END;

-- The remaining places that can mention the slug of a deleted listing.
INSERT OR IGNORE INTO retired_slugs (slug)
    SELECT slug FROM (
        SELECT listing_slug AS slug FROM notice_replies
        UNION SELECT id FROM hidden_items WHERE kind = 'listing'
    )
    WHERE slug NOT IN (SELECT slug FROM listings);

-- Replies, follows and reminders belong to a listing by its `seq`, which AUTOINCREMENT never gives
-- out twice, and go when it goes.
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

-- Follows have no date, and the one of a reminder can be that of the upgrade to version 4. So either
-- may have been meant for an earlier listing with the same slug, unless there was none: a listing
-- that is deleted leaves a gap in `seq`, and before the first gap no slug was given out again.
-- Follows and reminders of any later listing are dropped, and players have to set them again.
CREATE VIEW unreplaced_listings AS
    SELECT seq, slug FROM (
        SELECT seq, slug, row_number() OVER (ORDER BY seq) AS place FROM listings
    )
    WHERE seq = place;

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
    FROM follows f
    LEFT JOIN unreplaced_listings l ON f.target_kind = 'community' AND l.slug = f.target_id
    WHERE f.target_kind != 'community' OR l.seq IS NOT NULL;
DROP TABLE follows;
ALTER TABLE new_follows RENAME TO follows;
CREATE INDEX follows_by_account ON follows (account_id, seq);
CREATE INDEX follows_by_listing ON follows (listing_seq);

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
    SELECT r.seq, r.account_id, r.target_kind, r.target_id, l.seq, r.created_at
    FROM reminders r
    LEFT JOIN unreplaced_listings l ON r.target_kind = 'community' AND l.slug = r.target_id
    WHERE r.target_kind != 'community' OR l.seq IS NOT NULL;
DROP TABLE reminders;
ALTER TABLE new_reminders RENAME TO reminders;
CREATE INDEX reminders_by_account ON reminders (account_id, seq);
CREATE INDEX reminders_by_listing ON reminders (listing_seq);

DROP VIEW unreplaced_listings;

-- A delivered reminder that is older than the listing with its slug was about an earlier one.
DELETE FROM inbox_reminders
    WHERE target_kind = 'community' AND EXISTS (
        SELECT 1 FROM listings l
        WHERE l.slug = inbox_reminders.target_id AND l.created_at > inbox_reminders.created_at
    );

-- Has a row while accounts that were deleted before this version could still be schedulers in
-- `platform.toml`. The database cannot tell which those are, so the next start looks for them.
CREATE TABLE unreconciled_names (
    since INTEGER NOT NULL
) STRICT;

INSERT INTO unreconciled_names (since)
    SELECT user_version FROM pragma_user_version WHERE user_version > 0;

-- `platform.toml` names schedulers by handle. That means the first account which registered it, also
-- after it is deleted and somebody else has the handle. Every account is in here, since the operator
-- can name any of them later. An empty `account_id` stands for a handle that may have changed hands
-- before this table kept track, and only the operator can say whose it is.
CREATE TABLE scheduler_bindings (
    handle     TEXT PRIMARY KEY,
    account_id TEXT NOT NULL
) STRICT;

INSERT INTO scheduler_bindings (handle, account_id)
    SELECT handle, '' FROM accounts UNION SELECT handle, '' FROM retired_handles;

DROP TRIGGER retire_handle;
DROP TABLE retired_handles;

CREATE TRIGGER bind_handle AFTER INSERT ON accounts
BEGIN
    INSERT OR IGNORE INTO scheduler_bindings (handle, account_id) VALUES (
        new.handle,
        CASE WHEN EXISTS (SELECT 1 FROM unreconciled_names) THEN '' ELSE new.account_id END
    );
END;

-- The feed's order next to everything that it can be filtered by, so that a page of any combination
-- reads only the stories it shows. A story keeps its galaxy and both parts of the order for good, and
-- its tags are written again whenever its community changes.
ALTER TABLE story_tags ADD COLUMN galaxy_id TEXT NOT NULL DEFAULT '';
ALTER TABLE story_tags ADD COLUMN community_slug TEXT;
UPDATE story_tags SET (galaxy_id, community_slug) =
    (SELECT s.galaxy_id, s.community_slug FROM stories s WHERE s.story_id = story_tags.story_id);
CREATE INDEX story_tags_by_tag_and_galaxy
    ON story_tags (tag_id, galaxy_id, published_at DESC, story_seq DESC);
CREATE INDEX story_tags_by_tag_and_community
    ON story_tags (tag_id, community_slug, published_at DESC, story_seq DESC);
CREATE INDEX story_tags_by_tag_galaxy_and_community
    ON story_tags (tag_id, galaxy_id, community_slug, published_at DESC, story_seq DESC);
CREATE INDEX stories_by_galaxy_and_community
    ON stories (galaxy_id, community_slug, published_at DESC, seq DESC);

-- Dates that no calendar can show: before 1970 or after 9999.
DELETE FROM space_events
    WHERE starts_at NOT BETWEEN 0 AND 253402300799 OR ends_at NOT BETWEEN 0 AND 253402300799;
