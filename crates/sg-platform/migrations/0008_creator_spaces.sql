-- Shared Spaces that creators make on the website.

-- Accounts that the operator invited to create Spaces.
CREATE TABLE creators (
    account_id TEXT PRIMARY KEY REFERENCES accounts ON DELETE CASCADE,
    invited_at INTEGER NOT NULL
) STRICT;

-- `build` is what the creator picked, as JSON, and `started_build` what the Space last started with.
-- `scene_id` and `max_visitors` are those of the scene in `build`, and `started_scene_id` and
-- `started_max_visitors` those of the scene in `started_build`. `revision` rises with every start, which
-- is how the node tells one from the next.
CREATE TABLE creator_spaces (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    space_id        TEXT NOT NULL UNIQUE,
    account_id      TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    node_id         TEXT NOT NULL,
    name            TEXT NOT NULL,
    blurb           TEXT NOT NULL,
    build           TEXT NOT NULL,
    scene_id        TEXT NOT NULL,
    max_visitors    INTEGER NOT NULL,
    access          TEXT NOT NULL CHECK (access IN ('public', 'link', 'community')),
    community_slug  TEXT,
    listed          INTEGER NOT NULL,
    state           TEXT NOT NULL DEFAULT 'draft' CHECK (state IN
        ('draft', 'starting', 'running', 'idle_sleeping', 'stopped', 'taken_down')),
    revision        INTEGER NOT NULL DEFAULT 0,
    started_build   TEXT,
    started_scene_id     TEXT,
    started_max_visitors INTEGER,
    started_at      INTEGER,
    problem         TEXT,
    takedown_reason TEXT,
    CHECK ((access = 'community') = (community_slug IS NOT NULL)),
    CHECK (access <> 'link' OR listed = 0),
    CHECK ((state = 'taken_down') = (takedown_reason IS NOT NULL)),
    CHECK ((started_build IS NULL) = (started_scene_id IS NULL)),
    CHECK ((started_build IS NULL) = (started_max_visitors IS NULL)),
    CHECK (state NOT IN ('starting', 'running', 'idle_sleeping') OR started_build IS NOT NULL)
) STRICT;
CREATE INDEX creator_spaces_by_account ON creator_spaces (account_id);
CREATE INDEX creator_spaces_by_node ON creator_spaces (node_id, state);

-- Who did what to a Space. It names no account: `actor` is creator, operator or node.
CREATE TABLE creator_space_log (
    seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    space_id TEXT NOT NULL REFERENCES creator_spaces (space_id) ON DELETE CASCADE,
    at       INTEGER NOT NULL,
    actor    TEXT NOT NULL CHECK (actor IN ('creator', 'operator', 'node')),
    what     TEXT NOT NULL,
    note     TEXT NOT NULL DEFAULT ''
) STRICT;
CREATE INDEX creator_space_log_by_space ON creator_space_log (space_id, seq);

-- This also runs for Spaces that go with their creator's account. Their IDs are never used again.
CREATE TRIGGER forget_creator_space AFTER DELETE ON creator_spaces
BEGIN
    DELETE FROM space_rules WHERE space_id = old.space_id;
    DELETE FROM space_requirements WHERE space_id = old.space_id;
    DELETE FROM follows WHERE target_kind = 'space' AND target_id = old.space_id;
    DELETE FROM reminders WHERE target_kind = 'space' AND target_id = old.space_id;
END;
