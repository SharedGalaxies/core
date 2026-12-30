//! The invented content of the four mock-ups, for tests and pages. A Platform that serves players
//! never uses it.

use std::collections::BTreeSet;

use sg_modules::MissingSupport;
use sg_platform_api::{
    Access, Chapter, ChapterDirectory, CommunityRef, DirectoryReader, EntryVerdict, Galaxy,
    Listing, ListingDetail, PersonRef, Section, SpaceDirectory, SpaceRow, SpaceStatus, StoreError,
    Story, Tag,
};

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

/// The asset pack of Emberwake's wardrobe, which only Emberwake has.
pub const EMBERWAKE_WARDROBE: &str = "sg.shared.assets.emberwake_wardrobe.v1";

/// The four galaxies of the mock-ups: ID, name and colour.
pub const GALAXIES: [(&str, &str, &str); 4] = [
    ("lowlight", "Lowlight", "#f47fb0"),
    ("tidewater", "Tidewater", "#3ccfbd"),
    ("emberwake", "Emberwake", "#ff6b3d"),
    ("northstar", "Northstar", "#8db4ff"),
];

/// Everything the mock-ups show besides the Passport, with dates that follow `start_unix`.
#[derive(Clone, Copy, Debug)]
pub struct Fixtures {
    start_unix: u64,
}

impl Fixtures {
    pub fn new(start_unix: u64) -> Self {
        Self { start_unix }
    }

    pub fn galaxies(&self) -> Vec<Galaxy> {
        GALAXIES
            .iter()
            .map(|(galaxy_id, name, color)| Galaxy {
                galaxy_id: text(galaxy_id),
                name: text(name),
                color: text(color),
                open: true,
                link_by_code: true,
                link_by_website: false,
                sign_in: false,
            })
            .collect()
    }

    fn scheduled(&self, event_id: &str, starts_in: u64) -> SpaceStatus {
        SpaceStatus::Scheduled {
            event_id: text(event_id),
            starts_at_unix: self.start_unix + starts_in,
            ends_at_unix: self.start_unix + starts_in + 3 * HOUR,
        }
    }
}

fn text(text: &str) -> String {
    text.to_owned()
}

fn tag(id: &str, label: &str) -> Tag {
    Tag {
        id: text(id),
        label: text(label),
    }
}

fn long_table() -> CommunityRef {
    CommunityRef {
        slug: text("the-long-table"),
        name: text("The Long Table"),
    }
}

fn person(handle: &str, name: &str) -> PersonRef {
    PersonRef {
        handle: text(handle),
        name: text(name),
    }
}

impl SpaceDirectory for Fixtures {
    fn rows(&self, galaxy_id: Option<&str>, _now_unix: u64) -> Result<Vec<SpaceRow>, StoreError> {
        let row = |space_id: &str, name: &str, blurb: &str, scene_id: &str, status| SpaceRow {
            space_id: text(space_id),
            name: text(name),
            blurb: text(blurb),
            scene_id: text(scene_id),
            hosted_by: None,
            access: Access::Public,
            opened_at_unix: matches!(status, SpaceStatus::Open { .. }).then_some(self.start_unix),
            by_creator: false,
            status,
            entry: galaxy_id.map(|_| EntryVerdict::CanEnter),
        };
        let cantina = SpaceStatus::Open {
            visitors: 18,
            max_visitors: 64,
            galaxies: BTreeSet::from(["emberwake", "lowlight", "tidewater"].map(text)),
        };
        let wardrobe = galaxy_id.map(|galaxy_id| {
            if galaxy_id == "emberwake" {
                EntryVerdict::CanEnter
            } else {
                EntryVerdict::Unsupported {
                    galaxy: MissingSupport {
                        requirements: Vec::new(),
                        asset_packs: vec![EMBERWAKE_WARDROBE.into()],
                    },
                    client: MissingSupport::default(),
                }
            }
        });
        Ok(vec![
            SpaceRow {
                hosted_by: Some(long_table()),
                ..row(
                    "classic-cantina",
                    "Mirren’s Saturday Cantina",
                    "Live music in a classic cantina.",
                    "classic/tatooine_cantina_s01",
                    cantina,
                )
            },
            row(
                "crafters-market",
                "Crafters’ Market Hall",
                "Show your best work and trade notes. Nothing changes hands here.",
                "classic/market_hall_s01",
                self.scheduled("market-1", 2 * DAY),
            ),
            SpaceRow {
                entry: wardrobe,
                ..row(
                    "emberwake-fashion",
                    "Emberwake Fashion Night",
                    "A runway for what Emberwake’s tailors made this season.",
                    "emberwake/runway_s01",
                    self.scheduled("fashion-1", 3 * DAY),
                )
            },
            SpaceRow {
                hosted_by: Some(long_table()),
                access: Access::Guild {
                    slug: text("the-long-table"),
                },
                ..row(
                    "long-table-muster",
                    "The Long Table muster",
                    "All three chapters in one room.",
                    "classic/guild_hall_s01",
                    self.scheduled("muster-1", 5 * DAY),
                )
            },
        ])
    }

