//! The invented people, communities and news of the mock-ups.
//!
//! People do through the web app's API what a person would do there, and galaxies through the
//! routes for their Origin Adapters. Only what has to lie in the past goes straight to the store.

use std::process::Command;

use anyhow::{Context, Result};
use reqwest::Method;
use serde_json::json;
use sg_platform::auth::random_id;
use sg_platform::feed::NewStory;
use sg_platform::live::NewDate;
use sg_platform_api::{Section, Tag};

use crate::network::{
    Network, CANTINA, DANCER, FASHION, GUILD_ID, LONG_TABLE, MARKET, MIRREN_ON_DISCORD,
    MIRREN_ON_LOWLIGHT, MIRREN_ON_TIDEWATER, MUSTER, SHADE, SORREL, SORREL_ON_TIDEWATER, VOS,
};
use crate::Person;

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const SUNDAY: u64 = 0;
const TUESDAY: u64 = 2;
const THURSDAY: u64 = 4;
const FRIDAY: u64 = 5;
/// How many cantina nights Mirren has behind them.
const NIGHTS: u64 = 41;

/// Fills the network. Mirren signs in by email or with Discord.
pub async fn fill(network: &Network) -> Result<()> {
    let mut mirren = Person::new(&network.url)?;
    let mail = &network.mail;
    mirren.sign_up(mail, "mirren", "Mirren").await?;
    let discord = json!({ "method": "external", "provider_id": "discord" });
    let account = [("account", MIRREN_ON_DISCORD)];
    mirren
        .go_through("/api/v1/me/sign-in-methods", discord, &account)
        .await?;
    let mut sorrel = Person::new(&network.url)?;
    sorrel.sign_up(mail, "sorrel", "Sorrel").await?;
    let mut brannoc = Person::new(&network.url)?;
    brannoc.sign_up(mail, "brannoc", "Brannoc").await?;

    link_characters(&mut mirren, &mut sorrel).await?;
    list_communities(network, &mut mirren, &mut sorrel, &mut brannoc).await?;
    publish_news(network).await?;
    write_passport(&mut mirren).await?;
    set_dates(network, &mut mirren).await?;
    write_smaller_passports(&mut sorrel, &mut brannoc).await?;
    Ok(())
}

async fn link_characters(mirren: &mut Person, sorrel: &mut Person) -> Result<()> {
    mirren
        .link("lowlight", MIRREN_ON_LOWLIGHT, &[VOS, SHADE])
        .await?;
    mirren
        .link("tidewater", MIRREN_ON_TIDEWATER, &[DANCER])
        .await?;
    // Shade stays hidden.
    mirren.show("Mirren Vos", true).await?;
    mirren.show("Mirren", true).await?;
    sorrel
        .link("tidewater", SORREL_ON_TIDEWATER, &[SORREL])
        .await?;
    sorrel.show("Sorrel Tane", true).await
}

/// The directory shows the newest listing first, so the last one of the mock-up comes first here.
async fn list_communities(
    network: &Network,
    mirren: &mut Person,
    sorrel: &mut Person,
    brannoc: &mut Person,
) -> Result<()> {
    const LIST: &str = "/api/v1/communities";
    let now = network.app.clock.now();
    mirren
        .post(
            LIST,
            json!({
                "kind": "looking_for",
                "name": "A nalargon player for Saturdays",
                "tags": ["entertainers"],
            }),
        )
        .await?;
    let tuesdays: Vec<u64> = (0..12)
        .map(|week| next(now, TUESDAY, 20) + week * WEEK)
        .collect();
    brannoc
        .post(
            LIST,
            json!({
                "kind": "playgroup",
                "name": "Tuesday Armorsmiths",
                "blurb": "Composite, resource stats and factory runs. Beginners welcome.",
                "tags": ["crafting"],
                "galaxies": ["northstar", "lowlight"],
                "cadence": "Tuesdays",
                "next_sessions": tuesdays,
            }),
        )
        .await?;
    sorrel
        .post(
            LIST,
            json!({
                "kind": "discord",
                "name": "Cantina Crawl Collective",
                "blurb": "Mos Eisley one week, Theed the next.",
                "tags": ["entertainers", "roleplay"],
                "invite_url": "https://discord.gg/example",
                "members": 1240,
                "galaxies": ["tidewater", "lowlight"],
            }),
        )
        .await?;
    network
        .act_for(
            "tidewater",
            Method::PUT,
            "/api/v1/origin/confirmations/cantina-crawl-collective",
            json!({ "invite_url": "https://discord.gg/example" }),
        )
        .await?;

    mirren
        .post(
            LIST,
            json!({
                "slug": LONG_TABLE,
                "kind": "guild",
                "name": "The Long Table",
                "blurb": "Entertainers, and the people who keep them fed.",
                "tags": ["entertainers"],
            }),
        )
        .await?;
    for (galaxy_id, members) in [("lowlight", 38), ("tidewater", 21), ("emberwake", 9)] {
        let claim = json!({ "galaxy_id": galaxy_id, "name": "The Long Table" });
        mirren
            .post(&format!("{LIST}/{LONG_TABLE}/chapters"), claim)
            .await?;
        network
            .act_for(
                galaxy_id,
                Method::PUT,
                &format!("/api/v1/origin/chapters/{LONG_TABLE}"),
                json!({ "origin_guild_id": GUILD_ID, "members": members }),
            )
            .await?;
    }

    join(mirren, "Mirren Vos").await?;
    join(sorrel, "Sorrel Tane").await?;
    let shown = json!({ "on_passport": true });
    let crawl = "/api/v1/me/memberships/cantina-crawl-collective";
    mirren.put(crawl, shown.clone()).await?;
    sorrel.put(crawl, shown).await?;
    Ok(())
}

