-- Communities, chapters, memberships, stories, follows and reminders.

-- Seeded network tags. Galaxy-scoped tags (`<galaxy_id>/<tag>`) need no row here.
CREATE TABLE network_tags (
    seq   INTEGER PRIMARY KEY,
    id    TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL
) STRICT;

INSERT INTO network_tags (seq, id, label) VALUES
    (1, 'entertainers', 'Entertainers'),
    (2, 'crafting', 'Crafting'),
    (3, 'roleplay', 'Roleplay'),
    (4, 'pvp', 'PvP'),
    (5, 'city-building', 'City building'),
    (6, 'pilots', 'Pilots');

-- Community listings: guild, discord, playgroup and looking_for.
-- `seq` is monotonic and orders listings newest-first for cursor pagination.
CREATE TABLE listings (
    seq              INTEGER PRIMARY KEY AUTOINCREMENT,
    slug             TEXT NOT NULL UNIQUE,
    owner_account_id TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    kind             TEXT NOT NULL CHECK (kind IN ('guild', 'discord', 'playgroup', 'looking_for')),
    name             TEXT NOT NULL,
    blurb            TEXT NOT NULL DEFAULT '',
    invite_url       TEXT,
    members          INTEGER,
    cadence          TEXT,
    expires_at       INTEGER,
    created_at       INTEGER NOT NULL
) STRICT;
CREATE INDEX listings_by_owner ON listings (owner_account_id);
CREATE INDEX listings_by_kind_seq ON listings (kind, seq DESC);

CREATE TABLE listing_tags (
    listing_slug TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    pos          INTEGER NOT NULL,
    tag_id       TEXT NOT NULL,
    PRIMARY KEY (listing_slug, tag_id)
) STRICT;
CREATE INDEX listing_tags_by_tag ON listing_tags (tag_id, listing_slug);

CREATE TABLE listing_galaxies (
    listing_slug TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    pos          INTEGER NOT NULL,
    galaxy_id    TEXT NOT NULL,
    PRIMARY KEY (listing_slug, galaxy_id)
) STRICT;
CREATE INDEX listing_galaxies_by_galaxy ON listing_galaxies (galaxy_id, listing_slug);

CREATE TABLE playgroup_sessions (
    listing_slug TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    starts_at    INTEGER NOT NULL,
    PRIMARY KEY (listing_slug, starts_at)
) STRICT;

-- Guild chapters: claimed by the guild owner (`confirmed = 0`) and invisible publicly until
-- confirmed by the chapter's Origin Galaxy (`confirmed = 1`).
CREATE TABLE chapters (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    listing_slug    TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    galaxy_id       TEXT NOT NULL,
    name            TEXT NOT NULL,
    confirmed       INTEGER NOT NULL DEFAULT 0,
    origin_guild_id TEXT,
    members         INTEGER NOT NULL DEFAULT 0,
    claimed_at      INTEGER NOT NULL,
    confirmed_at    INTEGER,
    UNIQUE (listing_slug, galaxy_id)
) STRICT;
CREATE INDEX chapters_by_galaxy ON chapters (galaxy_id, confirmed);

-- Origin Galaxy confirmations for Discord listings.
CREATE TABLE discord_confirmations (
    seq          INTEGER PRIMARY KEY AUTOINCREMENT,
    listing_slug TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    galaxy_id    TEXT NOT NULL,
    confirmed_at INTEGER NOT NULL,
    UNIQUE (listing_slug, galaxy_id)
) STRICT;
CREATE INDEX discord_confirmations_by_galaxy ON discord_confirmations (galaxy_id);

-- Community memberships for guild rosters and Passports.
-- Public queries join `public_shells`, so hiding a shell removes it immediately from both.
CREATE TABLE memberships (
    seq          INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id   TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    listing_slug TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    shell_id     TEXT REFERENCES shells (shell_id) ON DELETE CASCADE,
    on_roster    INTEGER NOT NULL DEFAULT 0,
    on_passport  INTEGER NOT NULL DEFAULT 0,
    UNIQUE (account_id, listing_slug)
) STRICT;
CREATE INDEX memberships_by_listing ON memberships (listing_slug, on_roster);
CREATE INDEX memberships_by_shell ON memberships (shell_id);

