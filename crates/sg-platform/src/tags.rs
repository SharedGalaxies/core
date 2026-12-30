//! Interest tags: the network vocabulary and each galaxy's own.

use std::collections::BTreeSet;

use axum::http::StatusCode;
use serde_json::json;
use sg_platform_api::Tag;

use crate::config::{Config, GalaxyConfig};
use crate::error::ApiError;

/// Most tags a listing, story or Shared Space can carry.
pub const MAX_TAGS: usize = 5;

const MAX_SLUG_LEN: usize = 32;

/// The network's vocabulary, as the `network_tags` table is seeded with it. The configuration is
/// checked against this before there is a database.
const NETWORK_TAGS: [(&str, &str); 6] = [
    ("entertainers", "Entertainers"),
    ("crafting", "Crafting"),
    ("roleplay", "Roleplay"),
    ("pvp", "PvP"),
    ("city-building", "City building"),
    ("pilots", "Pilots"),
];

pub fn network_tags() -> Vec<Tag> {
    let tags = NETWORK_TAGS.iter().map(|(id, label)| Tag {
        id: (*id).to_owned(),
        label: (*label).to_owned(),
    });
    tags.collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum TagError {
    TooMany,
    InvalidFormat(String),
    UnknownGalaxy(String),
    UnknownNetworkTag { tag: String, known: Vec<Tag> },
}

impl TagError {
    pub fn into_api_error(self) -> ApiError {
        match self {
            Self::TooMany => ApiError::invalid("At most 5 tags can be listed."),
            Self::InvalidFormat(raw) => ApiError::invalid(&format!(
                "`{raw}` is not a valid tag. Use a-z, 0-9 and hyphens."
            )),
            Self::UnknownGalaxy(galaxy_id) => {
                ApiError::invalid(&format!("Unknown galaxy `{galaxy_id}` in tag."))
            }
            Self::UnknownNetworkTag { tag, known } => {
                let ids: Vec<&str> = known.iter().map(|t| t.id.as_str()).collect();
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "unknown_tag",
                    &format!(
                        "`{tag}` is not a network tag. Known network tags: {}.",
                        ids.join(", ")
                    ),
                )
                .with_details(json!({ "known_tags": known }))
            }
        }
    }
}

/// Whether `text` is a valid single tag segment: `1..=32` chars of `a-z`, `0-9`, `-`, starting and
/// ending with a letter or digit.
pub fn is_tag_slug(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=MAX_SLUG_LEN).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Human label for a galaxy-scoped tag's local part (`harbor-days` -> `Harbor days`).
pub fn local_label(local: &str) -> String {
    let mut chars = local.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut label = String::with_capacity(local.len());
    label.push(first.to_ascii_uppercase());
    for ch in chars {
        label.push(if ch == '-' { ' ' } else { ch });
    }
    label
}

/// Rebuilds a [`Tag`] from a stored tag ID and the seeded network tags.
pub fn to_tag(id: &str, network_tags: &[Tag]) -> Tag {
    if let Some(known) = network_tags.iter().find(|tag| tag.id == id) {
        return known.clone();
    }
    if let Some((_, local)) = id.split_once('/') {
        return Tag {
            id: id.to_owned(),
            label: local_label(local),
        };
    }
    Tag {
        id: id.to_owned(),
        label: local_label(id),
    }
}

/// The galaxy and the local part of `<galaxy>/<local>`, or `None` for a tag without a galaxy.
fn split_galaxy_tag<'a>(
    raw: &'a str,
    config: &'a Config,
) -> Result<Option<(&'a GalaxyConfig, &'a str)>, TagError> {
    let Some((galaxy_id, local)) = raw.split_once('/') else {
        return Ok(None);
    };
    if !is_tag_slug(local) {
        return Err(TagError::InvalidFormat(raw.to_owned()));
    }
    let galaxy = config.galaxy(galaxy_id);
    let galaxy = galaxy.ok_or_else(|| TagError::UnknownGalaxy(galaxy_id.to_owned()))?;
    Ok(Some((galaxy, local)))
}

