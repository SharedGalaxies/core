//! Whether a galaxy can enter a Shared Space, and whether its terminals show it.

use std::collections::BTreeMap;

use sg_modules::{admit_galaxy, GalaxySupport, RequirementId, Role, SpaceRequirements};
use sg_platform_api::{DefaultPolicy, EntryVerdict, GalaxyPolicy, Rule, StoreError};

use crate::config::Config;
use crate::store::Store;

/// What decides about a galaxy's entry to any Shared Space.
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    /// What its adapter last sent, or else what is configured.
    pub support: GalaxySupport,
    is_open: bool,
    /// What it last chose, or else what is configured.
    policy: GalaxyPolicy,
    /// By the ID of the Shared Space. These come before the policy.
    entry_rules: BTreeMap<String, Rule>,
    terminal_rules: BTreeMap<String, Rule>,
}

impl Standing {
    /// A galaxy that is closed or not on the network allows nothing, whatever it chose.
    pub fn load(config: &Config, store: &dyn Store, galaxy_id: &str) -> Result<Self, StoreError> {
        let Some(galaxy) = config.galaxy(galaxy_id).filter(|galaxy| galaxy.is_open()) else {
            return Ok(Self {
                support: GalaxySupport::default(),
                is_open: false,
                policy: GalaxyPolicy::default(),
                entry_rules: BTreeMap::new(),
                terminal_rules: BTreeMap::new(),
            });
        };
        let chosen = store.policy_snapshot(galaxy_id)?;
        let mut support = chosen.support.unwrap_or_else(|| galaxy.support());
        // A galaxy does not speak for the modules of another one.
        let own = |id: &RequirementId| id.can_be_supported_by(galaxy_id);
        support.supports.retain(own);
        Ok(Self {
            support,
            is_open: true,
            policy: chosen.policy.unwrap_or(galaxy.policy),
            entry_rules: chosen.entry_rules,
            terminal_rules: chosen.terminal_rules,
        })
    }

    /// Whether the galaxy lets its players in, apart from what it supports.
    pub fn allows(&self, space_id: &str) -> bool {
        self.is_open && decide(self.policy.entry, self.entry_rule(space_id))
    }

    /// Whether the galaxy lets its terminals show the Space, which takes that its players may enter.
    pub fn advertises(&self, space_id: &str) -> bool {
        self.allows(space_id) && decide(self.policy.terminal, self.terminal_rule(space_id))
    }

    pub fn entry_rule(&self, space_id: &str) -> Option<Rule> {
        self.entry_rules.get(space_id).copied()
    }

    pub fn terminal_rule(&self, space_id: &str) -> Option<Rule> {
        self.terminal_rules.get(space_id).copied()
    }

    pub fn entry(&self, space_id: &str, required: Option<&SpaceRequirements>) -> EntryVerdict {
        if self.allows(space_id) {
            verdict(&self.support, required)
        } else {
            EntryVerdict::NotApproved
        }
    }
}

fn decide(default: DefaultPolicy, rule: Option<Rule>) -> bool {
    match rule {
        Some(rule) => rule == Rule::Allow,
        None => default == DefaultPolicy::DefaultAllow,
    }
}

/// Whether a galaxy supports a Shared Space, as far as that is known without a player's client. This
/// is for lists. Who gets a visit token is up to [`sg_modules::admit`].
pub fn verdict(support: &GalaxySupport, required: Option<&SpaceRequirements>) -> EntryVerdict {
    let Some(required) = required else {
        return EntryVerdict::Unknown;
    };
    match admit_galaxy(support, required) {
        Ok(admission) if admission.role == Role::Spectator => EntryVerdict::SpectatorOnly {
            galaxy: admission.missing.galaxy,
            client: admission.missing.client,
        },
        Ok(_) => EntryVerdict::CanEnter,
        Err(rejection) if rejection.galaxy.is_empty() => EntryVerdict::DependsOnClient {
            asset_packs: rejection.client.asset_packs,
        },
        Err(rejection) => EntryVerdict::Unsupported {
            galaxy: rejection.galaxy,
            client: rejection.client,
        },
    }
}