/// Puts one of the player's characters on the guild's roster, and the guild on their Passport.
async fn join(player: &mut Person, character: &str) -> Result<()> {
    let passport = player.passport().await?;
    let owned = passport
        .characters
        .iter()
        .find(|owned| owned.character.name == character)
        .with_context(|| format!("no character called {character}"))?;
    let membership = json!({
        "shell_id": owned.character.shell_id,
        "on_roster": true,
        "on_passport": true,
    });
    let path = format!("/api/v1/me/memberships/{LONG_TABLE}");
    player.put(&path, membership).await?;
    Ok(())
}

async fn publish_news(network: &Network) -> Result<()> {
    let now = network.app.clock.now();
    let story = |galaxy_id: &str, section, headline: &str, summary: &str| NewStory {
        galaxy_id: galaxy_id.into(),
        section,
        headline: headline.into(),
        summary: summary.into(),
        link: None,
        tags: Vec::new(),
        community_slug: None,
    };
    let stories = [
        (
            "droid-rules",
            2 * HOUR,
            NewStory {
                tags: vec![Tag {
                    id: "crafting".into(),
                    label: "Crafting".into(),
                }],
                ..story(
                    "emberwake",
                    Section::GalaxyNews,
                    "New crafting rules for droid engineers go live this weekend",
                    "Schematics you already hold keep working.",
                )
            },
        ),
        (
            "weekend-battlefield",
            DAY,
            NewStory {
                community_slug: Some(LONG_TABLE.into()),
                ..story(
                    "tidewater",
                    Section::Guild,
                    "The Long Table’s Tidewater chapter takes the weekend battlefield",
                    "With a drum line.",
                )
            },
        ),
        (
            "harbor-mayor",
            2 * DAY,
            NewStory {
                tags: vec![Tag {
                    id: "city-building".into(),
                    label: "City building".into(),
                }],
                ..story(
                    "lowlight",
                    Section::PlayerCity,
                    "Harbor, on Talus, elects a new mayor after a three-way race",
                    "",
                )
            },
        ),
    ];
    for (story_id, age, story) in stories.into_iter().rev() {
        let published = now - age;
        network
            .app
            .store
            .upsert_origin_story(&story.galaxy_id, story_id, &story, published)?;
    }
    Ok(())
}

