//! A directory of scripts, data and text that belongs together.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use sg_modules::{
    AssetPackId, Needs, RequirementId, SYS_DOUBLE_HOOKS_V1, SYS_FLIGHT_V1, SYS_GAMEPLAY_DISPLAY_V1,
    SYS_SCENE_V1,
};
use sg_runner::SymbolKind;

use crate::scan::{required_names, NotLiteral};
use crate::table;
use crate::value::Value;

pub const MAX_PACKAGE_FILES: usize = 512;
pub const MAX_PACKAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIRECTORY_DEPTH: usize = 16;

/// The file that describes a package.
const MANIFEST: &str = "module.toml";
/// Endings that `require` adds to a path that is no file by itself.
const SCRIPT_ENDINGS: [&str; 4] = ["", ".luau", ".lua", "/init.luau"];
/// The Capabilities that have functions for scripts.
const CAPABILITIES: [&str; 4] = [
    SYS_SCENE_V1,
    SYS_DOUBLE_HOOKS_V1,
    SYS_GAMEPLAY_DISPLAY_V1,
    SYS_FLIGHT_V1,
];
/// Beginnings of names of events and requirements that are not packages.
const RESERVED_IDS: [&str; 12] = [
    "visitor",
    "object",
    "flight",
    "galaxy",
    "space",
    "sys",
    "script",
    "sg",
    "community",
    "client",
    "server",
    "shared",
];

/// What an [`Attachment`] is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachTo {
    /// Runs once, for as long as the Shared Space does.
    Space,
    /// Runs once for each visitor, for as long as the visit lasts.
    Visitors,
}

/// A script that starts by itself.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    /// Path of the script within the package.
    pub script: String,
    pub to: AttachTo,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    id: String,
    #[serde(default)]
    main: Option<String>,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    uses_optional: Vec<String>,
    #[serde(default)]
    origin_bound: bool,
    #[serde(default)]
    asset_packs: Vec<String>,
    #[serde(default)]
    decides: BTreeSet<String>,
    #[serde(default)]
    catalog: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    attach: Vec<Attachment>,
}

/// Where a `require` leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Import {
    /// A file of the same package.
    File(String),
    /// The main file of another package.
    Package(String),
    /// The functions of a Capability.
    Capability(String),
}

#[derive(Debug)]
pub(crate) enum File {
    Script {
        bytecode: Vec<u8>,
        /// By the name that the script uses.
        imports: BTreeMap<String, Import>,
    },
    Data(Value),
}

/// Scripts, data tables and text that belong together: a Script Module, or the scripts of one Shared
/// Space.
///
/// Its files are checked and compiled as it loads, and never read again.
#[derive(Debug)]
pub struct Package {
    pub(crate) id: String,
    pub(crate) is_origin_bound: bool,
    pub(crate) main: Option<String>,
    pub(crate) decides: BTreeSet<String>,
    /// The symbols of Origin Galaxies that its scripts use, by the id of the galaxy.
    pub(crate) catalog: BTreeMap<String, BTreeSet<(SymbolKind, String)>>,
    pub(crate) attachments: Vec<Attachment>,
    pub(crate) files: BTreeMap<String, File>,
    needs: Needs,
}

/// Why a package cannot be loaded.
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("cannot read {path}: {source}")]
    Unreadable {
        path: String,
        source: std::io::Error,
    },
    #[error("the package has no `{MANIFEST}`")]
    NoManifest,
    #[error(
        "the package has more than {MAX_PACKAGE_FILES} files, {MAX_PACKAGE_BYTES} bytes or \
         {MAX_DIRECTORY_DEPTH} levels of directories"
    )]
    TooLarge,
    #[error("`{file}`: {message}")]
    BadFile { file: String, message: String },
}

fn bad(file: &str, message: impl Into<String>) -> PackageError {
    PackageError::BadFile {
        file: file.to_owned(),
        message: message.into(),
    }
}

impl Package {
    /// Reads a package from a directory. Hidden files are left out, and links are refused.
    pub fn load(directory: &Path) -> Result<Self, PackageError> {
        let mut files = BTreeMap::new();
        let mut bytes = 0;
        read_directory(directory, "", 0, &mut files, &mut bytes)?;
        Self::from_files(files)
    }

