//! What the game client of an Origin Galaxy has on disk, beyond the catalogs of its asset packs.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::content_catalog::normalize_template_path;

/// The worlds and object templates in the client files of an Origin Galaxy.
///
/// `shared-core scene client-files` makes the list once for each version of the client. With it,
/// characters can enter scenes that did not exist when the list was made, as long as those are made
/// of files that their client has. Without it, an adapter knows only what is in its catalogs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledFiles {
    /// Fingerprints of the worlds that the client can load, by the asset pack that stands for each.
    pub worlds: BTreeMap<String, String>,
    /// Paths of the shared object templates.
    pub templates: BTreeSet<String>,
}

impl InstalledFiles {
    pub fn from_json(json: &[u8]) -> Result<Self, serde_json::Error> {
        let mut files: Self = serde_json::from_slice(json)?;
        let templates = files.templates.iter();
        files.templates = templates
            .map(|path| normalize_template_path(path))
            .collect();
        Ok(files)
    }

    /// Whether the client has an object template, given its normalized path.
    pub fn has_template(&self, path: &str) -> bool {
        self.templates.contains(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_name_templates_in_one_way() {
        let json = br#"{
            "worlds": {"sg.shared.assets.world.x.v1": "sha256:1"},
            "templates": ["Object\\Building\\shared_hut.iff"]
        }"#;
        let files = InstalledFiles::from_json(json).unwrap();
        assert!(files.has_template("object/building/shared_hut.iff"));
        assert_eq!(files.worlds["sg.shared.assets.world.x.v1"], "sha256:1");
        // Another file by mistake.
        assert!(InstalledFiles::from_json(b"{}").is_err());
    }
}