/// Two rooms that every galaxy opened, one for the guild, and one that only Emberwake can enter.
async fn set_dates(network: &Network, mirren: &mut Person) -> Result<()> {
    let now = network.app.clock.now();
    for (space_id, weekday, hour) in [
        (MARKET, THURSDAY, 19),
        (FASHION, FRIDAY, 20),
        (MUSTER, SUNDAY, 18),
    ] {
        let starts_at = next(now, weekday, hour);
        let date = json!({ "starts_at_unix": starts_at, "ends_at_unix": starts_at + 3 * HOUR });
        mirren
            .post(&format!("/api/v1/spaces/{space_id}/events"), date)
            .await?;
    }
    for galaxy_id in ["lowlight", "tidewater", "emberwake", "northstar"] {
        network.approve(galaxy_id, FASHION).await?;
        network.approve(galaxy_id, MARKET).await?;
        // Northstar has not opened the muster, since the guild has no chapter there.
        if galaxy_id != "northstar" {
            network.approve(galaxy_id, MUSTER).await?;
        }
    }

    // Every Saturday since last spring, as if the demo had been running all along.
    let store = &network.app.store;
    let account_id = store
        .public_profile("mirren")?
        .context("Mirren has no public Passport")?
        .account_id;
    for week in (1..=NIGHTS).rev() {
        let starts_at_unix = now - week * WEEK;
        let night = NewDate {
            event_id: random_id(),
            space_id: CANTINA.into(),
            account_id: account_id.clone(),
            starts_at_unix,
            ends_at_unix: starts_at_unix + 3 * HOUR,
        };
        store
            .add_date(&night, starts_at_unix)?
            .map_err(|refusal| anyhow::anyhow!("night {week}: {refusal:?}"))?;
        store.count_hosted_night(CANTINA, starts_at_unix, &|_, _| true)?;
    }
    Ok(())
}

async fn write_passport(mirren: &mut Person) -> Result<()> {
    mirren
        .edit(json!({
            "role": "Entertainer",
            "tagline": "Kloo horn, mostly. Tips welcome.",
            "plays_as": ["Musician", "Cantina host", "Roleplay events"],
            "around": "Saturday and Sunday evenings",
            "show_hosted": true,
            "published": true,
            "discoverable": true,
            "interests": ["entertainers", "roleplay", "lowlight/harbor-days"],
        }))
        .await?;
    let words = json!({ "title": "Plays slitherhorn, badly" });
    mirren.post("/api/v1/me/history", words).await?;
    for (kind, id) in [
        ("tag", "entertainers"),
        ("tag", "crafting"),
        ("community", LONG_TABLE),
    ] {
        let target = json!({ "kind": kind, "id": id });
        mirren.put("/api/v1/me/follows", target).await?;
    }
    Ok(())
}

async fn write_smaller_passports(sorrel: &mut Person, brannoc: &mut Person) -> Result<()> {
    sorrel
        .edit(json!({
            "role": "Entertainer",
            "tagline": "I do hair between sets.",
            "plays_as": ["Image Designer"],
            "published": true,
            "discoverable": true,
            "interests": ["entertainers", "tidewater/regatta"],
        }))
        .await?;
    sorrel
        .post(
            "/api/v1/communities/a-nalargon-player-for-saturdays/replies",
            json!({ "message": "I know someone on Emberwake who plays. Shall I ask them?" }),
        )
        .await?;
    brannoc
        .edit(json!({
            "role": "Armorsmith",
            "tagline": "Ask me about composite.",
            "around": "Tuesdays",
            "published": true,
        }))
        .await?;
    Ok(())
}

/// The next time it is this weekday and hour where the demo runs.
fn next(now: u64, weekday: u64, hour: u64) -> u64 {
    let offset = utc_offset().unwrap_or(0);
    let local = now.saturating_add_signed(offset);
    // The first day of Unix time was a Thursday.
    let sunday = local - (local + THURSDAY * DAY) % WEEK;
    let mut at = sunday + weekday * DAY + hour * HOUR;
    if at <= local {
        at += WEEK;
    }
    at.saturating_add_signed(-offset)
}

/// Seconds to add to UTC here. The standard library cannot tell, so this asks `date`.
fn utc_offset() -> Option<i64> {
    let output = Command::new("date").arg("+%z").output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let digits: i64 = text.trim().get(1..)?.parse().ok()?;
    let seconds = (digits / 100 * 60 + digits % 100) * 60;
    Some(if text.starts_with('-') {
        -seconds
    } else {
        seconds
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_fall_on_their_weekday_within_a_week() {
        let offset = utc_offset().unwrap_or(0);
        for now in (0..14).map(|half_day| 1_800_000_000 + half_day * DAY / 2) {
            for (weekday, hour) in [(SUNDAY, 18), (TUESDAY, 20), (THURSDAY, 19), (FRIDAY, 20)] {
                let at = next(now, weekday, hour);
                assert!(at > now && at <= now + WEEK);
                let local = at.saturating_add_signed(offset);
                assert_eq!((local / DAY + THURSDAY) % 7, weekday);
                assert_eq!(local % DAY, hour * HOUR);
            }
        }
    }
}
