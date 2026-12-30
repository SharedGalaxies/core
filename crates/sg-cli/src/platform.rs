//! Tells the Platform what this Shared Core node hosts and how busy it is.
//!
//! The Platform is optional. The reports run in a task of their own that only looks at the gateway,
//! so a Platform that is down, slow or refusing changes nothing for visitors.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use sg_gateway::OccupancyReader;
use sg_platform_api::client::PlatformClient;
use sg_platform_api::{
    signed, ClientError, HeartbeatReport, HostedSpace, NodeHeartbeat, PresenceKey,
    MAX_PRESENCE_MARKS, MAX_REQUEST_BYTES,
};
use sg_space::SpaceOccupancy;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::generate_admission_id;
use crate::keys::parse_signing_key;

/// The `[platform]` table: which Platform lists this node's Shared Spaces.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformConfig {
    /// The Platform's public URL. Plaintext `http://` is accepted only on this host.
    pub url: String,
    /// The name the Platform gives itself, so that no other can replay a report.
    pub audience: String,
    /// What the Platform calls this node.
    pub node_id: String,
    /// File with the base64 Ed25519 private key that signs the reports. A relative path starts at the
    /// configuration file's directory.
    pub node_key_file: PathBuf,
    /// File with the secret that this node shares with the Platform, as `sg-platform init` wrote it.
    /// Reports mark who is present with it. Without one they do not say, and the nights that are
    /// hosted here count for nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_key_file: Option<PathBuf>,
}

/// When a [`Reporter`] speaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cadence {
    /// Between reports while nothing notable happens.
    pub interval: Duration,
    /// How often it looks whether a room emptied or filled, which it reports at once.
    pub watch: Duration,
    /// Wait after a first failure. It doubles with each further one, up to `longest_retry`.
    pub first_retry: Duration,
    pub longest_retry: Duration,
    /// How long the last report may hold up a shutdown.
    pub farewell: Duration,
}

impl Default for Cadence {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
            watch: Duration::from_millis(500),
            first_retry: Duration::from_secs(1),
            longest_retry: Duration::from_secs(60),
            farewell: Duration::from_secs(3),
        }
    }
}

/// Everything a report needs. Nothing is sent before [`Self::start`].
pub struct Reporter {
    client: PlatformClient,
    key: SigningKey,
    presence_key: Option<PresenceKey>,
    audience: String,
    node_id: String,
    occupancy: OccupancyReader,
    cadence: Cadence,
}

impl Reporter {
    pub fn new(
        config: &PlatformConfig,
        base_dir: Option<&Path>,
        occupancy: OccupancyReader,
        cadence: Cadence,
    ) -> Result<Self> {
        for (name, value) in [("audience", &config.audience), ("node_id", &config.node_id)] {
            if value.trim().is_empty() {
                bail!("`platform.{name}` must not be empty");
            }
        }
        let (client, key) = credentials(config, base_dir)?;
        let located = |file: &PathBuf| located(file, base_dir);
        let presence_key = match config.presence_key_file.as_ref().map(located) {
            Some(file) => Some(read_presence_key(&file).with_context(|| {
                format!("invalid `platform.presence_key_file` `{}`", file.display())
            })?),
            None => {
                tracing::warn!(
                    "no `platform.presence_key_file`: the Platform counts no hosted nights here"
                );
                None
            }
        };
        Ok(Self {
            client,
            key,
            presence_key,
            audience: config.audience.clone(),
            node_id: config.node_id.clone(),
            occupancy,
            cadence,
        })
    }

    /// Reports from now on, starting at once.
    pub fn start(self) -> Publisher {
        let (stop, stopped) = watch::channel(());
        Publisher {
            stop: Some(stop),
            task: tokio::spawn(self.run(stopped)),
        }
    }