/// Resolves one tag against the seeded network tags and each galaxy's `tag_aliases`.
///
/// - `<galaxy>/<local>`: checks `galaxy.tag_aliases[local]` first; if present and mapped to a
///   known network tag, resolves to that network tag. Otherwise keeps `<galaxy>/<local>` without
///   requiring permission.
/// - `<name>`: resolves against `network_tags`; if `context_galaxy` is set, also checks that
///   galaxy's `tag_aliases`. Otherwise refused with the list of known network tags.
pub fn resolve_one(
    raw: &str,
    context_galaxy: Option<&str>,
    config: &Config,
    network_tags: &[Tag],
) -> Result<Tag, TagError> {
    if raw.is_empty() || raw.trim() != raw {
        return Err(TagError::InvalidFormat(raw.to_owned()));
    }
    if let Some((galaxy, local)) = split_galaxy_tag(raw, config)? {
        if let Some(mapped) = galaxy.tag_aliases.get(local) {
            return network_tags
                .iter()
                .find(|tag| tag.id == *mapped)
                .cloned()
                .ok_or_else(|| TagError::UnknownNetworkTag {
                    tag: mapped.clone(),
                    known: network_tags.to_vec(),
                });
        }
        return Ok(Tag {
            id: raw.to_owned(),
            label: local_label(local),
        });
    }

    if let Some(known) = network_tags.iter().find(|tag| tag.id == raw) {
        return Ok(known.clone());
    }
    if let Some(galaxy) = context_galaxy.and_then(|id| config.galaxy(id)) {
        if let Some(mapped) = galaxy.tag_aliases.get(raw) {
            if let Some(known) = network_tags.iter().find(|tag| tag.id == *mapped) {
                return Ok(known.clone());
            }
        }
    }
    Err(TagError::UnknownNetworkTag {
        tag: raw.to_owned(),
        known: network_tags.to_vec(),
    })
}

/// Resolves up to [`MAX_TAGS`] tags, deduplicating by canonical ID while preserving order.
pub fn resolve_many(
    raw: &[String],
    context_galaxy: Option<&str>,
    config: &Config,
    network_tags: &[Tag],
) -> Result<Vec<Tag>, TagError> {
    resolve_each(raw, |entry| {
        resolve_one(entry, context_galaxy, config, network_tags)
    })
}

/// Resolves up to [`MAX_TAGS`] interests of a player. A galaxy's own tag stays one even if it is an
/// alias, since only as such is it hidden together with the player's characters there. Whoever
/// looks for the network tag finds it through [`same_interest`].
pub fn resolve_interests(
    raw: &[String],
    config: &Config,
    network_tags: &[Tag],
) -> Result<Vec<Tag>, TagError> {
    resolve_each(raw, |entry| match split_galaxy_tag(entry, config)? {
        Some((_, local)) => Ok(Tag {
            id: entry.to_owned(),
            label: local_label(local),
        }),
        None => resolve_one(entry, None, config, network_tags),
    })
}

fn resolve_each(
    raw: &[String],
    resolve: impl Fn(&str) -> Result<Tag, TagError>,
) -> Result<Vec<Tag>, TagError> {
    if raw.len() > MAX_TAGS {
        return Err(TagError::TooMany);
    }
    let mut seen = BTreeSet::new();
    let mut resolved = Vec::with_capacity(raw.len());
    for entry in raw {
        let tag = resolve(entry)?;
        if seen.insert(tag.id.clone()) {
            resolved.push(tag);
        }
    }
    Ok(resolved)
}

/// Normalizes a query filter tag (mapping `galaxy/alias` onto its network tag if applicable).
pub fn resolve_filter(raw: &str, config: &Config, network_tags: &[Tag]) -> String {
    resolve_one(raw, None, config, network_tags).map_or_else(|_| raw.to_owned(), |tag| tag.id)
}

