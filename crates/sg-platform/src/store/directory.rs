//! Communities, chapters, memberships, stories, follows, reminders and inbox storage.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{named_params, params, OptionalExtension, Row, ToSql, Transaction};
use serde_json::json;
use sg_platform_api::{
    Chapter, ChapterDirectory, CommunityRef, DirectoryReader, Listing, ListingDetail, PersonRef,
    PublicCharacter, RosterEntry, Section, StoreError, Story, Tag, Target, MAX_PAGE,
};

use super::links::next_number;
use super::{HiddenKind, SqliteStore};
use crate::auth::random_id;
use crate::feed::{
    ChapterClaim, ClaimChapterOutcome, ConfirmChapter, ConfirmDiscordOutcome, CreateListingOutcome,
    DeleteOutcome, EditListingOutcome, GuildStoryOutcome, ListingEdit, ListingFilter, ListingKind,
    MembershipOutcome, MembershipUpdate, NewListing, NewListingDetail, NewStory,
    OriginStoryOutcome, ReplyOutcome, StoredStoryRow, StoryFilter, StoryKey, MAX_OPEN_NOTICES,
    NOTICE_TTL_SECS,
};
use crate::reminders::{InboxItem, InboxKey, REMINDER_LEAD_SECS};
use crate::tags;

pub trait DirectoryStore: Send + Sync {
    fn network_tags(&self) -> Result<Vec<Tag>, StoreError>;

    fn create_listing(
        &self,
        new: &NewListing,
        now: u64,
    ) -> Result<CreateListingOutcome, StoreError>;

    fn public_listing(&self, slug: &str, now: u64) -> Result<Option<Listing>, StoreError>;

    fn public_listings(
        &self,
        filter: &ListingFilter,
        limit: u32,
        before: Option<i64>,
        now: u64,
    ) -> Result<(Vec<Listing>, Option<i64>), StoreError>;

    /// A Discord listing that gets another invite loses the galaxies' confirmations, which were for
    /// the server behind the old one. Reminders that have fallen due for the dates of a Playgroup
    /// are delivered before other dates take their place.
    fn edit_listing(
        &self,
        account_id: &str,
        slug: &str,
        edit: &ListingEdit,
        now: u64,
    ) -> Result<EditListingOutcome, StoreError>;

    /// Removes a listing with its follows and reminders. Its slug is never given out again.
    fn delete_listing(&self, account_id: &str, slug: &str) -> Result<DeleteOutcome, StoreError>;

    /// Returns `(name, description, next_starts_at_unix)` for a public Playgroup with a future date.
    fn community_next_session(
        &self,
        slug: &str,
        now: u64,
    ) -> Result<Option<(String, String, u64)>, StoreError>;

    /// The current name of each of these communities that is public.
    fn public_names(
        &self,
        slugs: &BTreeSet<&str>,
        now: u64,
    ) -> Result<BTreeMap<String, String>, StoreError>;

    /// The tags of each of these communities that is public.
    fn community_tags(
        &self,
        slugs: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, Vec<Tag>>, StoreError>;

    fn claim_chapter(
        &self,
        account_id: &str,
        slug: &str,
        galaxy_id: &str,
        name: Option<&str>,
        now: u64,
    ) -> Result<ClaimChapterOutcome, StoreError>;

    fn pending_chapters(&self, galaxy_id: &str) -> Result<Vec<ChapterClaim>, StoreError>;

    fn confirm_chapter(
        &self,
        galaxy_id: &str,
        slug: &str,
        confirm: &ConfirmChapter,
        now: u64,
    ) -> Result<Option<Chapter>, StoreError>;

    fn withdraw_chapter(&self, galaxy_id: &str, slug: &str) -> Result<bool, StoreError>;

    /// Confirms the server behind `invite_url`, and nothing if the listing has another one by now.
    fn confirm_discord(
        &self,
        galaxy_id: &str,
        slug: &str,
        invite_url: &str,
        now: u64,
    ) -> Result<ConfirmDiscordOutcome, StoreError>;

    fn withdraw_discord_confirmation(
        &self,
        galaxy_id: &str,
        slug: &str,
    ) -> Result<bool, StoreError>;

    fn set_membership(
        &self,
        account_id: &str,
        slug: &str,
        update: &MembershipUpdate,
    ) -> Result<MembershipOutcome, StoreError>;

    fn delete_membership(&self, account_id: &str, slug: &str) -> Result<bool, StoreError>;

    /// By handle, starting after the handle `after`. With more to come, also returns the last
    /// handle on this page. Nothing in the answer depends on members who are hidden.
    fn public_roster(
        &self,
        slug: &str,
        limit: u32,
        after: Option<&str>,
    ) -> Result<Option<(Vec<RosterEntry>, Option<String>)>, StoreError>;

    fn add_reply(
        &self,
        sender_account_id: &str,
        sender_handle: &str,
        slug: &str,
        message: &str,
        now: u64,
    ) -> Result<ReplyOutcome, StoreError>;

    fn upsert_origin_story(
        &self,
        galaxy_id: &str,
        story_id: &str,
        story: &NewStory,
        now: u64,
    ) -> Result<OriginStoryOutcome, StoreError>;

    fn delete_origin_story(
        &self,
        galaxy_id: &str,
        story_id: &str,
    ) -> Result<DeleteOutcome, StoreError>;

    fn create_guild_story(
        &self,
        account_id: &str,
        slug: &str,
        story: &NewStory,
        now: u64,
    ) -> Result<GuildStoryOutcome, StoreError>;

    /// The newest `limit` public stories before `before` that pass `filter`, newest first. How many
    /// others there are does not matter to what this costs.
    fn public_stories(
        &self,
        filter: &StoryFilter,
        before: Option<StoryKey>,
        limit: u32,
    ) -> Result<Vec<StoredStoryRow>, StoreError>;

    /// The same for stories that at least one of `follows` brings.
    fn followed_stories(
        &self,
        follows: &[Target],
        before: Option<StoryKey>,
        limit: u32,
    ) -> Result<Vec<StoredStoryRow>, StoreError>;

    /// Which of these the operator hid.
    fn hidden(
        &self,
        kind: HiddenKind,
        ids: &BTreeSet<&str>,
    ) -> Result<BTreeSet<String>, StoreError>;

    fn list_follows(&self, account_id: &str) -> Result<Vec<Target>, StoreError>;
    /// Returns whether the target is there to follow. Only a community can be gone: the caller knows
    /// the others from the configuration.
    fn add_follow(&self, account_id: &str, target: &Target, now: u64) -> Result<bool, StoreError>;
    fn remove_follow(&self, account_id: &str, target: &Target) -> Result<(), StoreError>;

    fn list_reminders(&self, account_id: &str) -> Result<Vec<Target>, StoreError>;
    /// Returns the same as [`add_follow`](Self::add_follow).
    fn add_reminder(&self, account_id: &str, target: &Target, now: u64)
        -> Result<bool, StoreError>;
    fn remove_reminder(&self, account_id: &str, target: &Target) -> Result<(), StoreError>;

    /// Puts every date that a reminder of this account has fallen due for into its inbox, once, and
    /// returns the newest `limit` items before `before`. With more to come, also returns the key of
    /// the last one. That includes dates which started while the player was away. `space_names` are
    /// those of the configuration, by ID.
    fn inbox(
        &self,
        account_id: &str,
        space_names: &BTreeMap<String, String>,
        before: Option<InboxKey>,
        limit: u32,
        now: u64,
    ) -> Result<(Vec<InboxItem>, Option<InboxKey>), StoreError>;
}

impl DirectoryStore for SqliteStore {
    fn network_tags(&self) -> Result<Vec<Tag>, StoreError> {
        self.read(read_network_tags)
    }

    fn create_listing(
        &self,
        new: &NewListing,
        now: u64,
    ) -> Result<CreateListingOutcome, StoreError> {
        self.write(|db| {
            let network = read_network_tags(db)?;
            let (kind, invite_url, members, cadence, galaxies, sessions, expires_at) =
                match &new.detail {
                    NewListingDetail::Guild => {
                        (ListingKind::Guild, None, None, None, &[][..], &[][..], None)
                    }
                    NewListingDetail::Discord {
                        invite_url,
                        members,
                        galaxies,
                    } => (
                        ListingKind::Discord,
                        Some(invite_url.as_str()),
                        *members,
                        None,
                        galaxies.as_slice(),
                        &[][..],
                        None,
                    ),
                    NewListingDetail::Playgroup {
                        galaxies,
                        cadence,
                        next_sessions,
                    } => (
                        ListingKind::Playgroup,
                        None,
                        None,
                        Some(cadence.as_str()),
                        galaxies.as_slice(),
                        next_sessions.as_slice(),
                        None,
                    ),
                    NewListingDetail::LookingFor { galaxies } => {
                        let open: u32 = db.query_row(
                            "SELECT count(*) FROM listings
                             WHERE owner_account_id = ?1
                               AND kind = 'looking_for'
                               AND expires_at > ?2",
                            params![new.owner_account_id, now],
                            |row| row.get(0),
                        )?;
                        if open >= MAX_OPEN_NOTICES {
                            return Ok(CreateListingOutcome::NoticesFull);
                        }
                        (
                            ListingKind::LookingFor,
                            None,
                            None,
                            None,
                            galaxies.as_slice(),
                            &[][..],
                            Some(now.saturating_add(NOTICE_TTL_SECS)),
                        )
                    }
                };

            let slug = pick_slug(db, &new.slug, new.explicit_slug)?;
            let Some(slug) = slug else {
                return Ok(CreateListingOutcome::SlugTaken);
            };

            db.execute(
                "INSERT INTO listings
                     (slug, owner_account_id, kind, name, blurb, invite_url, members, cadence,
                      expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    slug,
                    new.owner_account_id,
                    kind.as_str(),
                    new.name,
                    new.blurb,
                    invite_url,
                    members,
                    cadence,
                    expires_at,
                    now,
                ],
            )?;

            write_listing_tags(db, &slug, &new.tags)?;
            write_listing_galaxies(db, &slug, galaxies)?;
            write_playgroup_sessions(db, &slug, sessions)?;

            let listing = read_listing_row(db, &slug, false, &network)?
                .expect("just inserted listing exists");
            Ok(CreateListingOutcome::Created(listing))
        })
    }

