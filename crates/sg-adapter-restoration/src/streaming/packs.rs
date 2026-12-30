//! Getting the manifests of the asset packs a visitor's client needs or can use.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::join_all;
use sg_assets::{AssetFetcher, AssetManifest, ManifestVerifier, SignedAssetManifest};
use sg_proto::StreamManifestDescriptor;
use tokio::time::{timeout_at, Instant};

/// How long the manifests of optional packs may hold up an entry.
const OPTIONAL_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// The same for a client that then has to get packs it cannot do without.
const OPTIONAL_FETCH_TIMEOUT_BESIDE_REQUIRED: Duration = Duration::from_secs(2);
/// How long an optional pack that could not be had is not asked for again.
const UNAVAILABLE_FOR: Duration = Duration::from_secs(300);

/// A pack announced by the Shared Core, with its manifest if that is known already.
pub(super) type WantedPack = (StreamManifestDescriptor, Option<Arc<SignedAssetManifest>>);

/// A pack announced by the Shared Core, with its verified manifest.
pub(super) type VerifiedPack = (StreamManifestDescriptor, Arc<SignedAssetManifest>);

/// The verified packs of one visitor.
#[derive(Debug, Default)]
pub(super) struct ObtainedPacks {
    pub required: Vec<VerifiedPack>,
    /// Those whose manifest could be had.
    pub optional: Vec<VerifiedPack>,
}

/// Every manifest that is known to be genuine, by what identifies it: pack, signature and publisher.
/// Shared Spaces can announce the same one at different addresses.
#[derive(Debug, Default)]
pub(super) struct VerifiedManifests(BTreeMap<(String, String, String), Arc<SignedAssetManifest>>);

impl VerifiedManifests {
    pub fn insert(&mut self, signed: Arc<SignedAssetManifest>) {
        let manifest = &signed.manifest;
        let identity = (
            manifest.asset_pack_id.to_string(),
            signed.signature.clone(),
            manifest.origin_galaxy_id.clone(),
        );
        self.0.insert(identity, signed);
    }

    /// The manifest that `descriptor` announces, wherever it came from. Without a publisher, the
    /// pack and signature have to do.
    pub fn announced_by(
        &self,
        descriptor: &StreamManifestDescriptor,
    ) -> Option<&Arc<SignedAssetManifest>> {
        let StreamManifestDescriptor {
            pack_id,
            signature,
            origin_galaxy_id: publisher,
            ..
        } = descriptor;
        let identity = (pack_id.clone(), signature.clone(), publisher.clone());
        if !publisher.is_empty() {
            return self.0.get(&identity);
        }
        let (first, signed) = self.0.range(identity..).next()?;
        (first.0 == *pack_id && first.1 == *signature).then_some(signed)
    }
}

/// The files that a client has mounted, streamed or as a mod.
#[derive(Debug, Default)]
pub(super) struct MountedFiles {
    /// Digest and pack by path.
    by_path: BTreeMap<String, (String, String)>,
}

/// Two packs have different files under one name, so a client would show one of them wrongly.
#[derive(Debug, thiserror::Error)]
#[error("`{pack}` and `{held_by}` have different files at `{path}`")]
pub(super) struct FileConflict {
    pack: String,
    held_by: String,
    path: String,
}

impl MountedFiles {
    /// Adds the files of a pack, or none of them if one would change a file that is there.
    pub fn add(&mut self, manifest: &AssetManifest) -> Result<(), FileConflict> {
        let pack = manifest.asset_pack_id.as_str();
        for file in &manifest.files {
            let held = self.by_path.get(&file.path);
            if let Some((_, held_by)) = held.filter(|(sha256, _)| *sha256 != file.sha256) {
                return Err(FileConflict {
                    pack: pack.to_owned(),
                    held_by: held_by.clone(),
                    path: file.path.clone(),
                });
            }
        }
        for file in &manifest.files {
            let held = self.by_path.entry(file.path.clone());
            held.or_insert_with(|| (file.sha256.clone(), pack.to_owned()));
        }
        Ok(())
    }
}

/// Where a stream manifest is to be had: pack, address, signature, and optional expected origin.
/// Tells whether that works, while [`VerifiedManifests`] tells what is in it.
pub(super) type ManifestSource = (String, String, String, String);