-- One-shot replies to LookingFor notices, delivered only to the notice author's inbox.
CREATE TABLE notice_replies (
    seq                  INTEGER PRIMARY KEY AUTOINCREMENT,
    reply_id             TEXT NOT NULL UNIQUE,
    listing_slug         TEXT NOT NULL REFERENCES listings (slug) ON DELETE CASCADE,
    listing_name         TEXT NOT NULL,
    recipient_account_id TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    sender_account_id    TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    sender_handle        TEXT NOT NULL,
    message              TEXT NOT NULL,
    created_at           INTEGER NOT NULL,
    UNIQUE (listing_slug, sender_account_id)
) STRICT;
CREATE INDEX notice_replies_by_recipient ON notice_replies (recipient_account_id, created_at DESC, seq DESC);

-- Stored Holonet stories. Shared Space stories are derived at read time and never stored here.
CREATE TABLE stories (
    seq              INTEGER PRIMARY KEY AUTOINCREMENT,
    story_id         TEXT NOT NULL UNIQUE,
    galaxy_id        TEXT NOT NULL,
    owner_galaxy_id  TEXT,
    owner_account_id TEXT REFERENCES accounts (account_id) ON DELETE CASCADE,
    section          TEXT NOT NULL CHECK (section IN ('galaxy_news', 'guild', 'player_city')),
    headline         TEXT NOT NULL,
    summary          TEXT NOT NULL DEFAULT '',
    link             TEXT,
    community_slug   TEXT REFERENCES listings (slug) ON DELETE CASCADE,
    published_at     INTEGER NOT NULL
) STRICT;
CREATE INDEX stories_by_published ON stories (published_at DESC, seq DESC);
CREATE INDEX stories_by_galaxy ON stories (galaxy_id, published_at DESC, seq DESC);
CREATE INDEX stories_by_community ON stories (community_slug, published_at DESC, seq DESC);

CREATE TABLE story_tags (
    story_id TEXT NOT NULL REFERENCES stories (story_id) ON DELETE CASCADE,
    pos      INTEGER NOT NULL,
    tag_id   TEXT NOT NULL,
    PRIMARY KEY (story_id, tag_id)
) STRICT;
CREATE INDEX story_tags_by_tag ON story_tags (tag_id, story_id);

-- Holonet follows: tag, galaxy, community or space.
CREATE TABLE follows (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id  TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('tag', 'galaxy', 'community', 'space')),
    target_id   TEXT NOT NULL,
    UNIQUE (account_id, target_kind, target_id)
) STRICT;
CREATE INDEX follows_by_account ON follows (account_id, seq);

-- "Tell me" reminders: community or space.
CREATE TABLE reminders (
    seq               INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id        TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    target_kind       TEXT NOT NULL CHECK (target_kind IN ('community', 'space')),
    target_id         TEXT NOT NULL,
    last_notified_for INTEGER NOT NULL DEFAULT 0,
    UNIQUE (account_id, target_kind, target_id)
) STRICT;
CREATE INDEX reminders_by_account ON reminders (account_id, seq);

-- Due reminders recorded in a player's inbox, at most once per (account, target, starts_at).
CREATE TABLE inbox_reminders (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id     TEXT NOT NULL UNIQUE,
    account_id  TEXT NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('community', 'space')),
    target_id   TEXT NOT NULL,
    name        TEXT NOT NULL,
    starts_at   INTEGER NOT NULL,
    created_at  INTEGER NOT NULL,
    UNIQUE (account_id, target_kind, target_id, starts_at)
) STRICT;
CREATE INDEX inbox_reminders_by_account ON inbox_reminders (account_id, created_at DESC, seq DESC);

CREATE VIEW public_listings AS
    SELECT * FROM listings
    WHERE NOT EXISTS (
        SELECT 1 FROM hidden_items WHERE kind = 'listing' AND id = listings.slug
    );

CREATE VIEW public_stories AS
    SELECT * FROM stories
    WHERE NOT EXISTS (
        SELECT 1 FROM hidden_items WHERE kind = 'story' AND id = stories.story_id
    )
      AND (
          stories.community_slug IS NULL
          OR NOT EXISTS (
              SELECT 1 FROM hidden_items WHERE kind = 'listing' AND id = stories.community_slug
          )
      );
