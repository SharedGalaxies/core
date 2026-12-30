//! What an Origin Runner says that its engine has loaded.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::ops::Deref;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The version of [`Catalog`] that this build reads.
pub const CATALOG_SCHEMA_VERSION: u32 = 1;

/// The registries of a [`Catalog`] whose entries scripts and messages refer to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Buffs,
    Commands,
    Skills,
    States,
    Templates,
    Strings,
    Tables,
}

impl SymbolKind {
    pub const ALL: [Self; 7] = [
        Self::Buffs,
        Self::Commands,
        Self::Skills,
        Self::States,
        Self::Templates,
        Self::Strings,
        Self::Tables,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Buffs => "buffs",
            Self::Commands => "commands",
            Self::Skills => "skills",
            Self::States => "states",
            Self::Templates => "templates",
            Self::Strings => "strings",
            Self::Tables => "tables",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// A symbol of an Origin Galaxy, as messages name it. The `crc` is what its engine and clients know a
/// buff, command or template by, and 0 for anything else.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolRef {
    pub origin: String,
    pub kind: SymbolKind,
    pub name: String,
    #[serde(default)]
    pub crc: u32,
}

impl fmt::Display for SymbolRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.origin, self.kind.name(), self.name)
    }
}

/// What a buff does while it lasts, as its engine calls it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuffEffect {
    pub name: String,
    pub value: f64,
}

/// What the [`BuffEffect`]s of a name change, as in the attribute or skill modifier `subtype`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BuffEffectKind {
    /// As its engine calls it, such as `attrib` or `skill`.
    pub kind: String,
    pub subtype: String,
    pub native: BTreeMap<String, Value>,
}

/// A buff. What an engine does not keep with its buffs is `None`: Core3 knows only their CRCs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Buff {
    pub crc: u32,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub icon: Option<String>,
    /// Seconds, or -1 until something ends it.
    pub duration: Option<f64>,
    pub debuff: Option<bool>,
    pub effects: Vec<BuffEffect>,
    /// All other columns that the engine has for it.
    pub native: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Command {
    pub crc: u32,
    pub display_name: Option<String>,
    pub cooldown: Option<f64>,
    pub native: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Skill {
    pub parent: Option<String>,
    pub commands: Vec<String>,
    pub skill_mods: BTreeMap<String, f64>,
    pub native: BTreeMap<String, Value>,
}

/// A state of a creature, and which bit of its states it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    pub bit: u32,
}

/// A file that clients load by its path: an object template, a client effect or a particle.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Template {
    pub crc: u32,
}

/// The shape of a datatable. Its rows are the engine's to look up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: usize,
}

/// Everything that an Origin Runner exports. Symbols are under the names their engine has for them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    /// The id of the Origin Galaxy.
    pub origin_id: String,
    pub schema_version: u32,
    #[serde(default)]
    pub capabilities: BTreeSet<String>,
    #[serde(default)]
    pub buffs: BTreeMap<String, Buff>,
    #[serde(default)]
    pub commands: BTreeMap<String, Command>,
    #[serde(default)]
    pub skills: BTreeMap<String, Skill>,
    #[serde(default)]
    pub states: BTreeMap<String, State>,
    /// By path.
    #[serde(default)]
    pub templates: BTreeMap<String, Template>,
    /// By table and key, as in `ui_buff:ember_ward`.
    #[serde(default)]
    pub strings: BTreeMap<String, String>,
    #[serde(default)]
    pub tables: BTreeMap<String, Table>,
    /// The number that the engine has for each attribute, such as `health`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, u32>,
    /// The number that the engine has for each posture.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub postures: BTreeMap<String, u32>,
    /// By the name of a [`BuffEffect`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub buff_effects: BTreeMap<String, BuffEffectKind>,
}