pub(super) fn source_of(descriptor: &StreamManifestDescriptor) -> ManifestSource {
    (
        descriptor.pack_id.clone(),
        descriptor.manifest_url.clone(),
        descriptor.signature.clone(),
        descriptor.origin_galaxy_id.clone(),
    )
}

/// What is known about manifests and the addresses they are announced at.
#[derive(Debug, Default)]
pub(super) struct ManifestRecords {
    /// The configured manifests and all that were fetched.
    pub verified: VerifiedManifests,
    /// The addresses that manifests were fetched from. None of them is in `unavailable`.
    reachable: BTreeSet<ManifestSource>,
    /// Optional packs that could not be had, and until when to leave them alone.
    unavailable: BTreeMap<ManifestSource, Instant>,
}

impl ManifestRecords {
    /// Records that a manifest was just fetched from `source`.
    fn reached(&mut self, source: ManifestSource) {
        self.unavailable.remove(&source);
        self.reachable.insert(source);
    }

    /// Records that an optional pack could just now not be had from `source`.
    fn failed(&mut self, source: ManifestSource) {
        let now = Instant::now();
        self.unavailable.retain(|_, until| *until > now);
        // Another visitor may have reached the address while this one waited for it.
        self.reachable.remove(&source);
        self.unavailable.insert(source, now + UNAVAILABLE_FOR);
    }

    /// Whether the last fetch from `source` worked.
    pub fn is_reachable(&self, source: &ManifestSource) -> bool {
        self.reachable.contains(source)
    }

    /// Whether an optional pack could not be had from `source` a moment ago.
    pub fn is_unavailable(&self, source: &ManifestSource) -> bool {
        let until = self.unavailable.get(source);
        until.is_some_and(|until| *until > Instant::now())
    }
}

/// The [`ManifestRecords`] that an adapter shares with its fetches. Each fetch records what it learns
/// as soon as it does, so that nothing is lost with a visitor who leaves and the latest news about
/// an address counts.
#[derive(Clone, Debug, Default)]
pub(super) struct SharedManifests(Arc<Mutex<ManifestRecords>>);

impl SharedManifests {
    pub fn lock(&self) -> MutexGuard<'_, ManifestRecords> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Fetches the manifests that are not known yet, and verifies all of them. The visitor cannot enter
/// if a required one is not to be had by `deadline`. `manifests` learns about each on its own.
pub(super) async fn obtain_packs(
    fetcher: &AssetFetcher,
    verifier: &ManifestVerifier,
    manifests: &SharedManifests,
    required: Vec<WantedPack>,
    optional: Vec<WantedPack>,
    deadline: Instant,
) -> Result<ObtainedPacks, String> {
    let source = &VerifyingSource {
        fetcher,
        verifier,
        manifests,
    };
    let now = Instant::now();
    let left = deadline.saturating_duration_since(now);
    let patience = if required.is_empty() {
        OPTIONAL_FETCH_TIMEOUT.min(left / 2)
    } else {
        OPTIONAL_FETCH_TIMEOUT_BESIDE_REQUIRED.min(left / 10)
    };
    let optional_deadline = now + patience;
    let required = async {
        let mut packs = Vec::with_capacity(required.len());
        for (descriptor, known) in required {
            let signed = source.obtain(&descriptor, known);
            let signed = timeout_at(deadline, signed).await;
            let late = |_| Err("the asset pack manifests did not arrive in time".to_owned());
            packs.push((descriptor, signed.unwrap_or_else(late)?));
        }
        Ok::<_, String>(packs)
    };
    let optional = join_all(optional.into_iter().map(|(descriptor, known)| async move {
        let signed = source.obtain(&descriptor, known);
        let signed = timeout_at(optional_deadline, signed).await;
        let late = |_| Err("it did not arrive in time".to_owned());
        match signed.unwrap_or_else(late) {
            Ok(signed) => Some((descriptor, signed)),
            Err(reason) => {
                tracing::warn!(pack = descriptor.pack_id, reason, "going without a pack");
                manifests.lock().failed(source_of(&descriptor));
                None
            }
        }
    }));
    let (required, optional) = tokio::try_join!(required, async { Ok(optional.await) })?;
    Ok(ObtainedPacks {
        required,
        optional: optional.into_iter().flatten().collect(),
    })
}

/// Gets manifests and remembers those that proved genuine.
struct VerifyingSource<'a> {
    fetcher: &'a AssetFetcher,
    verifier: &'a ManifestVerifier,
    manifests: &'a SharedManifests,
}

