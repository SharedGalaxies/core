//! Mods: published asset packs as one archive that a player installs, for clients that cannot
//! stream.
//!
//! A mod holds exactly the files its publishers signed, at the paths a streaming client mounts them
//! at, so a galaxy's adapter treats both the same. Two things are added, because the client looks
//! files up without help here: the names of [`lookup_names`], and the client's own list of object
//! templates with those of the packs added. Nothing else is in it, and no other file of the client
//! is replaced.
//!
//! Next to the archive goes a [`ModReceipt`] with the signed manifests. With it, [`verify_mod`]
//! tells which packs an archive really holds, without a connection to their publishers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sg_modules::AssetPackClaim;

use crate::builder::IffNode;
use crate::lookup::lookup_names;
use crate::manifest::{
    sha256_hex, AssetManifest, BundleChunk, ManifestError, ManifestVerifier, SignedAssetManifest,
};
use crate::path::{swg_crc32, swg_crc32_normalized};
use crate::tre::{
    verify_tre_v5_against_manifest, TreError, TreV5Builder, TreV5Reader, OBJECT_TEMPLATE_TABLE,
};

/// Version of [`ModReceipt`].
pub const MOD_RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Errors from building or verifying a mod.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModPackError {
    #[error("a mod needs at least one asset pack")]
    NoPacks,
    #[error("asset pack `{0}` was added twice")]
    DuplicatePack(String),
    #[error("manifest of an asset pack: {0}")]
    Manifest(#[from] ManifestError),
    #[error("archive: {0}")]
    Archive(#[from] TreError),
    #[error("`{first_pack}` and `{second_pack}` have different files at `{path}`; install one")]
    ConflictingFile {
        path: String,
        first_pack: String,
        second_pack: String,
    },
    #[error(
        "these asset packs have new object templates, so the mod needs the client's own \
         `{OBJECT_TEMPLATE_TABLE}` to add them to"
    )]
    NeedsTemplateTable,
    #[error("the client's `{OBJECT_TEMPLATE_TABLE}` cannot be read: {0}")]
    InvalidTemplateTable(String),
    #[error("template `{path}` has the same checksum as the client's `{taken_by}`")]
    TemplateCrcTaken { path: String, taken_by: String },
    #[error("unsupported mod receipt version {0} (expected {MOD_RECEIPT_SCHEMA_VERSION})")]
    UnsupportedReceipt(u32),
    #[error("the mod lacks `{path}` of asset pack `{pack_id}`")]
    MissingFile { path: String, pack_id: String },
    #[error("`{path}` in the mod is not as asset pack `{pack_id}` has it")]
    ChangedFile { path: String, pack_id: String },
    #[error("the mod has `{0}`, which is in none of its asset packs")]
    UnknownFile(String),
    #[error("the archive is not the one that its receipt was made for")]
    WrongArchive,
    #[error("the mod's list of object templates {0}")]
    WrongTemplateTable(String),
}

/// One asset pack in a mod, for people and programs to read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModPackEntry {
    pub pack_id: String,
    /// The Origin Galaxy or creator that signed it.
    pub publisher: String,
    /// What a client with this mod says it has. A Space can pin either hash of a pack, so there is
    /// a claim for each. Only the one with [`AssetManifest::files_hash`] tells this pack from an
    /// older version or another publisher's with the same templates, so an Origin Adapter goes by
    /// that one.
    pub claims: Vec<AssetPackClaim>,
}

impl ModPackEntry {
    fn of(manifest: &AssetManifest) -> Self {
        let id = &manifest.asset_pack_id;
        let hashes = manifest
            .catalog_hash()
            .into_iter()
            .chain([manifest.files_hash()]);
        Self {
            pack_id: id.as_str().to_owned(),
            publisher: manifest.origin_galaxy_id.clone(),
            claims: hashes
                .map(|hash| AssetPackClaim::new(id.clone(), Some(hash)))
                .collect(),
        }
    }
}

/// What a mod holds. `packs` repeats what the signed `manifests` say, which alone are proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModReceipt {
    pub schema_version: u32,
    pub archive_sha256: String,
    pub packs: Vec<ModPackEntry>,
    pub manifests: Vec<SignedAssetManifest>,
}

/// A mod ready to be written: the archive and its receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModPack {
    pub archive: Vec<u8>,
    pub receipt: ModReceipt,
}

/// Joins published asset packs into one mod.
#[derive(Clone, Debug)]
pub struct ModPackBuilder {
    verifier: ManifestVerifier,
    now_unix: u64,
    /// The packs by id, with their files by mounted path.
    packs: BTreeMap<String, (SignedAssetManifest, BTreeMap<String, Vec<u8>>)>,
}

