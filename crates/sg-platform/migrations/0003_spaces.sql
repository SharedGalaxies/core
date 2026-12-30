-- Galaxy declarations, approvals, dates and hosted nights.

-- What a galaxy's adapter last said it supports, in place of the configuration.
CREATE TABLE galaxy_declarations (
    galaxy_id   TEXT PRIMARY KEY,
    declaration TEXT NOT NULL -- AdapterDeclaration as JSON
) STRICT;

-- A row is a galaxy's yes to one Shared Space. Without one its players cannot enter.
CREATE TABLE space_approvals (
    galaxy_id TEXT NOT NULL,
    space_id  TEXT NOT NULL,
    PRIMARY KEY (galaxy_id, space_id)
) STRICT;

-- `hosted` is set once the Space was open with at least two visitors during the event. Who they
-- were is not kept.
CREATE TABLE space_events (
    event_id   TEXT PRIMARY KEY,
    space_id   TEXT NOT NULL,
    account_id TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
    starts_at  INTEGER NOT NULL,
    ends_at    INTEGER NOT NULL,
    hosted     INTEGER NOT NULL DEFAULT 0,
    CHECK (ends_at >= starts_at)
) STRICT;
CREATE INDEX space_events_by_space ON space_events (space_id, ends_at);
CREATE INDEX space_events_by_account ON space_events (account_id);

-- Every public read starts here, so none can show an event that the operator hid.
CREATE VIEW public_space_events AS
    SELECT * FROM space_events
    WHERE NOT EXISTS (
        SELECT 1 FROM hidden_items WHERE kind = 'event' AND id = space_events.event_id
    );