    fn terminal_rows(&self, galaxy_id: &str, now_unix: u64) -> Result<Vec<SpaceRow>, StoreError> {
        self.rows(Some(galaxy_id), now_unix)
    }

    fn terminal_preview(
        &self,
        galaxy_id: &str,
        now_unix: u64,
    ) -> Result<Vec<SpaceRow>, StoreError> {
        self.terminal_rows(galaxy_id, now_unix)
    }

    fn row(
        &self,
        space_id: &str,
        galaxy_id: Option<&str>,
        now_unix: u64,
    ) -> Result<Option<SpaceRow>, StoreError> {
        let mut rows = self.rows(galaxy_id, now_unix)?.into_iter();
        Ok(rows.find(|row| row.space_id == space_id))
    }

    fn next_date(&self, space_id: &str, now_unix: u64) -> Result<Option<u64>, StoreError> {
        Ok(self
            .row(space_id, None, now_unix)?
            .and_then(|row| match row.status {
                SpaceStatus::Scheduled { starts_at_unix, .. } => Some(starts_at_unix),
                SpaceStatus::Open { .. } | SpaceStatus::Offline => None,
            })
            .filter(|starts_at| *starts_at > now_unix))
    }

    fn nights_hosted(&self, _account_id: &str) -> Result<u32, StoreError> {
        Ok(41)
    }
}

impl DirectoryReader for Fixtures {
    fn listings(&self, tag_id: Option<&str>, limit: u32) -> Result<Vec<Listing>, StoreError> {
        let chapter = |galaxy_id: &str, members| Chapter {
            galaxy_id: text(galaxy_id),
            name: text("The Long Table"),
            members,
        };
        let entertainers = || tag("entertainers", "Entertainers");
        let listings = vec![
            Listing {
                slug: text("the-long-table"),
                name: text("The Long Table"),
                blurb: text("Entertainers, and the people who keep them fed."),
                tags: vec![entertainers()],
                posted_by: person("mirren", "Mirren"),
                detail: ListingDetail::Guild {
                    chapters: vec![
                        chapter("lowlight", 38),
                        chapter("tidewater", 21),
                        chapter("emberwake", 9),
                    ],
                },
            },
            Listing {
                slug: text("cantina-crawl-collective"),
                name: text("Cantina Crawl Collective"),
                blurb: text("A different cantina every week."),
                tags: vec![entertainers()],
                posted_by: person("sorrel", "Sorrel"),
                detail: ListingDetail::Discord {
                    invite_url: text("https://discord.gg/example"),
                    members: Some(1_240),
                    galaxies: vec![text("lowlight"), text("tidewater")],
                    confirmed_by: vec![text("tidewater")],
                },
            },
            Listing {
                slug: text("tuesday-armorsmiths"),
                name: text("Tuesday Armorsmiths"),
                blurb: text("A weekly crafting clinic. Beginners welcome."),
                tags: vec![tag("crafting", "Crafting")],
                posted_by: person("brannoc", "Brannoc"),
                detail: ListingDetail::Playgroup {
                    galaxies: vec![text("northstar"), text("lowlight")],
                    cadence: text("Tuesdays"),
                    next_sessions: vec![self.start_unix + 4 * DAY, self.start_unix + 11 * DAY],
                },
            },
            Listing {
                slug: text("drummer-for-saturday-sets"),
                name: text("A drummer for Saturday sets"),
                blurb: String::new(),
                tags: vec![entertainers()],
                posted_by: person("mirren", "Mirren"),
                detail: ListingDetail::LookingFor {
                    galaxies: Vec::new(),
                    expires_at_unix: self.start_unix + 30 * DAY,
                },
            },
        ];
        Ok(listings
            .into_iter()
            .filter(|listing| tag_id.is_none_or(|id| listing.tags.iter().any(|tag| tag.id == id)))
            .take(limit as usize)
            .collect())
    }

