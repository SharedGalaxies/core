//! A starter list of what is in `sg.shared.assets.classic_base.v1`.
//!
//! The pack stands for the files that the clients of galaxies from the classic game have in common. No
//! list of all of them ships with the platform, so a name that is not on this one may still be good.

use std::collections::BTreeSet;
use std::sync::OnceLock;

const LIST: &str = include_str!("classic_base.txt");
const ANIMATION: &str = "animation ";

/// The paths of object templates, sounds and effects.
pub fn classic_files() -> &'static BTreeSet<&'static str> {
    static FILES: OnceLock<BTreeSet<&str>> = OnceLock::new();
    FILES.get_or_init(|| entries().filter(|e| !e.starts_with(ANIMATION)).collect())
}

/// The names of animations.
pub fn classic_animations() -> impl Iterator<Item = &'static str> {
    entries().filter_map(|entry| entry.strip_prefix(ANIMATION))
}

fn entries() -> impl Iterator<Item = &'static str> {
    let lines = LIST.lines().map(str::trim);
    lines.filter(|line| !line.is_empty() && !line.starts_with('#'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_is_named_as_clients_name_such_a_file() {
        let kinds = [
            ("object/", ".iff"),
            ("sound/", ".snd"),
            ("clienteffect/", ".cef"),
        ];
        for file in classic_files() {
            let fits = |(start, end): &(&str, &str)| file.starts_with(start) && file.ends_with(end);
            assert!(kinds.iter().any(fits), "{file}");
            let name = file.rsplit('/').next().unwrap();
            let is_shared = !file.starts_with("object/") || name.starts_with("shared_");
            assert!(is_shared, "{file}");
        }
        assert!(classic_animations().all(|name| !name.contains([' ', '/', '.'])));
        let all = classic_files().len() + classic_animations().count();
        assert_eq!(all, entries().count(), "something is listed twice");
    }
}
