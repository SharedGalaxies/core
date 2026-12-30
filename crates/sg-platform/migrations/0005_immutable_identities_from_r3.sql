-- Upgrades an earlier version 4 database that already has `scheduler_bindings` and `listing_seq`
-- columns (from the interim v4 schema) to version 5 while applying the conservative identity
-- safeguards for any pre-existing rows.

-- A delivered reminder that is older than the listing now holding its slug was about an earlier one.
DELETE FROM inbox_reminders
    WHERE target_kind = 'community' AND EXISTS (
        SELECT 1 FROM listings l
        WHERE l.slug = inbox_reminders.target_id AND l.created_at > inbox_reminders.created_at
    );

-- Any notice reply older than the listing it points to belonged to an earlier listing.
DELETE FROM notice_replies
    WHERE EXISTS (
        SELECT 1 FROM listings l
        WHERE l.seq = notice_replies.listing_seq AND l.created_at > notice_replies.created_at
    );

-- A listing that was deleted leaves a gap in `seq`, and before the first gap no slug was given out
-- again. Community follows and reminders on any later listing may have belonged to an earlier
-- owner before version 4 retired slugs, so drop them conservatively.
CREATE VIEW unreplaced_listings AS
    SELECT seq FROM (
        SELECT seq, row_number() OVER (ORDER BY seq) AS place FROM listings
    )
    WHERE seq = place;

DELETE FROM follows
    WHERE target_kind = 'community'
      AND listing_seq NOT IN (SELECT seq FROM unreplaced_listings);

DELETE FROM reminders
    WHERE target_kind = 'community'
      AND listing_seq NOT IN (SELECT seq FROM unreplaced_listings);

DROP VIEW unreplaced_listings;

-- Always mark names unreconciled and clear pre-existing scheduler bindings when upgrading an
-- existing interim v4 database (even if an earlier start cleared `unreconciled_names` or only
-- hidden/deleted records existed in v3), matching `0005_immutable_identities.sql`'s conservative
-- policy so the operator explicitly binds every configured scheduler via `bind-scheduler`.
INSERT INTO unreconciled_names (since)
    SELECT 4
    WHERE NOT EXISTS (SELECT 1 FROM unreconciled_names);

INSERT OR IGNORE INTO scheduler_bindings (handle, account_id)
    SELECT handle, '' FROM accounts;

UPDATE scheduler_bindings SET account_id = '';