#[cfg(test)]
mod tests {
    use sg_modules::{
        AssetPackRequirement, MissingSupport, SignedManifestRef, ASSETS_CLASSIC_BASE_V1,
        SYS_ASSETS_STREAM_V1, SYS_SPATIAL_V1,
    };

    use super::*;

    const WARDROBE: &str = "sg.shared.assets.wardrobe.v1";
    const DANCE: &str = "sg.server.script.dance.v1";

    fn galaxy(supports: &[&str]) -> GalaxySupport {
        GalaxySupport::new(supports.iter().copied(), [ASSETS_CLASSIC_BASE_V1])
    }

    fn space(packs: impl IntoIterator<Item = AssetPackRequirement>) -> SpaceRequirements {
        SpaceRequirements::new([SYS_SPATIAL_V1], packs)
    }

    fn streamable() -> AssetPackRequirement {
        let manifest = SignedManifestRef::new("https://assets.example/m.json", "c2ln").unwrap();
        AssetPackRequirement::streamable(WARDROBE, manifest)
    }

    fn verdict(support: &GalaxySupport, required: &SpaceRequirements) -> EntryVerdict {
        super::verdict(support, Some(required))
    }

    fn missing(requirements: &[&str], asset_packs: &[&str]) -> MissingSupport {
        MissingSupport {
            requirements: requirements
                .iter()
                .map(|id| RequirementId::from(*id))
                .collect(),
            asset_packs: asset_packs.iter().map(|id| (*id).into()).collect(),
        }
    }

    fn standing(policy: GalaxyPolicy, entry_rules: &[(&str, Rule)]) -> Standing {
        Standing {
            support: galaxy(&[SYS_SPATIAL_V1]),
            is_open: true,
            policy,
            entry_rules: entry_rules
                .iter()
                .map(|(space_id, rule)| ((*space_id).to_owned(), *rule))
                .collect(),
            terminal_rules: BTreeMap::new(),
        }
    }

    #[test]
    fn a_galaxy_that_supports_everything_can_enter() {
        let classic = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
        let verdict = verdict(&galaxy(&[SYS_SPATIAL_V1]), &space([classic]));
        assert_eq!(verdict, EntryVerdict::CanEnter);
    }

    #[test]
    fn nothing_is_said_about_a_space_that_never_ran() {
        assert_eq!(super::verdict(&galaxy(&[]), None), EntryVerdict::Unknown);
    }