    async fn run(self, mut stopped: watch::Receiver<()>) {
        // Unpredictable, so that no two starts of a node are taken for the same one.
        let boot_id = generate_admission_id();
        let mut seq = 0;
        let mut health = Health::Unknown;
        let mut retry = self.cadence.first_retry;
        loop {
            let started = Instant::now();
            let spaces = self.occupancy.read();
            let reported = Extremes::of(&spaces);
            seq += 1;
            let sent = tokio::select! {
                biased;
                _ = stopped.changed() => break,
                sent = self.send(&boot_id, seq, &spaces) => sent,
            };
            let next = match &sent {
                Ok(()) => {
                    retry = self.cadence.first_retry;
                    self.next_occasion(started + self.cadence.interval, Some(reported))
                }
                Err(_) => {
                    let wait = retry;
                    retry = (retry * 2).min(self.cadence.longest_retry);
                    self.next_occasion(Instant::now() + wait, None)
                }
            };
            health = health.after(sent);
            tokio::select! {
                biased;
                _ = stopped.changed() => break,
                () = next => {}
            }
        }
        // Hosting nothing any more, the node's rooms go offline at once instead of 45 seconds later.
        let farewell = self.send(&boot_id, seq + 1, &[]);
        match tokio::time::timeout(self.cadence.farewell, farewell).await {
            Ok(Ok(())) => tracing::info!("told the Platform that this node stops"),
            _ => tracing::warn!("could not tell the Platform that this node stops"),
        }
    }

    /// Waits until `due`, or until a room emptied or filled since `reported`.
    async fn next_occasion(&self, due: Instant, reported: Option<Extremes>) {
        let Some(reported) = reported else {
            return tokio::time::sleep_until(due).await;
        };
        while Instant::now() < due {
            tokio::time::sleep_until(due.min(Instant::now() + self.cadence.watch)).await;
            if Extremes::of(&self.occupancy.read()) != reported {
                return;
            }
        }
    }

    async fn send(
        &self,
        boot_id: &str,
        seq: u64,
        spaces: &[SpaceOccupancy],
    ) -> Result<(), ClientError> {
        let heartbeat = NodeHeartbeat {
            node_id: self.node_id.clone(),
            audience: self.audience.clone(),
            boot_id: boot_id.to_owned(),
            seq,
            sent_at_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |now| now.as_secs()),
            spaces: hosted(self.presence_key.as_ref(), boot_id, seq, spaces),
        };
        self.client.heartbeat(&self.key, &heartbeat).await
    }
}

/// A running [`Reporter`]. Dropping it stops the reports without a last one.
pub struct Publisher {
    /// Nothing is ever sent: dropping the sender is the stop signal.
    stop: Option<watch::Sender<()>>,
    task: JoinHandle<()>,
}