impl VerifyingSource<'_> {
    /// The manifest that `descriptor` announces, if it also is of the version pinned there.
    async fn obtain(
        &self,
        descriptor: &StreamManifestDescriptor,
        known: Option<Arc<SignedAssetManifest>>,
    ) -> Result<Arc<SignedAssetManifest>, String> {
        let pack = &descriptor.pack_id;
        let fetched = known.is_none();
        let signed = match known {
            Some(signed) => signed,
            None => {
                let url = &descriptor.manifest_url;
                let raw = self.fetcher.fetch_manifest_bytes(url).await;
                let raw = raw.map_err(|error| {
                    format!("failed to fetch manifest for `{pack}` from `{url}`: {error}")
                })?;
                let parsed = SignedAssetManifest::from_json_bytes(&raw)
                    .map_err(|error| format!("invalid manifest JSON for `{pack}`: {error}"))?;
                Arc::new(parsed)
            }
        };
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_secs());
        let expected_origin = (!descriptor.origin_galaxy_id.is_empty())
            .then_some(descriptor.origin_galaxy_id.as_str());
        self.verifier
            .verify_for_origin(
                &signed,
                pack,
                &descriptor.signature,
                expected_origin,
                now_unix,
            )
            .map_err(|error| format!("manifest verification failed for `{pack}`: {error}"))?;
        // Also if the pin is of another version. Nothing else tells that the space contradicts
        // itself, and clients that match the pin alone must not get in.
        self.manifests.lock().verified.insert(signed.clone());

        let expected = &descriptor.catalog_hash;
        if !expected.is_empty() && !signed.manifest.matches_hash(expected) {
            let actual = signed.manifest.default_hash();
            return Err(format!(
                "manifest catalog_hash `{actual}` for `{pack}` does not match expected `{expected}`"
            ));
        }
        if fetched {
            self.manifests.lock().reached(source_of(descriptor));
        }
        Ok(signed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_is_known_by_pack_signature_and_publisher_and_not_by_address() {
        const PACK: &str = "lowlight.shared.assets.festival_wear.v1";
        let signed = |publisher: &str, signature: &str| SignedAssetManifest {
            manifest: AssetManifest {
                schema_version: sg_assets::MANIFEST_SCHEMA_VERSION,
                asset_pack_id: PACK.into(),
                origin_galaxy_id: publisher.into(),
                namespace_prefix: format!("shared/{publisher}/"),
                issued_at_unix: 0,
                expires_at_unix: None,
                bundles: Vec::new(),
                files: Vec::new(),
                templates: Vec::new(),
                key_id: None,
            },
            signature: signature.into(),
        };
        let mut known = VerifiedManifests::default();
        for (publisher, signature) in [("lowlight", "a"), ("lowlight", "c"), ("rival", "d")] {
            known.insert(Arc::new(signed(publisher, signature)));
        }
        for (pack, signature, publisher, expected) in [
            (PACK, "a", "lowlight", Some("lowlight")),
            (PACK, "d", "rival", Some("rival")),
            (PACK, "a", "", Some("lowlight")),
            (PACK, "d", "", Some("rival")),
            (PACK, "a", "rival", None),
            (PACK, "b", "", None),
            (PACK, "e", "", None),
            ("lowlight.shared.assets.a.v1", "a", "", None),
        ] {
            for address in ["https://one.example/m.json", "https://two.example/m.json"] {
                let found = known.announced_by(&StreamManifestDescriptor {
                    pack_id: pack.into(),
                    manifest_url: address.into(),
                    signature: signature.into(),
                    origin_galaxy_id: publisher.into(),
                    ..Default::default()
                });
                let found =
                    found.map(|signed| (&*signed.signature, &*signed.manifest.origin_galaxy_id));
                assert_eq!(found, expected.map(|publisher| (signature, publisher)));
            }
        }
    }
}