    #[test]
    fn a_pinned_catalog_depends_on_the_client() {
        let pinned =
            AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1).with_catalog_hash("sha256:abc");
        assert_eq!(
            verdict(&galaxy(&[SYS_SPATIAL_V1]), &space([pinned.clone()])),
            EntryVerdict::DependsOnClient {
                asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()]
            }
        );
        // A client cannot make up for what the galaxy itself lacks. Everything missing is named, and
        // whose it is.
        let wardrobe = AssetPackRequirement::local(WARDROBE);
        assert_eq!(
            verdict(&galaxy(&[SYS_SPATIAL_V1]), &space([pinned, wardrobe])),
            EntryVerdict::Unsupported {
                galaxy: missing(&[], &[WARDROBE]),
                client: missing(&[], &[ASSETS_CLASSIC_BASE_V1]),
            }
        );
    }

    #[test]
    fn a_streamable_pack_needs_a_galaxy_that_streams() {
        let streams = galaxy(&[SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1]);
        assert_eq!(
            verdict(&streams, &space([streamable()])),
            EntryVerdict::CanEnter
        );
        assert_eq!(
            verdict(&galaxy(&[SYS_SPATIAL_V1]), &space([streamable()])),
            EntryVerdict::Unsupported {
                galaxy: missing(&[], &[WARDROBE]),
                client: missing(&[], &[]),
            }
        );
    }

    #[test]
    fn everything_that_is_missing_is_named() {
        let requirements = SpaceRequirements::new(
            [DANCE],
            [
                AssetPackRequirement::local(WARDROBE),
                AssetPackRequirement::local("sg.shared.assets.stage.v1"),
            ],
        );
        assert_eq!(
            verdict(&galaxy(&[]), &requirements),
            EntryVerdict::Unsupported {
                galaxy: missing(
                    &[SYS_SPATIAL_V1, DANCE],
                    &[WARDROBE, "sg.shared.assets.stage.v1"]
                ),
                client: missing(&[], &[]),
            }
        );
    }

    #[test]
    fn a_galaxy_that_can_only_watch_learns_what_it_would_take_to_take_part() {
        let requirements = SpaceRequirements {
            spectators: Some([SYS_SPATIAL_V1.into()].into()),
            ..SpaceRequirements::new([DANCE], [])
        };
        assert_eq!(
            verdict(&galaxy(&[SYS_SPATIAL_V1]), &requirements),
            EntryVerdict::SpectatorOnly {
                galaxy: missing(&[DANCE], &[]),
                client: missing(&[], &[]),
            }
        );
        let both = galaxy(&[SYS_SPATIAL_V1, DANCE]);
        assert_eq!(verdict(&both, &requirements), EntryVerdict::CanEnter);
    }

    #[test]
    fn whether_a_player_can_watch_can_depend_on_the_client_alone() {
        let pinned =
            AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1).with_catalog_hash("sha256:abc");
        let requirements = SpaceRequirements {
            spectators: Some([SYS_SPATIAL_V1.into()].into()),
            ..SpaceRequirements::new([DANCE], [pinned])
        };
        assert_eq!(
            verdict(&galaxy(&[SYS_SPATIAL_V1]), &requirements),
            EntryVerdict::DependsOnClient {
                asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()]
            }
        );
        // Without spectators, the galaxy is what stands in the way.
        let strict = SpaceRequirements {
            spectators: None,
            ..requirements
        };
        assert_eq!(
            verdict(&galaxy(&[SYS_SPATIAL_V1]), &strict),
            EntryVerdict::Unsupported {
                galaxy: missing(&[DANCE], &[]),
                client: missing(&[], &[ASSETS_CLASSIC_BASE_V1]),
            }
        );
    }

    #[test]
    fn a_rule_comes_before_the_default_whichever_that_is() {
        use DefaultPolicy::{DefaultAllow, DefaultDeny};
        let rules = [("friends", Rule::Allow), ("rivals", Rule::Block)];
        for (entry, others) in [(DefaultAllow, true), (DefaultDeny, false)] {
            let policy = GalaxyPolicy {
                entry,
                ..GalaxyPolicy::default()
            };
            let standing = standing(policy, &rules);
            assert!(standing.allows("friends"));
            assert!(!standing.allows("rivals"));
            assert_eq!(standing.allows("strangers"), others);
            // Whatever it supports, a Space that it does not allow is closed to it.
            assert_eq!(
                standing.entry("rivals", Some(&space([]))),
                EntryVerdict::NotApproved
            );
        }
    }

    #[test]
    fn terminals_have_their_own_choice_among_what_is_allowed() {
        use DefaultPolicy::{DefaultAllow, DefaultDeny};
        let policy = GalaxyPolicy {
            entry: DefaultAllow,
            terminal: DefaultDeny,
        };
        let mut standing = standing(policy, &[("rivals", Rule::Block)]);
        for space_id in ["cantina", "rivals"] {
            standing
                .terminal_rules
                .insert(space_id.to_owned(), Rule::Allow);
        }
        assert!(standing.advertises("cantina"));
        // Its players may walk in, but the terminals say nothing about it.
        assert!(standing.allows("market") && !standing.advertises("market"));
        // Nobody is sent to a door that is shut.
        assert!(!standing.advertises("rivals"));
    }

    #[test]
    fn a_closed_galaxy_allows_nothing() {
        let policy = GalaxyPolicy {
            entry: DefaultPolicy::DefaultAllow,
            ..GalaxyPolicy::default()
        };
        let closed = Standing {
            is_open: false,
            ..standing(policy, &[("cantina", Rule::Allow)])
        };
        assert!(!closed.allows("cantina") && !closed.advertises("cantina"));
    }
}