    fn stories(&self, limit: u32, _now_unix: u64) -> Result<Vec<Story>, StoreError> {
        let story = |story_id: &str, galaxy_id: Option<&str>, section, headline: &str, age| Story {
            story_id: text(story_id),
            galaxy_id: galaxy_id.map(text),
            section,
            headline: text(headline),
            summary: String::new(),
            link: None,
            published_at_unix: self.start_unix.saturating_sub(age),
            tags: Vec::new(),
            community: None,
            space_id: None,
        };
        let stories = vec![
            Story {
                summary: text("Every galaxy welcome."),
                tags: vec![tag("entertainers", "Entertainers")],
                community: Some(long_table()),
                space_id: Some(text("classic-cantina")),
                ..story(
                    "cantina-tonight",
                    None,
                    Section::SharedSpace,
                    "Mirren’s Saturday Cantina opens tonight",
                    0,
                )
            },
            Story {
                tags: vec![tag("crafting", "Crafting")],
                ..story(
                    "droid-rules",
                    Some("emberwake"),
                    Section::GalaxyNews,
                    "New crafting rules for droid engineers go live this weekend",
                    2 * HOUR,
                )
            },
            Story {
                community: Some(long_table()),
                ..story(
                    "weekend-battlefield",
                    Some("tidewater"),
                    Section::Guild,
                    "The Long Table’s Tidewater chapter takes the weekend battlefield",
                    DAY,
                )
            },
            story(
                "harbor-mayor",
                Some("lowlight"),
                Section::PlayerCity,
                "Harbor elects a new mayor after a three-way race",
                2 * DAY,
            ),
        ];
        Ok(stories.into_iter().take(limit as usize).collect())
    }
}

impl ChapterDirectory for Fixtures {
    /// The guild has the ID `77` on each of its three galaxies.
    fn is_chapter(
        &self,
        slug: &str,
        galaxy_id: &str,
        origin_guild_id: &str,
    ) -> Result<bool, StoreError> {
        Ok(slug == "the-long-table"
            && ["lowlight", "tidewater", "emberwake"].contains(&galaxy_id)
            && origin_guild_id == "77")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mock_ups_read_back() {
        let fixtures = Fixtures::new(1_800_000_000);
        let entertainers = fixtures.listings(Some("entertainers"), 50).unwrap();
        assert_eq!(entertainers.len(), 3);
        let ListingDetail::Guild { chapters } = &entertainers[0].detail else {
            panic!("{entertainers:?}")
        };
        let members: Vec<u32> = chapters.iter().map(|chapter| chapter.members).collect();
        assert_eq!(members, [38, 21, 9]);
        assert_eq!(fixtures.stories(2, 0).unwrap().len(), 2);
        assert!(fixtures
            .is_chapter("the-long-table", "lowlight", "77")
            .unwrap());
        assert!(!fixtures
            .is_chapter("the-long-table", "northstar", "77")
            .unwrap());
    }

    #[test]
    fn only_emberwake_can_enter_its_fashion_night() {
        let fixtures = Fixtures::new(1_800_000_000);
        let entry = |galaxy_id| {
            let rows = fixtures.rows(galaxy_id, 1_800_000_000).unwrap();
            let mut rows = rows.into_iter();
            rows.find(|row| row.space_id == "emberwake-fashion")
                .unwrap()
                .entry
        };
        assert_eq!(entry(None), None);
        assert_eq!(entry(Some("emberwake")), Some(EntryVerdict::CanEnter));
        let refused = entry(Some("lowlight"));
        assert!(matches!(refused, Some(EntryVerdict::Unsupported { .. })));
    }

    #[test]
    fn a_date_that_has_passed_is_not_the_next_one() {
        let start = 1_800_000_000;
        let fixtures = Fixtures::new(start);
        let next = |now| fixtures.next_date("crafters-market", now).unwrap();
        assert_eq!(next(start), Some(start + 2 * DAY));
        assert_eq!(next(start + 2 * DAY), None);
        assert_eq!(fixtures.next_date("classic-cantina", start).unwrap(), None);
    }
}