    fn public_listing(&self, slug: &str, now: u64) -> Result<Option<Listing>, StoreError> {
        self.read(|db| {
            let network = read_network_tags(db)?;
            let visible: bool = db.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM public_listings
                     WHERE slug = ?1 AND (kind != 'looking_for' OR expires_at > ?2)
                 )",
                params![slug, now],
                |row| row.get(0),
            )?;
            if !visible {
                return Ok(None);
            }
            read_listing_row(db, slug, true, &network)
        })
    }

    fn public_listings(
        &self,
        filter: &ListingFilter,
        limit: u32,
        before: Option<i64>,
        now: u64,
    ) -> Result<(Vec<Listing>, Option<i64>), StoreError> {
        self.read(|db| {
            let network = read_network_tags(db)?;
            let limit = limit.clamp(1, MAX_PAGE) as usize;
            let q_pattern = filter
                .q
                .as_deref()
                .filter(|q| !q.is_empty())
                .map(|q| format!("%{}%", escape_like(&q.to_lowercase())));
            let kind = filter.kind.map(ListingKind::as_str);

            let rows: Vec<(i64, String)> = db
                .prepare(
                    "SELECT l.seq, l.slug
                     FROM public_listings l
                     WHERE (l.kind != 'looking_for' OR l.expires_at > :now)
                       AND (:before IS NULL OR l.seq < :before)
                       AND (:kind IS NULL OR l.kind = :kind)
                       AND (:tag IS NULL OR EXISTS (
                           SELECT 1 FROM listing_tags lt
                           WHERE lt.listing_slug = l.slug AND lt.tag_id = :tag
                       ))
                       AND (:galaxy IS NULL OR (
                           (l.kind = 'guild' AND EXISTS (
                               SELECT 1 FROM chapters c
                               WHERE c.listing_slug = l.slug
                                 AND c.galaxy_id = :galaxy
                                 AND c.confirmed = 1
                           ))
                           OR (l.kind = 'discord' AND EXISTS (
                               SELECT 1 FROM discord_confirmations dc
                               WHERE dc.listing_slug = l.slug
                                 AND dc.galaxy_id = :galaxy
                           ))
                           OR (l.kind IN ('discord', 'playgroup') AND EXISTS (
                               SELECT 1 FROM listing_galaxies lg
                               WHERE lg.listing_slug = l.slug
                                 AND lg.galaxy_id = :galaxy
                           ))
                           OR (l.kind = 'looking_for' AND (
                               NOT EXISTS (
                                   SELECT 1 FROM listing_galaxies lg
                                   WHERE lg.listing_slug = l.slug
                               )
                               OR EXISTS (
                                   SELECT 1 FROM listing_galaxies lg
                                   WHERE lg.listing_slug = l.slug
                                     AND lg.galaxy_id = :galaxy
                               )
                           ))
                       ))
                       AND (:q IS NULL OR (
                           LOWER(l.name) LIKE :q ESCAPE '\\'
                           OR LOWER(l.blurb) LIKE :q ESCAPE '\\'
                           OR EXISTS (
                               SELECT 1 FROM chapters c
                               WHERE c.listing_slug = l.slug
                                 AND c.confirmed = 1
                                 AND LOWER(c.name) LIKE :q ESCAPE '\\'
                           )
                       ))
                     ORDER BY l.seq DESC
                     LIMIT :limit_plus_one",
                )?
                .query_map(
                    named_params! {
                        ":now": now,
                        ":before": before,
                        ":kind": kind,
                        ":tag": filter.tag,
                        ":galaxy": filter.galaxy,
                        ":q": q_pattern,
                        ":limit_plus_one": (limit + 1) as i64,
                    },
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?
                .collect::<Result<_, _>>()?;

            let has_more = rows.len() > limit;
            let page = &rows[..rows.len().min(limit)];
            let next_before = has_more.then(|| page.last().unwrap().0);
            let mut items = Vec::with_capacity(page.len());
            for (_, slug) in page {
                if let Some(listing) = read_listing_row(db, slug, true, &network)? {
                    items.push(listing);
                }
            }
            Ok((items, next_before))
        })
    }

    fn edit_listing(
        &self,
        account_id: &str,
        slug: &str,
        edit: &ListingEdit,
        now: u64,
    ) -> Result<EditListingOutcome, StoreError> {
        self.write(|db| {
            let network = read_network_tags(db)?;
            let existing: Option<(i64, String, String, Option<String>)> = db
                .query_row(
                    "SELECT seq, owner_account_id, kind, invite_url FROM listings WHERE slug = ?1",
                    [slug],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((listing_seq, owner, kind_str, old_invite)) = existing else {
                return Ok(EditListingOutcome::NotFound);
            };
            if owner != account_id {
                return Ok(EditListingOutcome::NotOwner);
            }
            let kind = ListingKind::parse(&kind_str).expect("DB enforces valid listing kind");
            if (edit.invite_url.is_some() || edit.members.is_some()) && kind != ListingKind::Discord
            {
                return Ok(EditListingOutcome::InvalidFieldForKind(
                    "Only Discord listings have `invite_url` or `members`.",
                ));
            }
            if (edit.cadence.is_some() || edit.next_sessions.is_some())
                && kind != ListingKind::Playgroup
            {
                return Ok(EditListingOutcome::InvalidFieldForKind(
                    "Only Playgroup listings have `cadence` or `next_sessions`.",
                ));
            }
            if edit.galaxies.is_some() && kind == ListingKind::Guild {
                return Ok(EditListingOutcome::InvalidFieldForKind(
                    "A guild has chapters instead of `galaxies`.",
                ));
            }

            if edit.next_sessions.is_some() {
                let subscribers = Subscribers::OfListing(listing_seq);
                deliver_due(db, subscribers, &BTreeMap::new(), now)?;
            }
            let update_members = edit.members.is_some();
            let new_members = edit.members.flatten();
            db.execute(
                "UPDATE listings SET
                     name = coalesce(:name, name),
                     blurb = coalesce(:blurb, blurb),
                     invite_url = coalesce(:invite_url, invite_url),
                     members = CASE WHEN :update_members THEN :members ELSE members END,
                     cadence = coalesce(:cadence, cadence)
                 WHERE slug = :slug",
                named_params! {
                    ":name": edit.name,
                    ":blurb": edit.blurb,
                    ":invite_url": edit.invite_url,
                    ":update_members": update_members,
                    ":members": new_members,
                    ":cadence": edit.cadence,
                    ":slug": slug,
                },
            )?;
            if edit.invite_url.is_some() && edit.invite_url != old_invite {
                db.execute(
                    "DELETE FROM discord_confirmations WHERE listing_slug = ?1",
                    [slug],
                )?;
            }
            if let Some(tags) = &edit.tags {
                write_listing_tags(db, slug, tags)?;
            }
            if let Some(galaxies) = &edit.galaxies {
                write_listing_galaxies(db, slug, galaxies)?;
            }
            if let Some(sessions) = &edit.next_sessions {
                write_playgroup_sessions(db, slug, sessions)?;
            }
            let listing =
                read_listing_row(db, slug, false, &network)?.expect("updated listing exists");
            Ok(EditListingOutcome::Updated(listing))
        })
    }

    fn delete_listing(&self, account_id: &str, slug: &str) -> Result<DeleteOutcome, StoreError> {
        self.write(|db| {
            let owner: Option<String> = db
                .query_row(
                    "SELECT owner_account_id FROM listings WHERE slug = ?1",
                    [slug],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(owner) = owner else {
                return Ok(DeleteOutcome::NotFound);
            };
            if owner != account_id {
                return Ok(DeleteOutcome::NotOwner);
            }
            db.execute("DELETE FROM listings WHERE slug = ?1", [slug])?;
            Ok(DeleteOutcome::Deleted)
        })
    }

    fn community_next_session(
        &self,
        slug: &str,
        now: u64,
    ) -> Result<Option<(String, String, u64)>, StoreError> {
        self.read(|db| {
            db.query_row(
                "SELECT l.name,
                        CASE WHEN l.blurb != '' THEN l.blurb ELSE coalesce(l.cadence, '') END,
                        ps.starts_at
                 FROM public_listings l
                 JOIN playgroup_sessions ps ON ps.listing_slug = l.slug
                 WHERE l.slug = ?1 AND l.kind = 'playgroup' AND ps.starts_at > ?2
                 ORDER BY ps.starts_at ASC
                 LIMIT 1",
                params![slug, now],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
        })
    }

    fn public_names(
        &self,
        slugs: &BTreeSet<&str>,
        now: u64,
    ) -> Result<BTreeMap<String, String>, StoreError> {
        self.read(|db| {
            db.prepare_cached(
                "SELECT slug, name FROM public_listings
                 WHERE slug IN (SELECT value FROM json_each(?1))
                   AND (kind != 'looking_for' OR expires_at > ?2)",
            )?
            .query_map(params![json!(slugs).to_string(), now], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect()
        })
    }

    fn community_tags(
        &self,
        slugs: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, Vec<Tag>>, StoreError> {
        self.read(|db| {
            let network = read_network_tags(db)?;
            let mut tags_of: BTreeMap<String, Vec<Tag>> = BTreeMap::new();
            let mut statement = db.prepare_cached(
                "SELECT lt.listing_slug, lt.tag_id
                 FROM listing_tags lt
                 JOIN public_listings l ON l.slug = lt.listing_slug
                 WHERE lt.listing_slug IN (SELECT value FROM json_each(?1))
                 ORDER BY lt.listing_slug, lt.pos",
            )?;
            let mut rows = statement.query([json!(slugs).to_string()])?;
            while let Some(row) = rows.next()? {
                let tag_id: String = row.get(1)?;
                let tags = tags_of.entry(row.get(0)?).or_default();
                tags.push(tags::to_tag(&tag_id, &network));
            }
            Ok(tags_of)
        })
    }

    fn claim_chapter(
        &self,
        account_id: &str,
        slug: &str,
        galaxy_id: &str,
        name: Option<&str>,
        now: u64,
    ) -> Result<ClaimChapterOutcome, StoreError> {
        self.write(|db| {
            let listing: Option<(String, String, String)> = db
                .query_row(
                    "SELECT owner_account_id, kind, name FROM public_listings WHERE slug = ?1",
                    [slug],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((owner, kind, guild_name)) = listing else {
                return Ok(ClaimChapterOutcome::NotFound);
            };
            if owner != account_id {
                return Ok(ClaimChapterOutcome::NotOwner);
            }
            if kind != ListingKind::Guild.as_str() {
                return Ok(ClaimChapterOutcome::NotAGuild);
            }
            let chapter_name = name.unwrap_or(&guild_name).to_owned();
            let inserted = db.execute(
                "INSERT INTO chapters (listing_slug, galaxy_id, name, confirmed, claimed_at)
                 VALUES (?1, ?2, ?3, 0, ?4)
                 ON CONFLICT (listing_slug, galaxy_id) DO NOTHING",
                params![slug, galaxy_id, chapter_name, now],
            )?;
            if inserted == 0 {
                return Ok(ClaimChapterOutcome::AlreadyExists);
            }
            Ok(ClaimChapterOutcome::Claimed(ChapterClaim {
                slug: slug.to_owned(),
                guild_name,
                chapter_name,
                galaxy_id: galaxy_id.to_owned(),
                claimed_at_unix: now,
            }))
        })
    }

    fn pending_chapters(&self, galaxy_id: &str) -> Result<Vec<ChapterClaim>, StoreError> {
        self.read(|db| {
            db.prepare(
                "SELECT c.listing_slug, l.name, c.name, c.galaxy_id, c.claimed_at
                 FROM chapters c
                 JOIN public_listings l ON l.slug = c.listing_slug
                 WHERE c.galaxy_id = ?1 AND c.confirmed = 0 AND l.kind = 'guild'
                 ORDER BY c.seq ASC",
            )?
            .query_map([galaxy_id], chapter_claim)?
            .collect()
        })
    }

    fn confirm_chapter(
        &self,
        galaxy_id: &str,
        slug: &str,
        confirm: &ConfirmChapter,
        now: u64,
    ) -> Result<Option<Chapter>, StoreError> {
        self.write(|db| {
            let exists: bool = db.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM chapters c
                     JOIN public_listings l ON l.slug = c.listing_slug
                     WHERE c.listing_slug = ?1 AND c.galaxy_id = ?2 AND l.kind = 'guild'
                 )",
                [slug, galaxy_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(None);
            }
            db.execute(
                "UPDATE chapters SET
                     confirmed = 1,
                     origin_guild_id = :origin_guild_id,
                     members = :members,
                     name = coalesce(:name, name),
                     confirmed_at = :now
                 WHERE listing_slug = :slug AND galaxy_id = :galaxy_id",
                named_params! {
                    ":origin_guild_id": confirm.origin_guild_id,
                    ":members": confirm.members,
                    ":name": confirm.name,
                    ":now": now,
                    ":slug": slug,
                    ":galaxy_id": galaxy_id,
                },
            )?;
            db.query_row(
                "SELECT galaxy_id, name, members FROM chapters
                 WHERE listing_slug = ?1 AND galaxy_id = ?2",
                [slug, galaxy_id],
                |row| {
                    Ok(Chapter {
                        galaxy_id: row.get(0)?,
                        name: row.get(1)?,
                        members: row.get(2)?,
                    })
                },
            )
            .optional()
        })
    }

    fn withdraw_chapter(&self, galaxy_id: &str, slug: &str) -> Result<bool, StoreError> {
        self.write(|db| {
            let removed = db.execute(
                "DELETE FROM chapters WHERE listing_slug = ?1 AND galaxy_id = ?2",
                [slug, galaxy_id],
            )?;
            Ok(removed == 1)
        })
    }

    fn confirm_discord(
        &self,
        galaxy_id: &str,
        slug: &str,
        invite_url: &str,
        now: u64,
    ) -> Result<ConfirmDiscordOutcome, StoreError> {
        self.write(|db| {
            let listing: Option<(String, Option<String>)> = db
                .query_row(
                    "SELECT kind, invite_url FROM public_listings WHERE slug = ?1",
                    [slug],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((kind, current_invite)) = listing else {
                return Ok(ConfirmDiscordOutcome::NotFound);
            };
            if kind != ListingKind::Discord.as_str() {
                return Ok(ConfirmDiscordOutcome::NotADiscord);
            }
            if current_invite.as_deref() != Some(invite_url) {
                return Ok(ConfirmDiscordOutcome::InviteChanged);
            }
            db.execute(
                "INSERT INTO discord_confirmations (listing_slug, galaxy_id, confirmed_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (listing_slug, galaxy_id) DO UPDATE SET confirmed_at = excluded.confirmed_at",
                params![slug, galaxy_id, now],
            )?;
            Ok(ConfirmDiscordOutcome::Confirmed)
        })
    }

    fn withdraw_discord_confirmation(
        &self,
        galaxy_id: &str,
        slug: &str,
    ) -> Result<bool, StoreError> {
        self.write(|db| {
            let removed = db.execute(
                "DELETE FROM discord_confirmations WHERE listing_slug = ?1 AND galaxy_id = ?2",
                [slug, galaxy_id],
            )?;
            Ok(removed == 1)
        })
    }

    fn set_membership(
        &self,
        account_id: &str,
        slug: &str,
        update: &MembershipUpdate,
    ) -> Result<MembershipOutcome, StoreError> {
        self.write(|db| {
            let kind: Option<String> = db
                .query_row(
                    "SELECT kind FROM public_listings WHERE slug = ?1",
                    [slug],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(kind_str) = kind else {
                return Ok(MembershipOutcome::ListingNotFound);
            };
            let kind = ListingKind::parse(&kind_str).expect("valid kind");
            if kind == ListingKind::LookingFor {
                return Ok(MembershipOutcome::NotAGuild);
            }
            if update.on_roster && kind != ListingKind::Guild {
                return Ok(MembershipOutcome::NotAGuild);
            }

            if let Some(shell_id) = &update.shell_id {
                let shell: Option<(String, Option<String>)> = db
                    .query_row(
                        "SELECT s.galaxy_id, s.origin_guild_id
                         FROM shells s
                         WHERE s.shell_id = ?1 AND s.account_id = ?2 AND s.unlinked_at IS NULL",
                        [shell_id.as_str(), account_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((galaxy_id, origin_guild_id)) = shell else {
                    return Ok(MembershipOutcome::ShellNotFound);
                };
                if kind == ListingKind::Guild {
                    let Some(origin_guild_id) = origin_guild_id else {
                        return Ok(MembershipOutcome::NotAGuildMember);
                    };
                    let matches: bool = db.query_row(
                        "SELECT EXISTS (
                             SELECT 1 FROM chapters
                             WHERE listing_slug = ?1
                               AND galaxy_id = ?2
                               AND confirmed = 1
                               AND origin_guild_id = ?3
                         )",
                        [slug, &galaxy_id, &origin_guild_id],
                        |row| row.get(0),
                    )?;
                    if !matches {
                        return Ok(MembershipOutcome::NotAGuildMember);
                    }
                }
            } else if update.on_roster {
                return Ok(MembershipOutcome::NotAGuildMember);
            }

            db.execute(
                "INSERT INTO memberships (account_id, listing_slug, shell_id, on_roster, on_passport,
                                          choice)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (account_id, listing_slug) DO UPDATE SET
                     shell_id = excluded.shell_id,
                     on_roster = excluded.on_roster,
                     on_passport = excluded.on_passport,
                     choice = excluded.choice",
                params![
                    account_id,
                    slug,
                    update.shell_id,
                    update.on_roster,
                    update.on_passport,
                    next_number(db)?,
                ],
            )?;
            Ok(MembershipOutcome::Saved)
        })
    }

    fn delete_membership(&self, account_id: &str, slug: &str) -> Result<bool, StoreError> {
        self.write(|db| {
            let removed = db.execute(
                "DELETE FROM memberships WHERE account_id = ?1 AND listing_slug = ?2",
                [account_id, slug],
            )?;
            Ok(removed == 1)
        })
    }

    fn public_roster(
        &self,
        slug: &str,
        limit: u32,
        after: Option<&str>,
    ) -> Result<Option<(Vec<RosterEntry>, Option<String>)>, StoreError> {
        self.read(|db| {
            let is_guild: bool = db.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM public_listings WHERE slug = ?1 AND kind = 'guild'
                 )",
                [slug],
                |row| row.get(0),
            )?;
            if !is_guild {
                return Ok(None);
            }
            let limit = limit.clamp(1, MAX_PAGE) as usize;
            let mut entries: Vec<RosterEntry> = db
                .prepare(
                    "SELECT a.handle, a.display_name, ps.shell_id, ps.galaxy_id, ps.name, ps.title
                     FROM memberships m
                     JOIN public_shells ps
                       ON ps.shell_id = m.shell_id AND ps.account_id = m.account_id
                     JOIN accounts a ON a.account_id = m.account_id
                     JOIN chapters c
                       ON c.listing_slug = m.listing_slug
                      AND c.galaxy_id = ps.galaxy_id
                      AND c.confirmed = 1
                      AND c.origin_guild_id = ps.origin_guild_id
                     WHERE m.listing_slug = :slug
                       AND m.on_roster = 1
                       AND (:after IS NULL OR a.handle > :after)
                       AND NOT EXISTS (
                           SELECT 1 FROM hidden_items
                           WHERE kind = 'passport' AND id = a.handle
                       )
                     ORDER BY a.handle
                     LIMIT :limit_plus_one",
                )?
                .query_map(
                    named_params! {
                        ":slug": slug,
                        ":after": after,
                        ":limit_plus_one": (limit + 1) as i64,
                    },
                    |row| {
                        Ok(RosterEntry {
                            person: PersonRef {
                                handle: row.get(0)?,
                                name: row.get(1)?,
                            },
                            character: PublicCharacter {
                                shell_id: row.get(2)?,
                                galaxy_id: row.get(3)?,
                                name: row.get(4)?,
                                title: row.get(5)?,
                            },
                        })
                    },
                )?
                .collect::<Result<_, _>>()?;
            let has_more = entries.len() > limit;
            entries.truncate(limit);
            let last = entries.last().filter(|_| has_more);
            let next = last.map(|entry| entry.person.handle.clone());
            Ok(Some((entries, next)))
        })
    }

    fn add_reply(
        &self,
        sender_account_id: &str,
        sender_handle: &str,
        slug: &str,
        message: &str,
        now: u64,
    ) -> Result<ReplyOutcome, StoreError> {
        self.write(|db| {
            let listing: Option<(i64, String, String, String, Option<u64>)> = db
                .query_row(
                    "SELECT seq, owner_account_id, kind, name, expires_at
                     FROM public_listings WHERE slug = ?1",
                    [slug],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?;
            let Some((listing_seq, recipient_account_id, kind, listing_name, expires_at)) = listing
            else {
                return Ok(ReplyOutcome::NotFound);
            };
            if kind != ListingKind::LookingFor.as_str() {
                return Ok(ReplyOutcome::NotANotice);
            }
            if expires_at.is_none_or(|exp| exp <= now) {
                return Ok(ReplyOutcome::NotFound);
            }
            let reply_id = random_id();
            let inserted = db.execute(
                "INSERT INTO notice_replies
                     (reply_id, listing_seq, listing_slug, listing_name, recipient_account_id,
                      sender_account_id, sender_handle, message, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (listing_seq, sender_account_id) DO NOTHING",
                params![
                    reply_id,
                    listing_seq,
                    slug,
                    listing_name,
                    recipient_account_id,
                    sender_account_id,
                    sender_handle,
                    message,
                    now,
                ],
            )?;
            if inserted == 0 {
                return Ok(ReplyOutcome::AlreadyReplied);
            }
            Ok(ReplyOutcome::Sent(reply_id))
        })
    }

    fn upsert_origin_story(
        &self,
        galaxy_id: &str,
        story_id: &str,
        story: &NewStory,
        now: u64,
    ) -> Result<OriginStoryOutcome, StoreError> {
        self.write(|db| {
            let network = read_network_tags(db)?;
            let existing: Option<Option<String>> = db
                .query_row(
                    "SELECT owner_galaxy_id FROM stories WHERE story_id = ?1",
                    [story_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(owner_galaxy) = &existing {
                if owner_galaxy.as_deref() != Some(galaxy_id) {
                    return Ok(OriginStoryOutcome::NotOwner);
                }
            }
            if let Some(slug) = &story.community_slug {
                let kind: Option<String> = db
                    .query_row(
                        "SELECT kind FROM public_listings WHERE slug = ?1",
                        [slug],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(kind) = kind else {
                    return Ok(OriginStoryOutcome::CommunityNotFound);
                };
                if story.section == Section::Guild {
                    if kind != ListingKind::Guild.as_str() {
                        return Ok(OriginStoryOutcome::NoConfirmedChapter);
                    }
                    let confirmed: bool = db.query_row(
                        "SELECT EXISTS (
                             SELECT 1 FROM chapters
                             WHERE listing_slug = ?1 AND galaxy_id = ?2 AND confirmed = 1
                         )",
                        [slug.as_str(), galaxy_id],
                        |row| row.get(0),
                    )?;
                    if !confirmed {
                        return Ok(OriginStoryOutcome::NoConfirmedChapter);
                    }
                }
            } else if story.section == Section::Guild {
                return Ok(OriginStoryOutcome::NoConfirmedChapter);
            }

            let section = section_str(story.section).expect("origin story section is storable");
            let created = existing.is_none();
            if created {
                db.execute(
                    "INSERT INTO stories
                         (story_id, galaxy_id, owner_galaxy_id, owner_account_id, section,
                          headline, summary, link, community_slug, published_at)
                     VALUES (?1, ?2, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        story_id,
                        galaxy_id,
                        section,
                        story.headline,
                        story.summary,
                        story.link,
                        story.community_slug,
                        now,
                    ],
                )?;
            } else {
                db.execute(
                    "UPDATE stories SET
                         section = ?2,
                         headline = ?3,
                         summary = ?4,
                         link = ?5,
                         community_slug = ?6
                     WHERE story_id = ?1",
                    params![
                        story_id,
                        section,
                        story.headline,
                        story.summary,
                        story.link,
                        story.community_slug,
                    ],
                )?;
            }
            write_story_tags(db, story_id, &story.tags)?;
            let saved = read_story(db, story_id, &network)?;
            Ok(if created {
                OriginStoryOutcome::Created(saved)
            } else {
                OriginStoryOutcome::Updated(saved)
            })
        })
    }

    fn delete_origin_story(
        &self,
        galaxy_id: &str,
        story_id: &str,
    ) -> Result<DeleteOutcome, StoreError> {
        self.write(|db| {
            let owner: Option<Option<String>> = db
                .query_row(
                    "SELECT owner_galaxy_id FROM stories WHERE story_id = ?1",
                    [story_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(owner) = owner else {
                return Ok(DeleteOutcome::NotFound);
            };
            if owner.as_deref() != Some(galaxy_id) {
                return Ok(DeleteOutcome::NotOwner);
            }
            db.execute("DELETE FROM stories WHERE story_id = ?1", [story_id])?;
            Ok(DeleteOutcome::Deleted)
        })
    }

    fn create_guild_story(
        &self,
        account_id: &str,
        slug: &str,
        story: &NewStory,
        now: u64,
    ) -> Result<GuildStoryOutcome, StoreError> {
        self.write(|db| {
            let network = read_network_tags(db)?;
            let listing: Option<(String, String)> = db
                .query_row(
                    "SELECT owner_account_id, kind FROM public_listings WHERE slug = ?1",
                    [slug],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((owner, kind)) = listing else {
                return Ok(GuildStoryOutcome::NotFound);
            };
            if kind != ListingKind::Guild.as_str() {
                return Ok(GuildStoryOutcome::NotAGuild);
            }
            if owner != account_id {
                return Ok(GuildStoryOutcome::NotOwner);
            }
            let confirmed: bool = db.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM chapters
                     WHERE listing_slug = ?1 AND galaxy_id = ?2 AND confirmed = 1
                 )",
                [slug, story.galaxy_id.as_str()],
                |row| row.get(0),
            )?;
            if !confirmed {
                return Ok(GuildStoryOutcome::NoConfirmedChapter);
            }
            let story_id = random_id();
            db.execute(
                "INSERT INTO stories
                     (story_id, galaxy_id, owner_galaxy_id, owner_account_id, section,
                      headline, summary, link, community_slug, published_at)
                 VALUES (?1, ?2, NULL, ?3, 'guild', ?4, ?5, ?6, ?7, ?8)",
                params![
                    story_id,
                    story.galaxy_id,
                    account_id,
                    story.headline,
                    story.summary,
                    story.link,
                    slug,
                    now,
                ],
            )?;
            write_story_tags(db, &story_id, &story.tags)?;
            let saved = read_story(db, &story_id, &network)?;
            Ok(GuildStoryOutcome::Created(saved))
        })
    }

    fn public_stories(
        &self,
        filter: &StoryFilter,
        before: Option<StoryKey>,
        limit: u32,
    ) -> Result<Vec<StoredStoryRow>, StoreError> {
        self.read(|db| {
            let before = before.unwrap_or(NEWEST);
            let (query, values) = filtered_query(filter, &before, &limit);
            read_page_of_stories(db, &query, &values)
        })
    }

    fn followed_stories(
        &self,
        follows: &[Target],
        before: Option<StoryKey>,
        limit: u32,
    ) -> Result<Vec<StoredStoryRow>, StoreError> {
        self.read(|db| {
            let (published_at, seq) = before.unwrap_or(NEWEST);
            let values = named_params! {
                ":follows": json!(follows).to_string(),
                ":published_at": published_at,
                ":seq": seq,
                ":limit": limit,
            };
            read_page_of_stories(db, FOLLOWED_QUERY, values)
        })
    }

    fn hidden(
        &self,
        kind: HiddenKind,
        ids: &BTreeSet<&str>,
    ) -> Result<BTreeSet<String>, StoreError> {
        self.read(|db| {
            db.prepare_cached(
                "SELECT id FROM hidden_items
                 WHERE kind = ?1 AND id IN (SELECT value FROM json_each(?2))",
            )?
            .query_map([kind.as_str(), &json!(ids).to_string()], |row| row.get(0))?
            .collect()
        })
    }

    fn list_follows(&self, account_id: &str) -> Result<Vec<Target>, StoreError> {
        self.read(|db| read_targets(db, "follows", account_id))
    }

    fn add_follow(&self, account_id: &str, target: &Target, now: u64) -> Result<bool, StoreError> {
        let (kind, id) = target_parts(target);
        self.write(|db| {
            let Some(listing_seq) = target_listing(db, target, now)? else {
                return Ok(false);
            };
            db.execute(
                "INSERT OR IGNORE INTO follows (account_id, target_kind, target_id, listing_seq)
                 VALUES (?1, ?2, ?3, ?4)",
                params![account_id, kind, id, listing_seq],
            )?;
            Ok(true)
        })
    }

    fn remove_follow(&self, account_id: &str, target: &Target) -> Result<(), StoreError> {
        let (kind, id) = target_parts(target);
        self.write(|db| {
            db.execute(
                "DELETE FROM follows WHERE account_id = ?1 AND target_kind = ?2 AND target_id = ?3",
                [account_id, kind, id],
            )?;
            Ok(())
        })
    }

    fn list_reminders(&self, account_id: &str) -> Result<Vec<Target>, StoreError> {
        self.read(|db| read_targets(db, "reminders", account_id))
    }

    fn add_reminder(
        &self,
        account_id: &str,
        target: &Target,
        now: u64,
    ) -> Result<bool, StoreError> {
        let (kind, id) = target_parts(target);
        self.write(|db| {
            let Some(listing_seq) = target_listing(db, target, now)? else {
                return Ok(false);
            };
            db.execute(
                "INSERT OR IGNORE INTO reminders
                     (account_id, target_kind, target_id, listing_seq, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![account_id, kind, id, listing_seq, now],
            )?;
            Ok(true)
        })
    }

    fn remove_reminder(&self, account_id: &str, target: &Target) -> Result<(), StoreError> {
        let (kind, id) = target_parts(target);
        self.write(|db| {
            db.execute(
                "DELETE FROM reminders
                 WHERE account_id = ?1 AND target_kind = ?2 AND target_id = ?3",
                [account_id, kind, id],
            )?;
            Ok(())
        })
    }

    fn inbox(
        &self,
        account_id: &str,
        space_names: &BTreeMap<String, String>,
        before: Option<InboxKey>,
        limit: u32,
        now: u64,
    ) -> Result<(Vec<InboxItem>, Option<InboxKey>), StoreError> {
        self.write(|db| {
            deliver_due(db, Subscribers::Account(account_id), space_names, now)?;
            let limit = limit.clamp(1, MAX_PAGE);
            let mut items = read_inbox(db, account_id, before, Some(limit + 1))?;
            let has_more = items.len() > limit as usize;
            items.truncate(limit as usize);
            let next = items.last().filter(|_| has_more).map(|(key, _)| *key);
            Ok((items.into_iter().map(|(_, item)| item).collect(), next))
        })
    }
}

/// The newest public listings and stories, for readers that have no page of their own to go on from.
impl DirectoryReader for SqliteStore {
    fn listings(&self, tag: Option<&str>, limit: u32) -> Result<Vec<Listing>, StoreError> {
        let filter = ListingFilter {
            tag: tag.map(str::to_owned),
            ..ListingFilter::default()
        };
        let (listings, _) = self.public_listings(&filter, limit, None, self.clock.now())?;
        Ok(listings)
    }

    fn stories(&self, limit: u32, now_unix: u64) -> Result<Vec<Story>, StoreError> {
        let from_now = (now_unix.saturating_add(1), i64::MIN);
        let limit = limit.clamp(1, MAX_PAGE);
        let rows = self.public_stories(&StoryFilter::default(), Some(from_now), limit)?;
        Ok(rows.into_iter().map(|row| row.story).collect())
    }
}

impl ChapterDirectory for SqliteStore {
    fn is_chapter(
        &self,
        slug: &str,
        galaxy_id: &str,
        origin_guild_id: &str,
    ) -> Result<bool, StoreError> {
        self.read(|db| {
            db.query_row(
                "SELECT EXISTS (
                     SELECT 1
                     FROM chapters c
                     JOIN public_listings l ON l.slug = c.listing_slug
                     WHERE c.listing_slug = ?1
                       AND c.galaxy_id = ?2
                       AND c.confirmed = 1
                       AND c.origin_guild_id = ?3
                       AND l.kind = 'guild'
                 )",
                [slug, galaxy_id, origin_guild_id],
                |row| row.get(0),
            )
        })
    }
}

/// Communities this account shows on its Passport. One joined through a Character Shell counts only
/// while that shell is public.
pub(super) fn passport_communities(
    db: &Transaction,
    account_id: &str,
) -> rusqlite::Result<Vec<CommunityRef>> {
    db.prepare(
        "SELECT l.slug, l.name
         FROM memberships m
         JOIN public_listings l ON l.slug = m.listing_slug
         WHERE m.account_id = ?1
           AND m.on_passport = 1
           AND l.kind != 'looking_for'
           AND (
               m.shell_id IS NULL
               OR EXISTS (
                   SELECT 1 FROM public_shells ps
                   WHERE ps.shell_id = m.shell_id
                     AND ps.account_id = m.account_id
                     AND (
                         l.kind != 'guild'
                         OR EXISTS (
                             SELECT 1 FROM chapters c
                             WHERE c.listing_slug = l.slug
                               AND c.galaxy_id = ps.galaxy_id
                               AND c.confirmed = 1
                               AND c.origin_guild_id = ps.origin_guild_id
                         )
                     )
               )
           )
         ORDER BY m.seq ASC",
    )?
    .query_map([account_id], |row| {
        Ok(CommunityRef {
            slug: row.get(0)?,
            name: row.get(1)?,
        })
    })?
    .collect()
}

/// Everything the directory holds of an account, for its owner: also what the operator hid, and
/// without a limit. Reminders that have fallen due are delivered first, as for a look at the inbox.
pub(super) fn export(
    db: &Transaction,
    account_id: &str,
    space_names: &BTreeMap<String, String>,
    now: u64,
) -> rusqlite::Result<serde_json::Value> {
    deliver_due(db, Subscribers::Account(account_id), space_names, now)?;
    let network = read_network_tags(db)?;
    let slugs: Vec<String> = db
        .prepare("SELECT slug FROM listings WHERE owner_account_id = ?1 ORDER BY seq DESC")?
        .query_map([account_id], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let mut listings = Vec::with_capacity(slugs.len());
    for slug in slugs {
        listings.extend(read_listing_row(db, &slug, false, &network)?);
    }
    let chapter_claims: Vec<ChapterClaim> = db
        .prepare(
            "SELECT c.listing_slug, l.name, c.name, c.galaxy_id, c.claimed_at
             FROM chapters c JOIN listings l ON l.slug = c.listing_slug
             WHERE l.owner_account_id = ?1 AND c.confirmed = 0
             ORDER BY c.seq",
        )?
        .query_map([account_id], chapter_claim)?
        .collect::<Result<_, _>>()?;
    let memberships: Vec<serde_json::Value> = db
        .prepare(
            "SELECT listing_slug, shell_id, on_roster, on_passport
             FROM memberships WHERE account_id = ?1 ORDER BY seq ASC",
        )?
        .query_map([account_id], |row| {
            Ok(json!({
                "slug": row.get::<_, String>(0)?,
                "shell_id": row.get::<_, Option<String>>(1)?,
                "on_roster": row.get::<_, bool>(2)?,
                "on_passport": row.get::<_, bool>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let events: Vec<serde_json::Value> = db
        .prepare(
            "SELECT event_id, space_id, starts_at, ends_at, hosted
             FROM space_events WHERE account_id = ?1 ORDER BY starts_at, event_id",
        )?
        .query_map([account_id], |row| {
            Ok(json!({
                "event_id": row.get::<_, String>(0)?,
                "space_id": row.get::<_, String>(1)?,
                "starts_at_unix": row.get::<_, u64>(2)?,
                "ends_at_unix": row.get::<_, u64>(3)?,
                "hosted": row.get::<_, bool>(4)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let spaces: Vec<serde_json::Value> = db
        .prepare(
            "SELECT space_id, name, blurb, build, access, community_slug, listed, state
             FROM creator_spaces WHERE account_id = ?1 ORDER BY seq",
        )?
        .query_map([account_id], |row| {
            Ok(json!({
                "space_id": row.get::<_, String>(0)?,
                "name": row.get::<_, String>(1)?,
                "blurb": row.get::<_, String>(2)?,
                "build": super::passports::from_json::<serde_json::Value>(row, "build")?,
                "access": row.get::<_, String>(4)?,
                "community": row.get::<_, Option<String>>(5)?,
                "listed": row.get::<_, bool>(6)?,
                "state": row.get::<_, String>(7)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let stories: Vec<Story> = read_stories(db, "s.owner_account_id = ?1", &account_id, &network)?
        .into_iter()
        .map(|row| row.story)
        .collect();
    let inbox: Vec<InboxItem> = read_inbox(db, account_id, None, None)?
        .into_iter()
        .map(|(_, item)| item)
        .collect();
    Ok(json!({
        "listings": listings,
        "chapter_claims": chapter_claims,
        "memberships": memberships,
        "stories": stories,
        "events": events,
        "spaces": spaces,
        "follows": read_targets(db, "follows", account_id)?,
        "reminders": read_targets(db, "reminders", account_id)?,
        "inbox": inbox,
    }))
}

fn chapter_claim(row: &Row) -> rusqlite::Result<ChapterClaim> {
    Ok(ChapterClaim {
        slug: row.get(0)?,
        guild_name: row.get(1)?,
        chapter_name: row.get(2)?,
        galaxy_id: row.get(3)?,
        claimed_at_unix: row.get(4)?,
    })
}

pub(super) fn read_network_tags(db: &Transaction) -> rusqlite::Result<Vec<Tag>> {
    db.prepare("SELECT id, label FROM network_tags ORDER BY seq ASC")?
        .query_map([], |row| {
            Ok(Tag {
                id: row.get(0)?,
                label: row.get(1)?,
            })
        })?
        .collect()
}

fn pick_slug(db: &Transaction, base: &str, explicit: bool) -> rusqlite::Result<Option<String>> {
    let taken = |candidate: &str| -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS (SELECT 1 FROM listings WHERE slug = ?1)
                 OR EXISTS (SELECT 1 FROM retired_slugs WHERE slug = ?1)",
            [candidate],
            |row| row.get(0),
        )
    };
    if !taken(base)? {
        return Ok(Some(base.to_owned()));
    }
    if explicit {
        return Ok(None);
    }
    let prefix: String = base.chars().take(40).collect();
    let prefix = prefix.trim_end_matches('-');
    for _ in 0..8 {
        let suffix: String = random_id()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(6)
            .map(|ch| ch.to_ascii_lowercase())
            .collect();
        let candidate = format!("{prefix}-{suffix}");
        if !taken(&candidate)? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn write_listing_tags(db: &Transaction, slug: &str, tags: &[Tag]) -> rusqlite::Result<()> {
    db.execute("DELETE FROM listing_tags WHERE listing_slug = ?1", [slug])?;
    for (pos, tag) in tags.iter().enumerate() {
        db.execute(
            "INSERT INTO listing_tags (listing_slug, pos, tag_id) VALUES (?1, ?2, ?3)",
            params![slug, pos as i64, tag.id],
        )?;
    }
    Ok(())
}

fn write_listing_galaxies(
    db: &Transaction,
    slug: &str,
    galaxies: &[String],
) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM listing_galaxies WHERE listing_slug = ?1",
        [slug],
    )?;
    for (pos, galaxy_id) in galaxies.iter().enumerate() {
        db.execute(
            "INSERT INTO listing_galaxies (listing_slug, pos, galaxy_id) VALUES (?1, ?2, ?3)",
            params![slug, pos as i64, galaxy_id],
        )?;
    }
    Ok(())
}

fn write_playgroup_sessions(
    db: &Transaction,
    slug: &str,
    sessions: &[u64],
) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM playgroup_sessions WHERE listing_slug = ?1",
        [slug],
    )?;
    for starts_at in sessions {
        db.execute(
            "INSERT OR IGNORE INTO playgroup_sessions (listing_slug, starts_at) VALUES (?1, ?2)",
            params![slug, *starts_at],
        )?;
    }
    Ok(())
}

fn write_story_tags(db: &Transaction, story_id: &str, tags: &[Tag]) -> rusqlite::Result<()> {
    db.execute("DELETE FROM story_tags WHERE story_id = ?1", [story_id])?;
    for (pos, tag) in tags.iter().enumerate() {
        db.execute(
            "INSERT INTO story_tags
                 (story_id, pos, tag_id, galaxy_id, community_slug, published_at, story_seq)
             SELECT story_id, ?2, ?3, galaxy_id, community_slug, published_at, seq
             FROM stories WHERE story_id = ?1",
            params![story_id, pos as i64, tag.id],
        )?;
    }
    Ok(())
}

fn read_listing_row(
    db: &Transaction,
    slug: &str,
    public_only: bool,
    network: &[Tag],
) -> rusqlite::Result<Option<Listing>> {
    let table = if public_only {
        "public_listings"
    } else {
        "listings"
    };
    let query = format!(
        "SELECT l.slug, l.kind, l.name, l.blurb, l.invite_url, l.members, l.cadence, l.expires_at,
                a.handle, a.display_name
         FROM {table} l
         JOIN accounts a ON a.account_id = l.owner_account_id
         WHERE l.slug = ?1"
    );
    let base: Option<(
        String,
        String,
        String,
        String,
        Option<String>,
        Option<u32>,
        Option<String>,
        Option<u64>,
        PersonRef,
    )> = db
        .query_row(&query, [slug], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                PersonRef {
                    handle: row.get(8)?,
                    name: row.get(9)?,
                },
            ))
        })
        .optional()?;
    let Some((slug, kind_str, name, blurb, invite_url, members, cadence, expires_at, posted_by)) =
        base
    else {
        return Ok(None);
    };

    let tags: Vec<Tag> = db
        .prepare("SELECT tag_id FROM listing_tags WHERE listing_slug = ?1 ORDER BY pos ASC")?
        .query_map([&slug], |row| {
            let id: String = row.get(0)?;
            Ok(tags::to_tag(&id, network))
        })?
        .collect::<Result<_, _>>()?;

    let kind = ListingKind::parse(&kind_str).expect("valid kind");
    let detail = match kind {
        ListingKind::Guild => {
            let chapters: Vec<Chapter> = db
                .prepare(
                    "SELECT galaxy_id, name, members FROM chapters
                     WHERE listing_slug = ?1 AND confirmed = 1
                     ORDER BY seq ASC",
                )?
                .query_map([&slug], |row| {
                    Ok(Chapter {
                        galaxy_id: row.get(0)?,
                        name: row.get(1)?,
                        members: row.get(2)?,
                    })
                })?
                .collect::<Result<_, _>>()?;
            ListingDetail::Guild { chapters }
        }
        ListingKind::Discord => {
            let confirmed_by: Vec<String> = db
                .prepare(
                    "SELECT galaxy_id FROM discord_confirmations
                     WHERE listing_slug = ?1
                     ORDER BY seq ASC",
                )?
                .query_map([&slug], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            ListingDetail::Discord {
                invite_url: invite_url.unwrap_or_default(),
                members,
                galaxies: read_listing_galaxies(db, &slug)?,
                confirmed_by,
            }
        }
        ListingKind::Playgroup => {
            let galaxies = read_listing_galaxies(db, &slug)?;
            let next_sessions: Vec<u64> = db
                .prepare(
                    "SELECT starts_at FROM playgroup_sessions
                     WHERE listing_slug = ?1
                     ORDER BY starts_at ASC",
                )?
                .query_map([&slug], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            ListingDetail::Playgroup {
                galaxies,
                cadence: cadence.unwrap_or_default(),
                next_sessions,
            }
        }
        ListingKind::LookingFor => {
            let galaxies = read_listing_galaxies(db, &slug)?;
            ListingDetail::LookingFor {
                galaxies,
                expires_at_unix: expires_at.unwrap_or(0),
            }
        }
    };

    Ok(Some(Listing {
        slug,
        name,
        blurb,
        tags,
        posted_by,
        detail,
    }))
}

fn read_listing_galaxies(db: &Transaction, slug: &str) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT galaxy_id FROM listing_galaxies WHERE listing_slug = ?1 ORDER BY pos ASC")?
        .query_map([slug], |row| row.get(0))?
        .collect()
}

/// Before this key, there is every story.
const NEWEST: StoryKey = (i64::MAX as u64, i64::MAX);

/// Reads the stories of a page from the keys that `query` finds.
fn read_page_of_stories(
    db: &Transaction,
    query: &str,
    values: &[(&str, &dyn ToSql)],
) -> rusqlite::Result<Vec<StoredStoryRow>> {
    let page: Vec<i64> = db
        .prepare_cached(query)?
        .query_map(values, |row| row.get("seq"))?
        .collect::<Result<_, _>>()?;
    let network = read_network_tags(db)?;
    let these = "s.seq IN (SELECT value FROM json_each(?1))";
    read_stories(db, these, &json!(page).to_string(), &network)
}

/// The query for the keys of the newest `limit` public stories before `before` that pass `filter`,
/// and its parameters. Each combination of filters has an index in the order of the feed, so this
/// stops at the last story it needs.
fn filtered_query<'a>(
    filter: &'a StoryFilter,
    before: &'a StoryKey,
    limit: &'a u32,
) -> (String, Vec<(&'static str, &'a dyn ToSql)>) {
    let (from, published_at, seq) = match filter.tag {
        Some(_) => (
            "story_tags f CROSS JOIN public_stories s ON s.seq = f.story_seq",
            "f.published_at",
            "f.story_seq",
        ),
        None => ("public_stories f", "f.published_at", "f.seq"),
    };
    let mut conditions = format!("({published_at}, {seq}) < (:published_at, :seq)");
    let mut values: Vec<(&'static str, &'a dyn ToSql)> = vec![
        (":published_at", &before.0),
        (":seq", &before.1),
        (":limit", limit),
    ];
    for (column, name, value) in [
        ("tag_id", ":tag", &filter.tag),
        ("galaxy_id", ":galaxy", &filter.galaxy),
        ("community_slug", ":community", &filter.community),
    ] {
        if let Some(value) = value {
            conditions.push_str(&format!(" AND f.{column} = {name}"));
            values.push((name, value));
        }
    }
    let query = format!(
        "SELECT {published_at} AS published_at, {seq} AS seq FROM {from} WHERE {conditions}
         ORDER BY {published_at} DESC, {seq} DESC LIMIT :limit"
    );
    (query, values)
}

/// The keys of the newest `:limit` public stories before `(:published_at, :seq)` that one of
/// `:follows` brings. Each follow reads no more than a page from its index.
const FOLLOWED_QUERY: &str = "
    WITH follow (kind, id) AS (
        SELECT value ->> 'kind', value ->> 'id' FROM json_each(:follows)
    )
    SELECT s.published_at, s.seq FROM follow f CROSS JOIN stories s ON s.seq IN (
        SELECT t.story_seq
        FROM story_tags t CROSS JOIN public_stories p ON p.seq = t.story_seq
        WHERE t.tag_id = f.id AND (t.published_at, t.story_seq) < (:published_at, :seq)
        ORDER BY t.published_at DESC, t.story_seq DESC LIMIT :limit
    ) WHERE f.kind = 'tag'
    UNION
    SELECT s.published_at, s.seq FROM follow f CROSS JOIN stories s ON s.seq IN (
        SELECT p.seq FROM public_stories p
        WHERE p.galaxy_id = f.id AND (p.published_at, p.seq) < (:published_at, :seq)
        ORDER BY p.published_at DESC, p.seq DESC LIMIT :limit
    ) WHERE f.kind = 'galaxy'
    UNION
    SELECT s.published_at, s.seq FROM follow f CROSS JOIN stories s ON s.seq IN (
        SELECT p.seq FROM public_stories p
        WHERE p.community_slug = f.id AND (p.published_at, p.seq) < (:published_at, :seq)
        ORDER BY p.published_at DESC, p.seq DESC LIMIT :limit
    ) WHERE f.kind = 'community'
    ORDER BY 1 DESC, 2 DESC LIMIT :limit";

/// The stories that fit `condition`, which has one parameter, with their tags, newest first.
fn read_stories(
    db: &Transaction,
    condition: &str,
    value: &dyn ToSql,
    network: &[Tag],
) -> rusqlite::Result<Vec<StoredStoryRow>> {
    let query = format!(
        "SELECT s.seq, s.story_id, s.galaxy_id, s.section, s.headline, s.summary, s.link,
                s.published_at, l.slug, l.name,
                (SELECT json_group_array(tag_id) FROM (
                     SELECT tag_id FROM story_tags WHERE story_id = s.story_id ORDER BY pos
                ))
         FROM stories s
         LEFT JOIN listings l ON l.slug = s.community_slug
         WHERE {condition}
         ORDER BY s.published_at DESC, s.seq DESC"
    );
    db.prepare_cached(&query)?
        .query_map([value], |row| {
            let section: String = row.get(3)?;
            let community = match (row.get(8)?, row.get(9)?) {
                (Some(slug), Some(name)) => Some(CommunityRef { slug, name }),
                _ => None,
            };
            let tags: String = row.get(10)?;
            let tags: Vec<String> = serde_json::from_str(&tags).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    10,
                    rusqlite::types::Type::Text,
                    error.into(),
                )
            })?;
            Ok(StoredStoryRow {
                seq: row.get(0)?,
                story: Story {
                    story_id: row.get(1)?,
                    galaxy_id: Some(row.get(2)?),
                    section: parse_section(&section),
                    headline: row.get(4)?,
                    summary: row.get(5)?,
                    link: row.get(6)?,
                    published_at_unix: row.get(7)?,
                    tags: tags.iter().map(|id| tags::to_tag(id, network)).collect(),
                    community,
                    space_id: None,
                },
            })
        })?
        .collect()
}

/// A story that this transaction has just written.
fn read_story(db: &Transaction, story_id: &str, network: &[Tag]) -> rusqlite::Result<Story> {
    let story = read_stories(db, "s.story_id = ?1", &story_id, network)?.pop();
    Ok(story.ok_or(rusqlite::Error::QueryReturnedNoRows)?.story)
}

/// Follows or reminders, in the order they were added.
fn read_targets(db: &Transaction, table: &str, account_id: &str) -> rusqlite::Result<Vec<Target>> {
    db.prepare_cached(&format!(
        "SELECT target_kind, target_id FROM {table} WHERE account_id = ?1 ORDER BY seq"
    ))?
    .query_map([account_id], target_from_row)?
    .collect()
}

/// Whose reminders are delivered.
enum Subscribers<'a> {
    Account(&'a str),
    /// Everyone with a reminder of this listing, by its `seq`.
    OfListing(i64),
}

/// Puts the dates that these reminders have fallen due for into the inboxes that do not have them,
/// earliest first.
fn deliver_due(
    db: &Transaction,
    subscribers: Subscribers,
    space_names: &BTreeMap<String, String>,
    now: u64,
) -> rusqlite::Result<()> {
    let (whose, value): (&str, &dyn ToSql) = match &subscribers {
        Subscribers::Account(account_id) => ("account_id", account_id),
        Subscribers::OfListing(seq) => ("listing_seq", seq),
    };
    let due: Vec<(String, Target, Option<String>, u64)> = db
        .prepare_cached(&format!(
            "SELECT target_kind, target_id, account_id, name, starts_at FROM (
                 SELECT r.*, l.name, s.starts_at
                 FROM reminders r
                 JOIN public_listings l ON l.seq = r.listing_seq AND l.kind = 'playgroup'
                 JOIN playgroup_sessions s ON s.listing_slug = l.slug
                 WHERE r.{whose} = :whose
                 UNION ALL
                 SELECT r.*, NULL, e.starts_at
                 FROM reminders r JOIN public_space_events e ON e.space_id = r.target_id
                 WHERE r.{whose} = :whose AND r.target_kind = 'space'
             ) due
             WHERE starts_at > created_at
               AND starts_at <= :due_until
               AND NOT EXISTS (
                   SELECT 1 FROM inbox_reminders i
                   WHERE i.account_id = due.account_id AND i.target_kind = due.target_kind
                     AND i.target_id = due.target_id AND i.starts_at = due.starts_at
               )
             ORDER BY starts_at, seq"
        ))?
        .query_map(
            named_params! {
                ":whose": value,
                ":due_until": now.saturating_add(REMINDER_LEAD_SECS),
            },
            |row| Ok((row.get(2)?, target_from_row(row)?, row.get(3)?, row.get(4)?)),
        )?
        .collect::<Result<_, _>>()?;
    for (account_id, target, name, starts_at) in due {
        let (kind, id) = target_parts(&target);
        // A Space that the operator took off the network has no name.
        let Some(name) = name.as_deref().or(space_names.get(id).map(String::as_str)) else {
            continue;
        };
        db.execute(
            "INSERT OR IGNORE INTO inbox_reminders
                 (item_id, account_id, target_kind, target_id, name, starts_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![random_id(), account_id, kind, id, name, starts_at, now],
        )?;
    }
    Ok(())
}

/// The newest `limit` replies and reminders before `before`, newest first, with their keys. Without
/// a `limit`, all of them.
fn read_inbox(
    db: &Transaction,
    account_id: &str,
    before: Option<InboxKey>,
    limit: Option<u32>,
) -> rusqlite::Result<Vec<(InboxKey, InboxItem)>> {
    let before = before.unwrap_or(InboxKey::NEWEST);
    // To SQLite, a negative limit is none.
    let row_limit = limit.map_or(-1, i64::from);
    let mut items = Vec::new();

    let mut replies = db.prepare_cached(
        "SELECT seq, created_at, reply_id, listing_slug, listing_name, sender_handle, message
         FROM notice_replies
         WHERE recipient_account_id = ?1 AND (created_at, seq) < (?2, ?3)
         ORDER BY created_at DESC, seq DESC
         LIMIT ?4",
    )?;
    let (created_at, seq) = before.bound(InboxKey::REPLY);
    let mut rows = replies.query(params![account_id, created_at, seq, row_limit])?;
    while let Some(row) = rows.next()? {
        let key = InboxKey {
            created_at_unix: row.get(1)?,
            source: InboxKey::REPLY,
            seq: row.get(0)?,
        };
        let item = InboxItem::Reply {
            item_id: row.get(2)?,
            listing_slug: row.get(3)?,
            listing_name: row.get(4)?,
            from_handle: row.get(5)?,
            message: row.get(6)?,
            created_at_unix: key.created_at_unix,
        };
        items.push((key, item));
    }

    let mut reminders = db.prepare_cached(
        "SELECT target_kind, target_id, seq, created_at, item_id, name, starts_at
         FROM inbox_reminders
         WHERE account_id = ?1 AND (created_at, seq) < (?2, ?3)
         ORDER BY created_at DESC, seq DESC
         LIMIT ?4",
    )?;
    let (created_at, seq) = before.bound(InboxKey::REMINDER);
    let mut rows = reminders.query(params![account_id, created_at, seq, row_limit])?;
    while let Some(row) = rows.next()? {
        let key = InboxKey {
            created_at_unix: row.get(3)?,
            source: InboxKey::REMINDER,
            seq: row.get(2)?,
        };
        let item = InboxItem::Reminder {
            item_id: row.get(4)?,
            target: target_from_row(row)?,
            name: row.get(5)?,
            starts_at_unix: row.get(6)?,
            created_at_unix: key.created_at_unix,
        };
        items.push((key, item));
    }

    items.sort_by(|(a, _), (b, _)| b.cmp(a));
    items.truncate(limit.map_or(usize::MAX, |limit| limit as usize));
    Ok(items)
}

/// The `seq` of the listing behind a target, if it has one. `None` is a community that the public
/// cannot see.
fn target_listing(
    db: &Transaction,
    target: &Target,
    now: u64,
) -> rusqlite::Result<Option<Option<i64>>> {
    let Target::Community(slug) = target else {
        return Ok(Some(None));
    };
    db.query_row(
        "SELECT seq FROM public_listings
         WHERE slug = ?1 AND (kind != 'looking_for' OR expires_at > ?2)",
        params![slug, now],
        |row| row.get(0),
    )
    .optional()
}

fn target_parts(target: &Target) -> (&'static str, &str) {
    match target {
        Target::Tag(id) => ("tag", id.as_str()),
        Target::Galaxy(id) => ("galaxy", id.as_str()),
        Target::Community(id) => ("community", id.as_str()),
        Target::Space(id) => ("space", id.as_str()),
    }
}

fn target_from_row(row: &Row) -> rusqlite::Result<Target> {
    let kind: String = row.get(0)?;
    let id: String = row.get(1)?;
    Ok(match kind.as_str() {
        "tag" => Target::Tag(id),
        "galaxy" => Target::Galaxy(id),
        "community" => Target::Community(id),
        "space" => Target::Space(id),
        other => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                format!("unknown target kind `{other}`").into(),
            ));
        }
    })
}

fn section_str(section: Section) -> Option<&'static str> {
    match section {
        Section::GalaxyNews => Some("galaxy_news"),
        Section::Guild => Some("guild"),
        Section::PlayerCity => Some("player_city"),
        Section::SharedSpace => None,
    }
}

fn parse_section(raw: &str) -> Section {
    match raw {
        "galaxy_news" => Section::GalaxyNews,
        "guild" => Section::Guild,
        "player_city" => Section::PlayerCity,
        _ => Section::GalaxyNews,
    }
}

pub(super) fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::ops::Range;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use rusqlite::StatementStatus;

    use super::super::AccountStore;
    use super::*;
    use crate::app::Clock;

    const GALAXIES: [&str; 2] = ["lowlight", "tidewater"];
    const COMMUNITIES: [&str; 2] = ["crafters", "pilots"];
    const TAGS: [&str; 2] = ["crafting", "pvp"];

    /// A store with the communities that stories are about.
    fn store() -> SqliteStore {
        let store = SqliteStore::in_memory().unwrap();
        let owner_account_id = "owner".to_owned();
        let owner = "INSERT INTO accounts (account_id, handle, display_name, created_at)
                     VALUES ('owner', 'mirren', 'Mirren', 0)";
        store.write(|db| db.execute(owner, [])).unwrap();
        for slug in COMMUNITIES {
            let listing = NewListing {
                slug: slug.into(),
                explicit_slug: true,
                owner_account_id: owner_account_id.clone(),
                name: slug.into(),
                blurb: String::new(),
                tags: Vec::new(),
                detail: NewListingDetail::Guild,
            };
            store.create_listing(&listing, 0).unwrap();
        }
        store
    }

    /// `galaxy`, `community` and `tag` are positions in the lists above.
    fn publish(
        store: &SqliteStore,
        numbers: Range<u64>,
        galaxy: usize,
        community: usize,
        tag: usize,
    ) {
        for number in numbers {
            let story = NewStory {
                galaxy_id: GALAXIES[galaxy].into(),
                section: Section::GalaxyNews,
                headline: format!("Story {number}"),
                summary: String::new(),
                link: None,
                tags: vec![Tag {
                    id: TAGS[tag].into(),
                    label: TAGS[tag].into(),
                }],
                community_slug: Some(COMMUNITIES[community].into()),
            };
            store
                .upsert_origin_story(
                    GALAXIES[galaxy],
                    &format!("s{number}"),
                    &story,
                    1_000 + number,
                )
                .unwrap();
        }
    }

    /// Steps that SQLite takes for one page of 10.
    fn work(store: &SqliteStore, query: &str, values: &[(&str, &dyn ToSql)]) -> i32 {
        store
            .read(|db| {
                let mut statement = db.prepare(query)?;
                let page: Vec<StoryKey> = statement
                    .query_map(values, |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                assert_eq!(page.len(), 10);
                Ok(statement.get_status(StatementStatus::VmStep))
            })
            .unwrap()
    }

    #[test]
    fn a_page_of_the_feed_takes_the_same_work_however_many_stories_there_are() {
        let store = store();
        // Every way to combine a tag, a galaxy and a community that has stories, by themselves and
        // together, though most stories fit all but one of them.
        let mut filters = Vec::new();
        for parts in 0..8 {
            let part = |bit: usize, id: &str| (parts & bit != 0).then(|| id.to_owned());
            filters.push(StoryFilter {
                tag: part(1, TAGS[0]),
                galaxy: part(2, GALAXIES[0]),
                community: part(4, COMMUNITIES[0]),
            });
        }
        let follows = [
            Target::Tag(TAGS[0].into()),
            Target::Galaxy(GALAXIES[0].into()),
            Target::Community(COMMUNITIES[0].into()),
            Target::Space("cantina".into()),
        ];
        let follows = json!(follows).to_string();
        // The first page, and one that starts at the 20th story.
        let pages = [NEWEST, (1_020, i64::MAX)];
        let limit = 10;
        let measure = || {
            let mut steps = Vec::new();
            for before in &pages {
                for filter in &filters {
                    let (query, values) = filtered_query(filter, before, &limit);
                    steps.push(work(&store, &query, &values));
                }
                let values = named_params! {
                    ":follows": follows,
                    ":published_at": before.0,
                    ":seq": before.1,
                    ":limit": limit,
                };
                steps.push(work(&store, FOLLOWED_QUERY, values));
            }
            steps
        };
        publish(&store, 0..30, 0, 0, 0);
        let few = measure();
        publish(&store, 30..1_100, 1, 0, 0);
        publish(&store, 1_100..2_200, 0, 1, 0);
        publish(&store, 2_200..3_300, 0, 0, 1);
        let many = measure();
        for (at, (few, many)) in few.iter().zip(&many).enumerate() {
            // A page can begin at another place in its index, and that is all.
            assert!(*many <= few + 60, "{at}: {few} steps, then {many}");
        }
    }

    #[test]
    fn a_reader_gets_what_is_public_now() {
        let now = Arc::new(AtomicU64::new(0));
        let store = store().with_clock(Clock::new({
            let now = now.clone();
            move || now.load(Ordering::SeqCst)
        }));
        let owner_account_id = "owner".to_owned();
        for (slug, now) in [("old-notice", 0), ("new-notice", 1)] {
            let notice = NewListing {
                slug: slug.into(),
                explicit_slug: true,
                owner_account_id: owner_account_id.clone(),
                name: slug.into(),
                blurb: String::new(),
                tags: vec![Tag {
                    id: "pvp".into(),
                    label: "PvP".into(),
                }],
                detail: NewListingDetail::LookingFor {
                    galaxies: Vec::new(),
                },
            };
            store.create_listing(&notice, now).unwrap();
        }
        let slugs = |tag, limit| -> Vec<String> {
            let listings = store.listings(tag, limit).unwrap();
            listings.into_iter().map(|listing| listing.slug).collect()
        };
        // The store's own clock says when a notice expires.
        now.store(NOTICE_TTL_SECS - 1, Ordering::SeqCst);
        assert_eq!(slugs(Some("pvp"), 50), ["new-notice", "old-notice"]);
        now.store(NOTICE_TTL_SECS, Ordering::SeqCst);
        assert_eq!(slugs(None, 50), ["new-notice", "pilots", "crafters"]);
        assert_eq!(slugs(None, 1), ["new-notice"]);
        assert_eq!(slugs(Some("pvp"), 50), ["new-notice"]);

        publish(&store, 0..4, 0, 0, 0);
        publish(&store, 4..5, 0, 1, 0);
        store.set_hidden(HiddenKind::Story, "s1", true).unwrap();
        store
            .set_hidden(HiddenKind::Listing, "pilots", true)
            .unwrap();
        assert_eq!(slugs(None, 50), ["new-notice", "crafters"]);
        let stories = |limit, now| -> Vec<String> {
            let stories = store.stories(limit, now).unwrap();
            stories.into_iter().map(|story| story.story_id).collect()
        };
        assert_eq!(stories(50, 2_000), ["s3", "s2", "s0"]);
        assert_eq!(stories(1, 2_000), ["s3"]);
        // Nothing from the future.
        assert_eq!(stories(50, 1_002), ["s2", "s0"]);
        now.store(NOTICE_TTL_SECS + 1, Ordering::SeqCst);
        assert_eq!(slugs(None, 50), ["crafters"]);
    }
}
