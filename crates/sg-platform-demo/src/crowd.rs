//! Visitors who come and go in the cantina, so that there is somebody to count.
//!
//! Each galaxy has one connection to the Shared Core, as its Origin Adapter would, and everyone who
//! enters does it with a fresh visit token from the Platform.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sg_adapter_common::client::{AdapterClientConfig, SgAdapterClient};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::VisitRequest;
use sg_proto::{CharacterShell, EnterSpaceRequest, Payload};
use tokio::task::JoinSet;
use tokio::time::{interval_at, Instant};

use crate::network::{Network, CANTINA};

/// Galaxy, how often somebody there comes or goes, and who.
const REGULARS: [(&str, Duration, &[&str]); 3] = [
    (
        "lowlight",
        Duration::from_secs(9),
        &[
            "Doma Reen",
            "Ilo Marsh",
            "Vess",
            "Kettle",
            "Nia Farrow",
            "Oren Dusk",
            "Pell",
            "Sable Wynn",
        ],
    ),
    (
        "tidewater",
        Duration::from_secs(14),
        &["Corrin", "Ansa Vale", "Brill", "Tov", "Merrow", "Hask"],
    ),
    (
        "emberwake",
        Duration::from_secs(23),
        &["Jun Ash", "Ember Sill", "Rook", "Tessaly"],
    ),
];

/// Whose turn it is. Everyone on it comes up twice, so a full round leaves the room as it was.
const ORDER: [usize; 12] = [0, 1, 0, 2, 3, 1, 4, 2, 5, 3, 5, 4];

/// The visitors, for as long as this value lives.
pub struct Crowd {
    galaxies: JoinSet<()>,
}

impl Crowd {
    /// Lets everyone in and then has them come and go.
    pub async fn start(network: &Network) -> Result<Self> {
        let mut galaxies = JoinSet::new();
        for (galaxy_id, pace, names) in REGULARS {
            let config = network.shared_core(galaxy_id, "demo-crowd")?;
            let mut table = Table::new(network.directory(galaxy_id)?, galaxy_id, config).await?;
            for name in names {
                table.enter(name).await?;
            }
            galaxies.spawn(async move {
                if let Err(error) = table.come_and_go(pace, names).await {
                    tracing::warn!(galaxy = galaxy_id, "the visitors went home: {error:#}");
                }
            });
        }
        Ok(Self { galaxies })
    }

    /// Everyone leaves.
    pub async fn stop(mut self) {
        self.galaxies.shutdown().await;
    }
}

/// The visitors of one galaxy.
struct Table {
    directory: PlatformClient,
    galaxy_id: &'static str,
    core: SgAdapterClient,
    /// Visit IDs by name.
    here: BTreeMap<&'static str, u64>,
}

impl Table {
    async fn new(
        directory: PlatformClient,
        galaxy_id: &'static str,
        config: AdapterClientConfig,
    ) -> Result<Self> {
        Ok(Self {
            directory,
            galaxy_id,
            core: SgAdapterClient::connect(config).await?,
            here: BTreeMap::new(),
        })
    }

    async fn enter(&mut self, name: &'static str) -> Result<()> {
        let character = format!(
            "{}-{}",
            self.galaxy_id,
            name.to_lowercase().replace(' ', "-")
        );
        let request = VisitRequest {
            canonical_character_id: character.clone(),
            origin_guild_id: None,
            client: None,
        };
        let grant = self.directory.visit_token(CANTINA, &request).await?;
        let seq = self
            .core
            .enter_space(EnterSpaceRequest {
                space_id: CANTINA.into(),
                visit_token: grant.visit_token,
                character_shell: Some(CharacterShell {
                    canonical_character_id: character,
                    origin_galaxy_id: self.galaxy_id.into(),
                    display_name: name.into(),
                    species_template: "object/creature/player/human_female.iff".into(),
                    scale: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await?;
        loop {
            let envelope = self.core.recv().await?.context("the connection closed")?;
            match envelope.payload {
                Some(Payload::EnterSpaceResp(answer)) => {
                    if let Some(rejection) = answer.rejection {
                        bail!("{name} is not let in (request {seq}): {rejection:?}");
                    }
                    self.here.insert(name, answer.visit_id);
                    return Ok(());
                }
                // The others in the room are of no interest to someone who only gets counted.
                _ => continue,
            }
        }
    }

    /// Every `pace`, the next one in turn comes in if they are out, and leaves if they are in.
    async fn come_and_go(mut self, pace: Duration, names: &'static [&'static str]) -> Result<()> {
        let mut turns = interval_at(Instant::now() + pace, pace);
        let mut turn = 0;
        loop {
            tokio::select! {
                received = self.core.recv() => {
                    received?.context("the Shared Core closed the connection")?;
                }
                _ = turns.tick() => {
                    let name = names[ORDER[turn % ORDER.len()] % names.len()];
                    turn += 1;
                    match self.here.remove(name) {
                        Some(visit_id) => {
                            self.core.leave_space(visit_id).await?;
                        }
                        None => self.enter(name).await?,
                    }
                }
            }
        }
    }
}
