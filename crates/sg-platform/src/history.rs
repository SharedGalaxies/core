//! What Origin Galaxies vouch for: which signed records are accepted, and how an export proves
//! itself without the Platform or the galaxy.

use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sg_platform_api::signed::{open, parse_public_key};
use sg_platform_api::{
    AttestationProof, GalaxyKeys, HistoryAttestation, LinkEvent, OwnerPassport, Provenance,
};
use sg_proto::CharacterShell;

use crate::store::NewAttestation;
use crate::text::{is_date, is_line};

/// Most records that are read for one character.
pub const MAX_RECORDS: usize = 200;
const MAX_TITLE_CHARS: usize = 120;
const MAX_RECORD_ID_BYTES: usize = 256;

/// Checks one signed record that came with `shell`, which the caller knows to be `keys`' galaxy's.
/// It counts only if one of these keys signed it for this very character.
pub fn accept(
    signed: &str,
    keys: &[VerifyingKey],
    shell: &CharacterShell,
) -> Option<NewAttestation> {
    let opened = open::<HistoryAttestation>(signed, keys).ok()?;
    let record = &opened.record;
    let fits = record.origin_galaxy_id == shell.origin_galaxy_id
        && record.canonical_character_id == shell.canonical_character_id
        && (1..=MAX_RECORD_ID_BYTES).contains(&record.record_id.len())
        && !record.title.is_empty()
        && is_line(&record.title, MAX_TITLE_CHARS)
        && is_date(&record.when);
    fits.then(|| NewAttestation {
        signed: signed.to_owned(),
        opened,
    })
}

/// Answer of `GET /api/v1/me/export`: everything the account holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Export {
    pub exported_at_unix: u64,
    pub passport: OwnerPassport,
    /// How the player signs in.
    #[serde(default)]
    pub sign_in_methods: serde_json::Value,
    /// Everything that happened to the account's links.
    #[serde(default)]
    pub link_events: Vec<LinkEvent>,
    pub characters: Vec<ExportedCharacter>,
    /// The signed text of every verified history entry.
    pub attestations: Vec<AttestationProof>,
    /// Listings, chapter claims that no galaxy has confirmed yet, memberships, stories, dates of
    /// Shared Spaces, follows, reminders and the whole inbox.
    pub directory: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportedCharacter {
    pub shell_id: String,
    pub public: bool,
    /// Set while the owner has unlinked it.
    #[serde(default)]
    pub unlinked_at_unix: Option<u64>,
    pub origin_guild_id: Option<String>,
    pub shell: CharacterShell,
}

/// One history entry that a galaxy provably signed.
#[derive(Clone, Debug, PartialEq)]
pub struct Verified {
    pub record: HistoryAttestation,
    /// The galaxy has stopped signing with this key.
    pub key_retired: bool,
}

/// Checks an export against keys the verifier has from elsewhere, both as JSON. Every entry that
/// claims to be signed must be, by a key of the galaxy it names, for a character in the export.
///
/// `trust` is an answer of `GET /api/v1/galaxies/keys`. The keys inside the export prove nothing.
pub fn verify_export(export: &str, trust: &str) -> Result<Vec<Verified>> {
    let export: Export = serde_json::from_str(export).context("the export cannot be read")?;
    let trust: Vec<GalaxyKeys> =
        serde_json::from_str(trust).context("the trust file cannot be read")?;
    let mut keys: BTreeMap<&str, Vec<(VerifyingKey, bool)>> = BTreeMap::new();
    for galaxy in &trust {
        for key in &galaxy.history_public_keys {
            let parsed = parse_public_key(&key.key)
                .with_context(|| format!("`{}` in the trust file is not a key", key.key))?;
            let of_galaxy = keys.entry(&galaxy.galaxy_id).or_default();
            of_galaxy.push((parsed, key.retired));
        }
    }

    let mut verified = BTreeMap::new();
    for proof in &export.attestations {
        let entry = verify_proof(proof, &keys, &export.characters)
            .with_context(|| format!("history entry `{}`", proof.entry_id))?;
        ensure!(
            verified.insert(&proof.entry_id, entry).is_none(),
            "history entry `{}` is there twice",
            proof.entry_id
        );
    }

    let shown = export.passport.as_others_see_it.history.iter();
    let owned = export.passport.characters.iter();
    let owned = owned.chain(&export.passport.unlinked);
    let owned = owned.flat_map(|character| &character.history);
    for entry in shown.chain(owned) {
        let Provenance::Origin { galaxy_id } = &entry.provenance else {
            continue;
        };
        let backed = verified.get(&entry.entry_id).is_some_and(|proven| {
            proven.record.origin_galaxy_id == *galaxy_id
                && proven.record.title == entry.title
                && proven.record.when == entry.when
        });
        ensure!(
            backed,
            "`{}` is shown as signed by `{galaxy_id}`, and no signature in the export says so",
            entry.title
        );
    }
    Ok(verified.into_values().collect())
}

fn verify_proof(
    proof: &AttestationProof,
    trust: &BTreeMap<&str, Vec<(VerifyingKey, bool)>>,
    characters: &[ExportedCharacter],
) -> Result<Verified> {
    let every_key: Vec<VerifyingKey> = trust.values().flatten().map(|(key, _)| *key).collect();
    let opened = open::<HistoryAttestation>(&proof.signed, &every_key)?;
    let record = opened.record;
    let Some((_, key_retired)) = trust
        .get(record.origin_galaxy_id.as_str())
        .and_then(|keys| keys.iter().find(|(key, _)| *key == opened.key))
    else {
        bail!("it is signed by another galaxy than the one it names");
    };
    ensure!(
        proof.claims == record && parse_public_key(&proof.public_key) == Some(opened.key),
        "the export describes it differently from what was signed"
    );
    ensure!(
        characters.iter().any(|character| {
            character.shell.origin_galaxy_id == record.origin_galaxy_id
                && character.shell.canonical_character_id == record.canonical_character_id
        }),
        "it is about a character that is not in the export"
    );
    Ok(Verified {
        key_retired: *key_retired,
        record,
    })
}