impl ModPackBuilder {
    /// Packs must be signed by a publisher that `verifier` trusts, and not have expired.
    pub fn new(verifier: ManifestVerifier, now_unix: u64) -> Self {
        Self {
            verifier,
            now_unix,
            packs: BTreeMap::new(),
        }
    }

    /// Adds a pack. `chunk` returns the archive that a client would download for a part of it.
    pub fn add_pack<E: From<ModPackError>>(
        &mut self,
        signed: SignedAssetManifest,
        mut chunk: impl FnMut(&BundleChunk) -> Result<Vec<u8>, E>,
    ) -> Result<&mut Self, E> {
        let manifest = &signed.manifest;
        self.verifier
            .verify_standalone(&signed, self.now_unix)
            .map_err(ModPackError::from)?;
        let pack_id = manifest.asset_pack_id.as_str().to_owned();
        if self.packs.contains_key(&pack_id) {
            return Err(ModPackError::DuplicatePack(pack_id).into());
        }
        let mut files = BTreeMap::new();
        for bundle in &manifest.bundles {
            let bytes = chunk(bundle)?;
            verify_tre_v5_against_manifest(&bytes, manifest, &bundle.id)
                .map_err(ModPackError::from)?;
            let archive = TreV5Reader::parse(&bytes, &manifest.namespace_prefix)
                .map_err(ModPackError::from)?;
            for entry in archive.entries() {
                let bytes = archive.read_entry(entry).map_err(ModPackError::from)?;
                files.insert(entry.path.clone(), bytes);
            }
        }
        self.packs.insert(pack_id, (signed, files));
        Ok(self)
    }

    /// Builds the mod. The same packs and table make the same bytes, in whatever order they come.
    ///
    /// `template_table` is the `misc/object_template_crc_string_table.iff` that the player's client
    /// uses without the mod. Packs without object templates do not need it.
    pub fn build(self, template_table: Option<&[u8]>) -> Result<ModPack, ModPackError> {
        let mut manifests = Vec::with_capacity(self.packs.len());
        let mut contents = BTreeMap::new();
        for (signed, files) in self.packs.into_values() {
            manifests.push(signed);
            contents.extend(files);
        }
        let expected = ExpectedFiles::of(&manifests)?;
        let mut archive = TreV5Builder::for_mod();
        for path in expected.files.keys() {
            let bytes = contents
                .remove(path)
                .ok_or_else(|| expected.missing(path))?;
            archive.add_file(path.clone(), bytes)?;
        }
        for (name, path) in &expected.aliases {
            archive.add_alias(name.clone(), path)?;
        }
        if !expected.templates.is_empty() {
            let table = template_table.ok_or(ModPackError::NeedsTemplateTable)?;
            let mut table = TemplateTable::parse(table)?;
            table.add(&expected.templates)?;
            archive.add_file(OBJECT_TEMPLATE_TABLE, table.encode())?;
        }
        let archive = archive.build()?;
        let receipt = ModReceipt {
            schema_version: MOD_RECEIPT_SCHEMA_VERSION,
            archive_sha256: sha256_hex(&archive),
            packs: expected.packs,
            manifests,
        };
        Ok(ModPack { archive, receipt })
    }
}

