//! Where a pack's file is found when the game client puts the name together itself.
//!
//! Most references between files hold a whole path, which a pack states as
//! `shared/<publisher>/...`. In a few places the client builds the path from a part of it, and asks
//! for a name outside the namespace. Two rules lead such a name back to the pack. Both apply only
//! to names that no installed file has, and neither can match the name of a stock file:
//!
//! - **A folder in front.** The client puts `appearance/`, `shader/` or `string/<language>/` before
//!   a name it read. `appearance/shared/<publisher>/appearance/x.msh` means
//!   `shared/<publisher>/appearance/x.msh`.
//! - **Only the file's base name.** The client keeps `x` of `terrain/x.trn` and looks for
//!   `snapshot/x.ws`, which could be another terrain's. A pack's base names are therefore written
//!   as `sg+<publisher>+x`, and `snapshot/sg+<publisher>+x.ws` means
//!   `shared/<publisher>/snapshot/x.ws`.
//!
//! A client that streams applies the rules as it looks a file up. A mod, for clients that cannot,
//! holds the same file under these names too, as [`lookup_names`] lists them.

use crate::path::{namespace_prefix_for, parse_namespace_prefix};

/// Starts a base name that says whose file it is. No publisher id or asset path contains a `+`.
const SCOPED_NAME_MARK: &str = "sg+";

/// Folders that the client puts before the names of appearances, shaders and the like.
pub(crate) const PREPENDED_FOLDERS: [&str; 5] =
    ["appearance/", "shader/", "texture/", "terrain/", "effect/"];

/// Folders of files that the client finds by the base name of a terrain, and their extensions.
pub(crate) const TERRAIN_COMPANIONS: [(&str, &str); 3] = [
    ("snapshot/", "ws"),
    ("terrain/environment/", "iff"),
    ("datatables/environment/", "iff"),
];

/// Extensions of the appearances that a terrain's plants can have.
pub(crate) const FLORA_EXTENSIONS: [&str; 3] = ["sat", "prt", "apt"];

/// A file's base name as the client must know it, so that it finds only this publisher's files:
/// `sg+<publisher>+<base_name>`.
pub(crate) fn scoped_base_name(publisher: &str, base_name: &str) -> String {
    format!("{SCOPED_NAME_MARK}{publisher}+{base_name}")
}

/// The path to load a pack's terrain by, given its path in the pack or as mounted.
///
/// Returns `None` for a file that is not a terrain. The client derives the terrain's world
/// snapshot and environment from this name, and finds the pack's instead of a stock terrain's.
pub fn terrain_scene_path(publisher: &str, path: &str) -> Option<String> {
    let namespace = namespace_prefix_for(publisher).ok()?;
    let canonical = path.strip_prefix(&namespace).unwrap_or(path);
    if canonical.starts_with("shared/") || !canonical.starts_with("terrain/") {
        return None;
    }
    let (folder, file) = canonical.rsplit_once('/')?;
    if file.starts_with(SCOPED_NAME_MARK) || !file.ends_with(".trn") {
        return None;
    }
    let file = scoped_base_name(publisher, file);
    Some(format!("{namespace}{folder}/{file}"))
}

/// The pack file that a name outside the namespaces means, if one of the two rules applies.
///
/// `name` is lowercase with forward slashes, as the client looks files up. The result need not
/// exist.
pub fn resolve_lookup(name: &str) -> Option<String> {
    let namespaced = match name.find("/shared/") {
        Some(at) if !name.starts_with("shared/") => &name[at + 1..],
        _ => name,
    };
    let (folder, file) = namespaced.rsplit_once('/')?;
    let resolved = match file.strip_prefix(SCOPED_NAME_MARK) {
        Some(scoped) => {
            let (publisher, file) = scoped.split_once('+')?;
            let namespace = namespace_prefix_for(publisher).ok()?;
            let folder = format!("{folder}/");
            let folder = folder.strip_prefix(&namespace).unwrap_or(&folder);
            if folder.starts_with("shared/") {
                return None;
            }
            format!("{namespace}{folder}{file}")
        }
        None => namespaced.to_owned(),
    };
    let mut parts = resolved.splitn(3, '/');
    let publisher = (parts.next() == Some("shared")).then(|| parts.next())??;
    let namespace = format!("shared/{publisher}/");
    parse_namespace_prefix(&namespace).ok()?;
    let has_file = parts.next().is_some_and(|rest| !rest.is_empty());
    (has_file && resolved != name).then_some(resolved)
}

