//! How everything that a Shared Space can require is named: `<owner>.<where>.<kind>.<name>.v<N>`
//! (ADR-0013).

use std::fmt;

const MAX_NAME_BYTES: usize = 128;
/// What the names of others begin with, or could be taken for a [`Where`].
const RESERVED_GALAXIES: [&str; 6] = ["sg", "space", "community", "client", "server", "shared"];

/// Who publishes something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Owner<'a> {
    /// `sg`: Shared Galaxies itself.
    Platform,
    /// `space`: one Shared Space, for itself.
    Space,
    /// `community.<author>`
    Community(&'a str),
    /// The ID of an Origin Galaxy.
    Galaxy(&'a str),
}

impl fmt::Display for Owner<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Platform => f.write_str("sg"),
            Self::Space => f.write_str("space"),
            Self::Community(author) => write!(f, "community.{author}"),
            Self::Galaxy(galaxy) => f.write_str(galaxy),
        }
    }
}

/// Who has to have something for a visitor to use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Where {
    /// Works in the game client. The galaxy still has to let its players use it.
    Client,
    /// Runs on the Shared Core or the server of the Origin Galaxy. The client has no part in it.
    Server,
    /// Takes both the server and the client.
    Shared,
}

impl Where {
    fn parse(label: &str) -> Option<Self> {
        match label {
            "client" => Some(Self::Client),
            "server" => Some(Self::Server),
            "shared" => Some(Self::Shared),
            _ => None,
        }
    }
}

/// The parts of a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Name<'a> {
    pub owner: Owner<'a>,
    pub place: Where,
    /// Such as `capability`, `script` or `assets`.
    pub kind: &'a str,
    /// One or more labels, separated by dots.
    pub name: &'a str,
    pub version: u32,
}

impl<'a> Name<'a> {
    /// Takes a name apart, or returns nothing if it is no valid one. Which kinds there are is not
    /// checked.
    pub fn parse(id: &'a str) -> Option<Self> {
        if id.len() > MAX_NAME_BYTES {
            return None;
        }
        let (first, rest) = id.split_once('.')?;
        let (owner, rest) = match first {
            "sg" => (Owner::Platform, rest),
            "space" => (Owner::Space, rest),
            "community" => {
                let (author, rest) = rest.split_once('.')?;
                let is_author = is_label(author, true) && Where::parse(author).is_none();
                (is_author.then_some(Owner::Community(author))?, rest)
            }
            galaxy => (is_galaxy_id(galaxy).then_some(Owner::Galaxy(galaxy))?, rest),
        };
        let (place, rest) = rest.split_once('.')?;
        let (kind, rest) = rest.split_once('.')?;
        let (name, version) = rest.rsplit_once('.')?;
        let is_valid = is_label(kind, false) && name.split('.').all(|label| is_label(label, false));
        is_valid.then_some(Self {
            owner,
            place: Where::parse(place)?,
            kind,
            name,
            version: parse_version(version)?,
        })
    }
}

/// Whether an Origin Galaxy can have this ID and publish something under it.
pub fn is_galaxy_id(id: &str) -> bool {
    is_label(id, true) && !RESERVED_GALAXIES.contains(&id)
}

fn is_label(label: &str, hyphens: bool) -> bool {
    let is_plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    !label.is_empty() && label.bytes().all(|b| is_plain(b) || (hyphens && b == b'-'))
}

/// `v1` and up, without leading zeros.
fn parse_version(version: &str) -> Option<u32> {
    let number = version.strip_prefix('v')?;
    let starts_well = number.starts_with(|c| matches!(c, '1'..='9'));
    starts_well.then(|| number.parse().ok())?
}

/// What a Capability or Script Module from before ADR-0013 is called now. The result may be invalid
/// if `old` was. A name of today has no other, even if a galaxy called `core` or `script` owns it.
pub(crate) fn current_requirement(old: &str) -> Option<String> {
    if Name::parse(old).is_some() {
        return None;
    }
    let (kind, name) = old.split_once('.')?;
    match kind {
        "cap" | "core" | "sys" => {
            let (place, name) = match name.rsplit_once('.')? {
                ("assets.stream", version) => ("client", format!("assets_stream.{version}")),
                ("events" | "double_hooks", _) => ("server", name.to_owned()),
                _ => ("shared", name.to_owned()),
            };
            Some(format!("sg.{place}.capability.{name}"))
        }
        "script" => {
            if let Some(rest) = name.strip_prefix("galaxy.") {
                let (galaxy, name) = rest.split_once('.')?;
                return Some(format!("{galaxy}.server.script.{name}"));
            }
            if let Some(rest) = name.strip_prefix("community.") {
                let (author, name) = rest.split_once('.')?;
                return Some(match author {
                    "sg" => format!("sg.server.script.{name}"),
                    _ => format!("community.{author}.server.script.{name}"),
                });
            }
            Some(match name.strip_prefix("cantina_kit.") {
                Some(version) => format!("sg.server.script.kit.{version}"),
                None => format!("sg.server.script.{name}"),
            })
        }
        _ => None,
    }
}

/// What an asset pack from before ADR-0013 is called now, likewise.
pub(crate) fn current_asset_pack(old: &str) -> Option<String> {
    if Name::parse(old).is_some() {
        return None;
    }
    let name = old
        .strip_prefix("assets.")
        .or_else(|| old.strip_prefix("content."))?;
    let (labels, version) = name.rsplit_once('.')?;
    if let Some(world) = labels.strip_prefix("world_") {
        return Some(format!("sg.shared.assets.world.{world}.{version}"));
    }
    // The first of several labels is the galaxy that publishes the pack.
    Some(match labels.split_once('.') {
        Some((galaxy, name)) => format!("{galaxy}.shared.assets.{name}.{version}"),
        None => format!("sg.shared.assets.{name}"),
    })
}