/// Checks that a mod's archive holds exactly the packs of its receipt, all signed by publishers
/// that `verifier` trusts, and returns those packs.
///
/// With `template_table`, the client's own list of object templates, it also checks that the mod's
/// list leaves out none of them.
pub fn verify_mod(
    archive: &[u8],
    receipt: &ModReceipt,
    template_table: Option<&[u8]>,
    verifier: &ManifestVerifier,
    now_unix: u64,
) -> Result<Vec<ModPackEntry>, ModPackError> {
    if receipt.schema_version != MOD_RECEIPT_SCHEMA_VERSION {
        return Err(ModPackError::UnsupportedReceipt(receipt.schema_version));
    }
    if receipt.manifests.is_empty() {
        return Err(ModPackError::NoPacks);
    }
    for signed in &receipt.manifests {
        verifier.verify_standalone(signed, now_unix)?;
    }
    let expected = ExpectedFiles::of(&receipt.manifests)?;
    let archive_sha256 = sha256_hex(archive);
    let archive = TreV5Reader::parse_mod(archive)?;

    for (path, (sha256, pack_id)) in &expected.files {
        let entry = archive.find(path).ok_or_else(|| expected.missing(path))?;
        if sha256_hex(&archive.read_entry(entry)?) != *sha256 {
            return Err(ModPackError::ChangedFile {
                path: path.clone(),
                pack_id: pack_id.clone(),
            });
        }
    }
    for (name, path) in &expected.aliases {
        let (sha256, pack_id) = &expected.files[path];
        let entry = archive
            .find(name)
            .ok_or_else(|| ModPackError::MissingFile {
                path: name.clone(),
                pack_id: pack_id.clone(),
            })?;
        if sha256_hex(&archive.read_entry(entry)?) != *sha256 {
            return Err(ModPackError::ChangedFile {
                path: name.clone(),
                pack_id: pack_id.clone(),
            });
        }
    }
    let known = |path: &str| {
        expected.files.contains_key(path)
            || expected.aliases.contains_key(path)
            || (path == OBJECT_TEMPLATE_TABLE && !expected.templates.is_empty())
    };
    if let Some(unknown) = archive.entries().iter().find(|entry| !known(&entry.path)) {
        return Err(ModPackError::UnknownFile(unknown.path.clone()));
    }
    if !expected.templates.is_empty() {
        if archive.find(OBJECT_TEMPLATE_TABLE).is_none() {
            return Err(ModPackError::WrongTemplateTable("is missing".into()));
        }
        let table = TemplateTable::parse(&archive.read_file(OBJECT_TEMPLATE_TABLE)?)?;
        table.check(&expected.templates)?;
        if let Some(stock) = template_table {
            table.check_keeps(&TemplateTable::parse(stock)?)?;
        }
    }
    // Last, because the checks before it can say what is wrong.
    if archive_sha256 != receipt.archive_sha256 {
        return Err(ModPackError::WrongArchive);
    }
    Ok(expected.packs)
}

/// What the archive of a mod with certain packs holds.
struct ExpectedFiles {
    packs: Vec<ModPackEntry>,
    /// Digest and pack of every file by mounted path.
    files: BTreeMap<String, (String, String)>,
    /// Mounted path by the other names of files.
    aliases: BTreeMap<String, String>,
    /// Mounted paths of the object templates.
    templates: Vec<String>,
}

impl ExpectedFiles {
    fn of(manifests: &[SignedAssetManifest]) -> Result<Self, ModPackError> {
        let mut expected = Self {
            packs: Vec::new(),
            files: BTreeMap::new(),
            aliases: BTreeMap::new(),
            templates: Vec::new(),
        };
        for SignedAssetManifest { manifest, .. } in manifests {
            let entry = ModPackEntry::of(manifest);
            if expected.packs.iter().any(|p| p.pack_id == entry.pack_id) {
                return Err(ModPackError::DuplicatePack(entry.pack_id));
            }
            let namespace = &manifest.namespace_prefix;
            for file in &manifest.files {
                let new = (file.sha256.clone(), entry.pack_id.clone());
                if let Some((sha256, first_pack)) = expected.files.insert(file.path.clone(), new) {
                    if sha256 != file.sha256 {
                        return Err(ModPackError::ConflictingFile {
                            path: file.path.clone(),
                            first_pack,
                            second_pack: entry.pack_id,
                        });
                    }
                }
                let canonical = file.path.strip_prefix(namespace).unwrap_or(&file.path);
                for name in lookup_names(namespace, canonical) {
                    expected.aliases.insert(name, file.path.clone());
                }
            }
            let templates = manifest.templates.iter();
            expected
                .templates
                .extend(templates.map(|template| template.mounted_path.clone()));
            expected.packs.push(entry);
        }
        if expected.packs.is_empty() {
            return Err(ModPackError::NoPacks);
        }
        expected.packs.sort_by(|a, b| a.pack_id.cmp(&b.pack_id));
        expected.templates.sort_unstable();
        expected.templates.dedup();
        Ok(expected)
    }

    fn missing(&self, path: &str) -> ModPackError {
        ModPackError::MissingFile {
            path: path.to_owned(),
            pack_id: self.files[path].1.clone(),
        }
    }
}

/// The client's list of object templates by checksum, as its `CrcStringTable` reads it.
struct TemplateTable {
    /// The client searches it by checksum, so it must stay sorted.
    entries: BTreeMap<u32, Vec<u8>>,
}

impl TemplateTable {
    fn parse(bytes: &[u8]) -> Result<Self, ModPackError> {
        Self::read(bytes).map_err(ModPackError::InvalidTemplateTable)
    }