/// An entry of a [`Catalog`], of whichever kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry<'a> {
    Buff(&'a Buff),
    Command(&'a Command),
    Skill(&'a Skill),
    State(&'a State),
    Template(&'a Template),
    String(&'a str),
    Table(&'a Table),
}

impl Entry<'_> {
    pub fn crc(&self) -> u32 {
        match self {
            Self::Buff(buff) => buff.crc,
            Self::Command(command) => command.crc,
            Self::Template(template) => template.crc,
            _ => 0,
        }
    }
}

/// Why a Catalog cannot be used, or something in it cannot be found.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    #[error("the Catalog is malformed: {0}")]
    Malformed(String),
    #[error("the Catalog says that its digest is `{said}`, and it is `{found}`")]
    Digest { said: String, found: String },
    #[error(
        "the Catalog has schema version {0}, and this Shared Core reads {CATALOG_SCHEMA_VERSION}"
    )]
    Schema(u32),
    #[error("`{symbol}` is not in the Catalog of `{origin}` ({digest})")]
    Unknown {
        symbol: String,
        origin: String,
        digest: String,
    },
    #[error("`{symbol}` has the CRC {said:#010x}, and {found:#010x} in the pinned Catalog")]
    Crc {
        symbol: String,
        said: u32,
        found: u32,
    },
    #[error("`{symbol}` is used where one of the {} belongs", .expected.name())]
    Kind {
        symbol: String,
        expected: SymbolKind,
    },
}

/// A [`Catalog`] that never changes, known by the digest of its bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogSnapshot {
    catalog: Catalog,
    digest: String,
    body: Vec<u8>,
    buffs_by_crc: HashMap<u32, String>,
}

impl Deref for CatalogSnapshot {
    type Target = Catalog;

    fn deref(&self) -> &Catalog {
        &self.catalog
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    catalog_digest: String,
}

fn digest_of(body: &[u8]) -> String {
    let hash = Sha256::digest(body);
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

impl CatalogSnapshot {
    /// Seals a Catalog that was built here.
    pub fn new(catalog: Catalog) -> Result<Self, CatalogError> {
        let body = serde_json::to_vec(&catalog);
        Self::from_body(body.map_err(|error| CatalogError::Malformed(error.to_string()))?)
    }

    /// Reads what an engine wrote with `--dump-catalog`: a line with the `catalog_digest`, and a line
    /// with the [`Catalog`] as JSON. The digest is that of the bytes of the second line without its
    /// line break (`\n` or `\r\n`), so that an engine hashes what it writes and there is no canonical form
    /// to agree on. Any other white space counts.
    pub fn from_dump(dump: &[u8]) -> Result<Self, CatalogError> {
        let malformed = |message: &str| CatalogError::Malformed(message.to_owned());
        let split = dump.iter().position(|byte| *byte == b'\n');
        let split = split.ok_or_else(|| malformed("it has one line"))?;
        let (header, rest) = (&dump[..split], &dump[split + 1..]);
        let end = rest.iter().position(|byte| *byte == b'\n');
        let (body, after) = rest.split_at(end.unwrap_or(rest.len()));
        if !after.trim_ascii().is_empty() {
            return Err(malformed("it has more than two lines"));
        }
        let body = match end {
            Some(_) => body.strip_suffix(b"\r").unwrap_or(body),
            None => body,
        };
        let header: Header = serde_json::from_slice(header)
            .map_err(|error| CatalogError::Malformed(error.to_string()))?;
        let found = digest_of(body);
        if header.catalog_digest != found {
            let said = header.catalog_digest;
            return Err(CatalogError::Digest { said, found });
        }
        Self::from_body(body.to_vec())
    }

    /// The counterpart of [`Self::from_dump`].
    pub fn to_dump(&self) -> Vec<u8> {
        let header = serde_json::json!({ "catalog_digest": self.digest });
        let mut dump = header.to_string().into_bytes();
        dump.push(b'\n');
        dump.extend(&self.body);
        dump.push(b'\n');
        dump
    }

    fn from_body(body: Vec<u8>) -> Result<Self, CatalogError> {
        let malformed = |error: serde_json::Error| CatalogError::Malformed(error.to_string());
        #[derive(Deserialize)]
        struct Version {
            schema_version: u32,
        }
        // Another version may differ in anything else.
        let Version { schema_version } = serde_json::from_slice(&body).map_err(malformed)?;
        if schema_version != CATALOG_SCHEMA_VERSION {
            return Err(CatalogError::Schema(schema_version));
        }
        let catalog: Catalog = serde_json::from_slice(&body).map_err(malformed)?;
        let mut buffs_by_crc = HashMap::new();
        for (name, buff) in &catalog.buffs {
            if let Some(other) = buffs_by_crc.insert(buff.crc, name.clone()) {
                return Err(CatalogError::Malformed(format!(
                    "the buffs `{other}` and `{name}` have the same CRC"
                )));
            }
        }
        Ok(Self {
            digest: digest_of(&body),
            catalog,
            body,
            buffs_by_crc,
        })
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn get(&self, kind: SymbolKind, name: &str) -> Option<Entry<'_>> {
        Some(match kind {
            SymbolKind::Buffs => Entry::Buff(self.buffs.get(name)?),
            SymbolKind::Commands => Entry::Command(self.commands.get(name)?),
            SymbolKind::Skills => Entry::Skill(self.skills.get(name)?),
            SymbolKind::States => Entry::State(self.states.get(name)?),
            SymbolKind::Templates => Entry::Template(self.templates.get(name)?),
            SymbolKind::Strings => Entry::String(self.strings.get(name)?),
            SymbolKind::Tables => Entry::Table(self.tables.get(name)?),
        })
    }

    /// The symbol with this name.
    pub fn symbol(&self, kind: SymbolKind, name: &str) -> Result<SymbolRef, CatalogError> {
        let entry = self.get(kind, name);
        let entry = entry.ok_or_else(|| self.unknown(kind, name))?;
        Ok(SymbolRef {
            origin: self.origin_id.clone(),
            kind,
            name: name.to_owned(),
            crc: entry.crc(),
        })
    }

    /// Checks a symbol that somebody else names, down to its CRC.
    pub fn check(&self, symbol: &SymbolRef) -> Result<(), CatalogError> {
        if symbol.origin != self.origin_id {
            return Err(CatalogError::Unknown {
                symbol: symbol.to_string(),
                origin: self.origin_id.clone(),
                digest: self.digest.clone(),
            });
        }
        let known = self.symbol(symbol.kind, &symbol.name)?;
        if known.crc != symbol.crc {
            return Err(CatalogError::Crc {
                symbol: symbol.to_string(),
                said: symbol.crc,
                found: known.crc,
            });
        }
        Ok(())
    }

    /// Checks a symbol that somebody else names where one of a certain kind belongs.
    pub fn check_as(&self, expected: SymbolKind, symbol: &SymbolRef) -> Result<(), CatalogError> {
        if symbol.kind != expected {
            return Err(CatalogError::Kind {
                symbol: symbol.to_string(),
                expected,
            });
        }
        self.check(symbol)
    }

    fn unknown(&self, kind: SymbolKind, name: &str) -> CatalogError {
        CatalogError::Unknown {
            symbol: format!("{}.{name}", kind.name()),
            origin: self.origin_id.clone(),
            digest: self.digest.clone(),
        }
    }

    /// The buff that clients of this galaxy know by a CRC.
    pub fn buff_with_crc(&self, crc: u32) -> Option<(&str, &Buff)> {
        let name = self.buffs_by_crc.get(&crc)?;
        Some((name, self.buffs.get(name)?))
    }
}
