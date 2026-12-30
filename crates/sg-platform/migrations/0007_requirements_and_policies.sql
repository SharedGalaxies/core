-- What galaxies support, what they allow, and what Shared Spaces require.

-- What a galaxy's adapter last said it supports, in place of the configuration.
CREATE TABLE galaxy_support (
    galaxy_id TEXT PRIMARY KEY,
    support   TEXT NOT NULL
) STRICT;

-- `carry_declarations` in `store/legacy.rs` moves `galaxy_declarations` here and drops it, since only
-- the program knows which IDs can be read back.

-- What a galaxy does with a Shared Space that it has no rule for, in place of the configuration.
CREATE TABLE galaxy_policies (
    galaxy_id TEXT PRIMARY KEY,
    entry     TEXT NOT NULL CHECK (entry IN ('default_allow', 'default_deny')),
    terminal  TEXT NOT NULL CHECK (terminal IN ('default_allow', 'default_deny'))
) STRICT;

-- What a galaxy decided about one Shared Space: whether its players may enter, and whether its
-- terminals show it.
CREATE TABLE space_rules (
    galaxy_id TEXT NOT NULL,
    choice    TEXT NOT NULL CHECK (choice IN ('entry', 'terminal')),
    space_id  TEXT NOT NULL,
    rule      TEXT NOT NULL CHECK (rule IN ('allow', 'block')),
    PRIMARY KEY (galaxy_id, choice, space_id)
) STRICT;
INSERT INTO space_rules (galaxy_id, choice, space_id, rule)
SELECT galaxy_id, 'entry', space_id, 'allow' FROM space_approvals;
DROP TABLE space_approvals;

-- What a Shared Space required when its node last ran it, as the node wrote it.
CREATE TABLE space_requirements (
    space_id     TEXT PRIMARY KEY,
    requirements TEXT NOT NULL
) STRICT;