    fn read(bytes: &[u8]) -> Result<Self, String> {
        let root = IffNode::parse(bytes)?;
        let version = match &root {
            IffNode::Form {
                form_type,
                children,
            } if form_type == b"CSTB" => children.first(),
            _ => None,
        };
        let Some(IffNode::Form {
            form_type,
            children,
        }) = version
        else {
            return Err("it is not a CSTB form".into());
        };
        if form_type != b"0000" {
            return Err("its version is unknown".into());
        }
        let tags = [b"DATA", b"CRCT", b"STRT", b"STNG"];
        let chunks = children.iter().zip(tags).filter_map(|(child, wanted)| {
            let IffNode::Chunk { tag, data } = child else {
                return None;
            };
            (tag == wanted).then_some(data.as_slice())
        });
        let chunks: Vec<&[u8]> = chunks.collect();
        let (&[count, checksums, offsets, strings], 4) = (&chunks[..], children.len()) else {
            return Err("its chunks are not DATA, CRCT, STRT and STNG in this order".into());
        };
        let number = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().expect("four bytes"));
        let length = match count.len() {
            4 => number(count) as usize * 4,
            _ => return Err("its count is not one number".into()),
        };
        if checksums.len() != length || offsets.len() != length {
            return Err("its chunks have different lengths".into());
        }
        let mut entries = BTreeMap::new();
        let mut last = None;
        for (checksum, offset) in checksums.chunks_exact(4).zip(offsets.chunks_exact(4)) {
            let (checksum, offset) = (number(checksum), number(offset) as usize);
            let name = strings.get(offset..).and_then(|text| {
                let end = text.iter().position(|&byte| byte == 0)?;
                Some(&text[..end])
            });
            let name = name.ok_or("a name is outside it")?;
            // The client finds a name by a binary search for its checksum.
            if last >= Some(checksum) {
                return Err("its checksums are not in increasing order".into());
            }
            if swg_crc32(name) != checksum {
                let name = String::from_utf8_lossy(name);
                return Err(format!("the checksum of `{name}` is another name's"));
            }
            last = Some(checksum);
            entries.insert(checksum, name.to_vec());
        }
        Ok(Self { entries })
    }

    /// Adds the packs' templates, in place of those of an earlier mod.
    fn add(&mut self, templates: &[String]) -> Result<(), ModPackError> {
        self.entries.retain(|_, name| !is_shared(name));
        for path in templates {
            let earlier = self
                .entries
                .insert(swg_crc32_normalized(path), path.clone().into_bytes());
            if let Some(taken_by) = earlier.filter(|name| name != path.as_bytes()) {
                return Err(ModPackError::TemplateCrcTaken {
                    path: path.clone(),
                    taken_by: String::from_utf8_lossy(&taken_by).into_owned(),
                });
            }
        }
        Ok(())
    }

    /// Checks that `templates` and no others of any publisher are listed.
    fn check(&self, templates: &[String]) -> Result<(), ModPackError> {
        for path in templates {
            let listed = self.entries.get(&swg_crc32_normalized(path));
            if listed.map(Vec::as_slice) != Some(path.as_bytes()) {
                return Err(ModPackError::WrongTemplateTable(format!("lacks `{path}`")));
            }
        }
        let shared = self.entries.values().filter(|name| is_shared(name));
        if shared.count() != templates.len() {
            let problem = "names templates of other asset packs";
            return Err(ModPackError::WrongTemplateTable(problem.into()));
        }
        Ok(())
    }

    fn check_keeps(&self, stock: &Self) -> Result<(), ModPackError> {
        let mut own = stock.entries.iter().filter(|(_, name)| !is_shared(name));
        match own.find(|(checksum, name)| self.entries.get(checksum) != Some(name)) {
            Some((_, name)) => Err(ModPackError::WrongTemplateTable(format!(
                "lacks the client's `{}`",
                String::from_utf8_lossy(name)
            ))),
            None => Ok(()),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut checksums = Vec::with_capacity(self.entries.len() * 4);
        let mut offsets = Vec::with_capacity(self.entries.len() * 4);
        let mut strings = Vec::new();
        for (checksum, name) in &self.entries {
            checksums.extend_from_slice(&checksum.to_le_bytes());
            offsets.extend_from_slice(&(strings.len() as u32).to_le_bytes());
            strings.extend_from_slice(name);
            strings.push(0);
        }
        let chunk = |tag: &[u8; 4], data: Vec<u8>| IffNode::Chunk { tag: *tag, data };
        let count = (self.entries.len() as u32).to_le_bytes().to_vec();
        IffNode::Form {
            form_type: *b"CSTB",
            children: vec![IffNode::Form {
                form_type: *b"0000",
                children: vec![
                    chunk(b"DATA", count),
                    chunk(b"CRCT", checksums),
                    chunk(b"STRT", offsets),
                    chunk(b"STNG", strings),
                ],
            }],
        }
        .encode()
    }
}

/// Whether a template's name is below the folder of all publishers.
fn is_shared(name: &[u8]) -> bool {
    name.starts_with(b"shared/")
}