impl Publisher {
    /// Tells the Platform that nothing is hosted any more, for as long as [`Cadence::farewell`]
    /// allows.
    pub async fn shutdown(mut self) {
        self.stop = None;
        if let Err(error) = (&mut self.task).await {
            tracing::error!(%error, "Platform reports failed");
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What one heartbeat says about `spaces`. The visitors are in it only as marks, which are for this
/// heartbeat alone and which nobody can read without `key`.
fn hosted(
    key: Option<&PresenceKey>,
    boot_id: &str,
    seq: u64,
    spaces: &[SpaceOccupancy],
) -> Vec<HostedSpace> {
    let count = |visitors: usize| u32::try_from(visitors).unwrap_or(u32::MAX);
    let mut marks_left = MAX_PRESENCE_MARKS;
    let hosted = |space: &SpaceOccupancy| {
        let fits = space.characters.len() <= marks_left;
        let key = key.filter(|_| fits);
        let mark = |key: &PresenceKey| {
            let marks = space.characters.iter().map(|character| {
                key.mark(
                    boot_id,
                    seq,
                    &space.space_id,
                    &character.origin_galaxy_id,
                    &character.canonical_character_id,
                )
            });
            marks.collect()
        };
        marks_left -= if fits { space.characters.len() } else { 0 };
        HostedSpace {
            space_id: space.space_id.clone(),
            scene_id: space.scene_id.clone(),
            visitors: count(space.visitors),
            max_visitors: count(space.max_visitors),
            galaxies: space.galaxies.clone(),
            requirements: space.requirements.clone(),
            present: key.map(mark).unwrap_or_default(),
        }
    };
    spaces.iter().map(hosted).collect()
}

/// Checks that the Platform will read every report about `spaces`, however full they get. It refuses
/// one that is too long, and then all rooms of the node would go offline, perhaps in the middle of a
/// night. Visitors come from `origins` only.
pub(crate) fn check_report_size(
    config: &PlatformConfig,
    origins: &BTreeSet<String>,
    spaces: &[SpaceOccupancy],
) -> Result<()> {
    let longest = longest_report(config, origins, spaces);
    if longest > MAX_REQUEST_BYTES {
        bail!(
            "the reports to the Platform would be too long: with every Shared Space full, one takes \
             {longest} bytes, and the Platform reads {MAX_REQUEST_BYTES}; host fewer Shared Spaces \
             on this node, or ones that require less"
        );
    }
    Ok(())
}

/// The length of the longest request that a [`Reporter`] can make about `spaces`.
fn longest_report(
    config: &PlatformConfig,
    origins: &BTreeSet<String>,
    spaces: &[SpaceOccupancy],
) -> usize {
    // JSON escapes some characters, so the longest ID is not always the one that takes the most room.
    let written = |id: &str| serde_json::to_string(id).map_or(id.len(), |json| json.len());
    let mut origins: Vec<&String> = origins.iter().collect();
    origins.sort_by_cached_key(|origin| std::cmp::Reverse(written(origin)));
    let mut spaces = hosted(None, "", 0, spaces);
    for space in &mut spaces {
        space.visitors = space.max_visitors;
        let present = origins.iter().take(space.max_visitors as usize);
        space.galaxies = present.map(|origin| (*origin).clone()).collect();
    }
    if config.presence_key_file.is_some() {
        // Marks take the most room when they are spread over as many Shared Spaces as possible. All
        // have the same length, whatever the key.
        let key = PresenceKey::from_bytes([0; 32]);
        let mut marks = (0..MAX_PRESENCE_MARKS as u64).map(|n| key.mark("", n, "", "", ""));
        for most in [1, usize::MAX] {
            for space in &mut spaces {
                let most = most.min(space.max_visitors as usize);
                let free = most.saturating_sub(space.present.len());
                space.present.extend(marks.by_ref().take(free));
            }
        }
    }
    let heartbeat = NodeHeartbeat {
        node_id: config.node_id.clone(),
        audience: config.audience.clone(),
        boot_id: generate_admission_id(),
        seq: u64::MAX,
        sent_at_unix: u64::MAX,
        spaces,
    };
    let report = HeartbeatReport {
        heartbeat: signed::seal(&SigningKey::from_bytes(&[0; 32]), &heartbeat),
    };
    let body = serde_json::to_vec(&report).expect("a report holds only what JSON can express");
    body.len()
}

/// Which rooms are empty and which are full, in the order they were read.
#[derive(PartialEq, Eq)]
struct Extremes(Vec<(bool, bool)>);

impl Extremes {
    fn of(spaces: &[SpaceOccupancy]) -> Self {
        let extremes =
            |space: &SpaceOccupancy| (space.visitors == 0, space.visitors >= space.max_visitors);
        Self(spaces.iter().map(extremes).collect())
    }
}

/// How the last report went. The log names a change once, not every report.
enum Health {
    Unknown,
    Heard,
    Failing(String),
}

impl Health {
    fn after(self, sent: Result<(), ClientError>) -> Self {
        match sent {
            Ok(()) => {
                if !matches!(self, Self::Heard) {
                    tracing::info!("the Platform lists this node");
                }
                Self::Heard
            }
            Err(error) => {
                // What a refusal says may change every time, but its code does not.
                let reason = match &error {
                    ClientError::Refused { status, error } => format!("{status} {}", error.code),
                    other => other.to_string(),
                };
                if !matches!(&self, Self::Failing(known) if *known == reason) {
                    tracing::warn!(%error, "the Platform does not list this node; visits go on");
                }
                Self::Failing(reason)
            }
        }
    }
}

/// How this node reaches the Platform, and the key it signs with.
pub(crate) fn credentials(
    config: &PlatformConfig,
    base_dir: Option<&Path>,
) -> Result<(PlatformClient, SigningKey)> {
    let client = PlatformClient::new(&config.url).context("invalid `platform.url`")?;
    let key_file = located(&config.node_key_file, base_dir);
    let key = read_key(&key_file)
        .with_context(|| format!("invalid `platform.node_key_file` `{}`", key_file.display()))?;
    Ok((client, key))
}

fn located(file: &Path, base_dir: Option<&Path>) -> PathBuf {
    base_dir.map_or_else(|| file.to_owned(), |dir| dir.join(file))
}

fn read_key(path: &Path) -> Result<SigningKey> {
    let text = fs::read_to_string(path).context("cannot read the file")?;
    warn_if_exposed(path);
    parse_signing_key(&text).map_err(|_| anyhow!("it must hold one base64 Ed25519 private key"))
}

fn read_presence_key(path: &Path) -> Result<PresenceKey> {
    let text = fs::read_to_string(path).context("cannot read the file")?;
    warn_if_exposed(path);
    PresenceKey::parse(&text).context("it must hold the secret that `sg-platform init` wrote")
}

#[cfg(unix)]
fn warn_if_exposed(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if fs::metadata(path).is_ok_and(|file| file.permissions().mode() & 0o077 != 0) {
        tracing::warn!(path = %path.display(), "other users of this host can read this key");
    }
}

#[cfg(not(unix))]
fn warn_if_exposed(_path: &Path) {}

#[cfg(test)]
mod tests {
    use sg_space::CharacterRef;

    use super::*;

    /// The Platform refuses a heartbeat that is too large, and then every room would go offline.
    #[test]
    fn a_crowd_is_reported_without_marks_rather_than_not_at_all() {
        let room = |space_id: &str, visitors: usize| SpaceOccupancy {
            space_id: space_id.into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            visitors,
            max_visitors: 5000,
            galaxies: Default::default(),
            characters: (0..visitors)
                .map(|id| CharacterRef::new("lowlight", id.to_string()))
                .collect(),
            requirements: Default::default(),
        };
        let rooms = [room("a", 600), room("b", 600), room("c", 400), room("d", 1)];
        let key = PresenceKey::from_bytes([1; 32]);
        let spaces = hosted(Some(&key), "boot", 1, &rooms);
        let marks: Vec<usize> = spaces.iter().map(|space| space.present.len()).collect();
        assert_eq!(marks, [600, 0, 400, 0]);
        let visitors: Vec<u32> = spaces.iter().map(|space| space.visitors).collect();
        assert_eq!(visitors, [600, 600, 400, 1]);

        let heartbeat = NodeHeartbeat {
            node_id: "node-1".into(),
            audience: "platform.test".into(),
            boot_id: "boot".into(),
            seq: 1,
            sent_at_unix: 0,
            spaces,
        };
        let sealed = sg_platform_api::signed::seal(&SigningKey::from_bytes(&[1; 32]), &heartbeat);
        assert!(sealed.len() < 32 * 1024, "{}", sealed.len());

        // What is checked before a node starts covers this report, and is not far from it.
        let config = PlatformConfig {
            url: "https://platform.test".into(),
            audience: heartbeat.audience.clone(),
            node_id: heartbeat.node_id.clone(),
            node_key_file: "node.key".into(),
            presence_key_file: Some("presence.key".into()),
        };
        let report = HeartbeatReport { heartbeat: sealed };
        let length = serde_json::to_vec(&report).unwrap().len();
        let longest = longest_report(&config, &["lowlight".into()].into(), &rooms);
        assert!(
            (length..length + 512).contains(&longest),
            "{length} {longest}"
        );

        // Without a key nobody is marked, least of all in a way that others could read.
        let unmarked = hosted(None, "boot", 1, &rooms);
        assert!(unmarked.iter().all(|space| space.present.is_empty()));
    }
    /// Visitors may come from the galaxy whose ID is short but takes the most room in a report.
    #[test]
    fn an_origin_counts_as_long_as_json_writes_it() {
        let config = PlatformConfig {
            url: "https://platform.test".into(),
            audience: "platform.test".into(),
            node_id: "node-1".into(),
            node_key_file: "node.key".into(),
            presence_key_file: None,
        };
        let room = SpaceOccupancy {
            space_id: "a".into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            visitors: 0,
            max_visitors: 1,
            galaxies: Default::default(),
            characters: Default::default(),
            requirements: Default::default(),
        };
        let longest = |origins: &[&str]| {
            let origins = origins.iter().map(|origin| origin.to_string()).collect();
            longest_report(&config, &origins, std::slice::from_ref(&room))
        };
        let (plain, escaped) = ("a".repeat(64), "\\".repeat(63));
        assert!(longest(&[&escaped]) > longest(&[&plain]));
        assert_eq!(longest(&[&plain, &escaped]), longest(&[&escaped]));
    }
}