/// The other names under which the client may ask for the file mounted at
/// `namespace_prefix` + `canonical_path`. [`resolve_lookup`] leads each back to that file.
pub fn lookup_names(namespace_prefix: &str, canonical_path: &str) -> Vec<String> {
    let Ok(publisher) = parse_namespace_prefix(namespace_prefix) else {
        return Vec::new();
    };
    let mounted = format!("{namespace_prefix}{canonical_path}");
    let mut names = Vec::new();
    if let Some(folder) = PREPENDED_FOLDERS
        .iter()
        .find(|folder| canonical_path.starts_with(**folder))
    {
        names.push(format!("{folder}{mounted}"));
    }
    if let Some((language, _)) = canonical_path
        .strip_prefix("string/")
        .and_then(|rest| rest.split_once('/'))
    {
        names.push(format!("string/{language}/{mounted}"));
    }
    let Some((folder, file)) = canonical_path.rsplit_once('/') else {
        return names;
    };
    let folder = format!("{folder}/");
    let extension = file.rsplit_once('.').map_or("", |(_, extension)| extension);
    if TERRAIN_COMPANIONS.contains(&(folder.as_str(), extension))
        || (folder == "appearance/" && FLORA_EXTENSIONS.contains(&extension))
    {
        names.push(format!("{folder}{}", scoped_base_name(publisher, file)));
    }
    names.extend(terrain_scene_path(publisher, canonical_path));
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lookup_name_leads_back_to_its_file_and_none_is_a_stock_name() {
        let files = [
            "appearance/mesh/pillar.msh",
            "appearance/shrub.apt",
            "shader/moss.sht",
            "texture/moss.dds",
            "effect/glow.eft",
            "terrain/glade.trn",
            "snapshot/glade.ws",
            "terrain/environment/glade.iff",
            "datatables/environment/glade.iff",
            "string/en/quest/glade.stf",
            "sound/birds.snd",
        ];
        for file in files {
            for name in lookup_names("shared/some_creator/", file) {
                assert_eq!(
                    resolve_lookup(&name),
                    Some(format!("shared/some_creator/{file}")),
                    "{name}"
                );
                assert!(
                    name.contains("shared/some_creator/") || name.contains("sg+some_creator+"),
                    "{name} could be a stock file"
                );
            }
        }
        assert!(lookup_names("shared/some_creator/", "sound/birds.snd").is_empty());
    }

    #[test]
    fn ordinary_names_are_left_alone() {
        for name in [
            "appearance/mesh/pillar.msh",
            "shared/some_creator/appearance/x.msh",
            "snapshot/tatooine.ws",
            "snapshot/sg+x.ws",
            "snapshot/sg+Bad!+x.ws",
            "shared/one/snapshot/sg+two+x.ws",
            "appearance/shared/",
            "appearance/shared/one",
            "appearance/shared/one/",
            "x.msh",
        ] {
            assert_eq!(resolve_lookup(name), None, "{name}");
        }
    }

    #[test]
    fn a_terrain_is_loaded_by_a_name_of_its_publisher() {
        let expected = Some("shared/lowlight/terrain/sg+lowlight+tatooine.trn".to_owned());
        assert_eq!(
            terrain_scene_path("lowlight", "terrain/tatooine.trn"),
            expected
        );
        assert_eq!(
            terrain_scene_path("lowlight", "shared/lowlight/terrain/tatooine.trn"),
            expected
        );
        for other in [
            "shared/other/terrain/tatooine.trn",
            "terrain/environment/tatooine.iff",
            "shared/lowlight/terrain/sg+lowlight+tatooine.trn",
        ] {
            assert_eq!(terrain_scene_path("lowlight", other), None, "{other}");
        }
    }
}