    /// Makes a package of files by path, as in `lib/dice.luau`.
    pub fn from_files(files: BTreeMap<String, String>) -> Result<Self, PackageError> {
        let size: usize = files.values().map(String::len).sum();
        if files.len() > MAX_PACKAGE_FILES || size > MAX_PACKAGE_BYTES {
            return Err(PackageError::TooLarge);
        }
        let manifest = files.get(MANIFEST).ok_or(PackageError::NoManifest)?;
        let manifest: Manifest =
            toml::from_str(manifest).map_err(|error| bad(MANIFEST, error.to_string()))?;
        if !is_package_id(&manifest.id) {
            let id = &manifest.id;
            return Err(bad(
                MANIFEST,
                format!(
                    "`{id}` cannot be the id: a Script Module is named \
                     `<owner>.server.script.<name>.v<N>`, and the scripts of a space with letters, \
                     digits and `_`, all in lowercase"
                ),
            ));
        }

        let parse = |id: &String| {
            RequirementId::parse(id).map_err(|error| bad(MANIFEST, error.to_string()))
        };
        let mut needs = Needs {
            requires: manifest
                .requires
                .iter()
                .map(parse)
                .collect::<Result<_, _>>()?,
            optional: (manifest.uses_optional.iter().map(parse)).collect::<Result<_, _>>()?,
            ..Needs::default()
        };
        if let Some(id) = needs.requires.intersection(&needs.optional).next() {
            let message = format!("`{id}` cannot be both in `requires` and in `uses_optional`");
            return Err(bad(MANIFEST, message));
        }
        let packs = manifest.asset_packs.iter().map(|id| AssetPackId::parse(id));
        needs.asset_packs = packs
            .collect::<Result<_, _>>()
            .map_err(|error| bad(MANIFEST, error.to_string()))?;

        let mut compiled = BTreeMap::new();
        let mut tables = table::Room::default();
        for (path, source) in files.iter().filter(|(path, _)| *path != MANIFEST) {
            compiled.insert(
                path.clone(),
                read_file(path, source, &files, &mut needs, &mut tables)?,
            );
        }
        let scripts = manifest.attach.iter().map(|attachment| &attachment.script);
        for script in scripts.chain(&manifest.main) {
            if !matches!(compiled.get(script), Some(File::Script { .. })) {
                return Err(bad(MANIFEST, format!("there is no script `{script}`")));
            }
        }
        let own = RequirementId::from(manifest.id.as_str());
        if needs.requires.contains(&own) || needs.optional.contains(&own) {
            return Err(bad(MANIFEST, format!("`{own}` requires itself")));
        }
        if manifest.origin_bound && own.publisher().is_none() {
            let message =
                "only a module of a galaxy, `<galaxy>.server.script.<name>.v<N>`, can be \
                           bound to its server";
            return Err(bad(MANIFEST, message));
        }
        let mut catalog = BTreeMap::new();
        for (origin, symbols) in manifest.catalog {
            let symbols = symbols.iter().map(|symbol| {
                let parts = symbol.split_once('.');
                let known = parts
                    .and_then(|(kind, name)| Some((SymbolKind::from_name(kind)?, name.to_owned())));
                known.ok_or_else(|| {
                    let message = format!("`{symbol}` is no symbol, as `buffs.<name>` is one");
                    bad(MANIFEST, message)
                })
            });
            catalog.insert(origin, symbols.collect::<Result<_, _>>()?);
        }
        Ok(Self {
            id: manifest.id,
            is_origin_bound: manifest.origin_bound,
            main: manifest.main,
            decides: manifest.decides,
            catalog,
            attachments: manifest.attach,
            files: compiled,
            needs,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The questions that it wants to decide.
    pub fn decides(&self) -> &BTreeSet<String> {
        &self.decides
    }

    /// Whether it is the Shared Space's own, and not a Script Module that others can use as well.
    pub(crate) fn is_of_space(&self) -> bool {
        self.id.starts_with("space.") || !self.id.contains('.')
    }

    /// Whether it runs on the server of the galaxy that publishes it as much as here, so that only
    /// this galaxy's visitors can have it. Any other package runs for every visitor whose galaxy
    /// covers its [needs](Self::needs).
    pub fn is_origin_bound(&self) -> bool {
        self.is_origin_bound
    }

    /// The Capabilities, Script Modules and asset packs that the package uses: those that its scripts
    /// `require`, and those that `module.toml` lists. What is in `uses_optional` there is optional,
    /// even if a script requires it.
    pub fn needs(&self) -> &Needs {
        &self.needs
    }

    /// The path of a script that is named with or without its ending.
    pub(crate) fn find_script(&self, name: &str) -> Option<String> {
        let name = name.strip_prefix("./").unwrap_or(name);
        let candidates = SCRIPT_ENDINGS.iter();
        candidates
            .map(|ending| format!("{name}{ending}"))
            .find(|path| matches!(self.files.get(path), Some(File::Script { .. })))
    }

    /// The other packages whose code this one loads.
    pub(crate) fn imported_packages(&self) -> BTreeSet<&str> {
        let imports = self.files.values().flat_map(|file| match file {
            File::Script { imports, .. } => imports.values().collect(),
            File::Data(_) => Vec::new(),
        });
        imports
            .filter_map(|import| match import {
                Import::Package(id) => Some(id.as_str()),
                _ => None,
            })
            .collect()
    }
}

fn is_package_id(id: &str) -> bool {
    if RequirementId::parse(id).is_ok_and(|id| !id.is_capability()) {
        return true;
    }
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    (1..=64).contains(&id.len()) && id.bytes().all(plain) && !RESERVED_IDS.contains(&id)
}

fn read_directory(
    directory: &Path,
    prefix: &str,
    depth: usize,
    files: &mut BTreeMap<String, String>,
    bytes: &mut usize,
) -> Result<(), PackageError> {
    let unreadable = |path: &Path| {
        let path = path.display().to_string();
        move |source| PackageError::Unreadable { path, source }
    };
    if depth > MAX_DIRECTORY_DEPTH {
        return Err(PackageError::TooLarge);
    }
    for entry in std::fs::read_dir(directory).map_err(unreadable(directory))? {
        let entry = entry.map_err(unreadable(directory))?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(bad(&path.display().to_string(), "the name is not UTF-8"));
        };
        if name.starts_with('.') {
            continue;
        }
        let relative = format!("{prefix}{name}");
        let metadata = entry.metadata().map_err(unreadable(&path))?;
        if metadata.is_dir() {
            read_directory(&path, &format!("{relative}/"), depth + 1, files, bytes)?;
        } else if metadata.is_file() {
            *bytes += usize::try_from(metadata.len()).unwrap_or(usize::MAX / 2);
            if *bytes > MAX_PACKAGE_BYTES || files.len() >= MAX_PACKAGE_FILES {
                return Err(PackageError::TooLarge);
            }
            let text = std::fs::read_to_string(&path).map_err(unreadable(&path))?;
            files.insert(relative, text);
        } else {
            return Err(bad(&relative, "a package holds only files and directories"));
        }
    }
    Ok(())
}

fn read_file(
    path: &str,
    source: &str,
    files: &BTreeMap<String, String>,
    needs: &mut Needs,
    tables: &mut table::Room,
) -> Result<File, PackageError> {
    let ending = path.rsplit_once('.').map_or("", |(_, ending)| ending);
    let data = match ending {
        "luau" | "lua" => {
            let names = required_names(source).map_err(|NotLiteral { line }| {
                let message = format!("line {line}: `require` takes a name in quotes");
                bad(path, message)
            })?;
            let mut imports = BTreeMap::new();
            for name in names {
                let import = find_import(path, &name, files).map_err(|m| bad(path, m))?;
                if let Import::Package(id) | Import::Capability(id) = &import {
                    let id = RequirementId::from(id.as_str());
                    if !needs.optional.contains(&id) {
                        needs.requires.insert(id);
                    }
                }
                imports.insert(name, import);
            }
            let bytecode = mlua::chunk::Compiler::new()
                .set_optimization_level(1)
                .set_debug_level(1)
                .compile(source)
                .map_err(|error| bad(path, error.to_string()))?;
            return Ok(File::Script { bytecode, imports });
        }
        "json" => serde_json::from_str::<serde_json::Value>(source)
            .map(Into::into)
            .map_err(|error| error.to_string()),
        "toml" => toml::from_str::<toml::Value>(source)
            .map(Into::into)
            .map_err(|error| error.to_string()),
        "tab" => table::parse(source, tables),
        _ => Ok(Value::from(source)),
    };
    data.map(File::Data).map_err(|message| bad(path, message))
}

fn find_import(from: &str, name: &str, files: &BTreeMap<String, String>) -> Result<Import, String> {
    if name.starts_with("./") || name.starts_with("../") {
        let mut parts: Vec<&str> = from.split('/').collect();
        parts.pop();
        for part in name.split('/') {
            match part {
                "." | "" => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Err(format!("`{name}` is outside of the package"));
                    }
                }
                part => parts.push(part),
            }
        }
        let path = parts.join("/");
        let candidates = SCRIPT_ENDINGS
            .iter()
            .map(|ending| format!("{path}{ending}"));
        return candidates
            .into_iter()
            .find(|path| path != MANIFEST && files.contains_key(path))
            .map(Import::File)
            .ok_or_else(|| format!("there is no file `{name}`"));
    }
    match RequirementId::parse(name) {
        Ok(id) if !id.is_capability() => Ok(Import::Package(name.to_owned())),
        Ok(_) if CAPABILITIES.contains(&name) => Ok(Import::Capability(name.to_owned())),
        Ok(_) => Err(format!("`{name}` has no functions for scripts")),
        Err(_) => Err(format!(
            "`{name}` is neither a path that starts with `./` or `../`, nor a Script Module or \
             Capability"
        )),
    }
}