/// The IDs of every interest that the filter `raw` means: the tag it resolves to, and each galaxy's
/// aliases of that.
pub fn same_interest(raw: &str, config: &Config, network_tags: &[Tag]) -> Vec<String> {
    let id = resolve_filter(raw, config, network_tags);
    let aliases = config.galaxies.iter().flat_map(|galaxy| {
        let own = galaxy.tag_aliases.iter();
        let same = own.filter(|(_, network)| **network == id);
        same.map(|(local, _)| format!("{}/{local}", galaxy.galaxy_id))
    });
    let mut ids: Vec<String> = aliases.collect();
    ids.push(id);
    ids
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::config::GalaxyStatus;
    use crate::store::{DirectoryStore, SqliteStore};

    fn test_config() -> Config {
        Config {
            bind: "127.0.0.1:0".into(),
            allow_non_loopback_plaintext: false,
            allow_loopback_http_manifests: false,
            public_url: "http://127.0.0.1:7800".into(),
            database: "unused.sqlite".into(),
            audience: "platform.test".into(),
            visit_key_dir: "unused".into(),
            admin_token_file: None,
            sign_in: Vec::new(),
            email: None,
            galaxies: vec![GalaxyConfig {
                galaxy_id: "lowlight".into(),
                name: "Lowlight".into(),
                color: "#f47fb0".into(),
                status: GalaxyStatus::Open,
                adapter_public_keys: Vec::new(),
                history_public_keys: Vec::new(),
                supports: Default::default(),
                asset_packs: Default::default(),
                policy: Default::default(),
                tag_aliases: BTreeMap::from([("musicians".into(), "entertainers".into())]),
                link_codes: true,
                oauth: None,
            }],
            nodes: Vec::new(),
            spaces: Vec::new(),
        }
    }

    #[test]
    fn the_vocabulary_is_what_the_database_holds() {
        let store = SqliteStore::in_memory().unwrap();
        assert_eq!(store.network_tags().unwrap(), network_tags());
    }

    #[test]
    fn aliases_map_to_network_tags_and_galaxy_tags_need_no_permission() {
        let config = test_config();
        let tags = network_tags();

        let aliased = resolve_one("lowlight/musicians", None, &config, &tags).unwrap();
        assert_eq!(aliased.id, "entertainers");
        assert_eq!(aliased.label, "Entertainers");

        let contextual = resolve_one("musicians", Some("lowlight"), &config, &tags).unwrap();
        assert_eq!(contextual.id, "entertainers");

        let custom = resolve_one("lowlight/harbor-days", None, &config, &tags).unwrap();
        assert_eq!(custom.id, "lowlight/harbor-days");
        assert_eq!(custom.label, "Harbor days");
    }

    /// An interest in a galaxy's alias says that the player is there, and the network tag does not.
    #[test]
    fn an_interest_keeps_the_galaxy_that_an_alias_is_of() {
        let config = test_config();
        let tags = network_tags();
        let interests = ["lowlight/musicians", "entertainers", "lowlight/musicians"];
        let interests = resolve_interests(&interests.map(String::from), &config, &tags).unwrap();
        let ids: Vec<&str> = interests.iter().map(|tag| tag.id.as_str()).collect();
        assert_eq!(ids, ["lowlight/musicians", "entertainers"]);
        assert_eq!(interests[0].label, "Musicians");

        let same = |raw| same_interest(raw, &config, &tags);
        assert_eq!(same("entertainers"), ["lowlight/musicians", "entertainers"]);
        assert_eq!(same("lowlight/musicians"), same("entertainers"));
        assert_eq!(same("lowlight/harbor-days"), ["lowlight/harbor-days"]);
    }

    #[test]
    fn unknown_network_tag_is_refused_with_the_known_list() {
        let config = test_config();
        let tags = network_tags();
        let err = resolve_one("bounty-hunting", None, &config, &tags).unwrap_err();
        let api_err = err.into_api_error();
        assert_eq!(api_err.status, StatusCode::BAD_REQUEST);
        assert_eq!(api_err.detail.code, "unknown_tag");
        assert!(api_err.detail.message.contains("entertainers"));
        assert!(api_err.detail.message.contains("pilots"));
        let known = api_err.detail.details.unwrap()["known_tags"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(known, 6);
    }

    #[test]
    fn resolves_up_to_five_and_deduplicates_aliases() {
        let config = test_config();
        let tags = network_tags();
        let many = resolve_many(
            &[
                "entertainers".into(),
                "lowlight/musicians".into(),
                "lowlight/harbor-days".into(),
            ],
            None,
            &config,
            &tags,
        )
        .unwrap();
        assert_eq!(many.len(), 2);
        assert_eq!(many[0].id, "entertainers");
        assert_eq!(many[1].id, "lowlight/harbor-days");

        let too_many: Vec<String> = (0..6).map(|i| format!("lowlight/tag-{i}")).collect();
        assert_eq!(
            resolve_many(&too_many, None, &config, &tags),
            Err(TagError::TooMany)
        );
    }
}
