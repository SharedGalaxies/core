//! The name above a visitor's head, with a badge for its Origin Galaxy on a line of its own.
//!
//! ```text
//!     Han
//! [Restoration]
//! ```
//!
//! SWG clients draw `ObjectShared.name` with these rules, all from `UITextStyle.cpp`:
//! - `\n` starts another line.
//! - `\#rrggbb` colors what follows, up to `\#.`, which brings back the default color.
//! - `\#p<palette entry>`, `\@`, `\>`, `\^` and `\%` select palette colors, tabs and indentation.
//!
//! The Character Shell's `display_name` comes from another galaxy and must not use any of them, or
//! a player could write a badge of its own. [`plain_name`] removes them.
//!
//! The badge is for the object name alone. Adapters send the plain name in chat, windows and
//! moderation. The client, however, writes its own lines about an object with the object's name:
//! "says" in the chat window (`CuiChatFormatter.cpp`) and emotes (`CuiSpatialChatManager.cpp`) show
//! the badge too, whatever `source_name` the chat message has.

use std::collections::BTreeMap;

/// Colors of galaxies known by id.
const KNOWN_COLORS: [(&str, [u8; 3]); 4] = [
    ("restoration", [0xff, 0xd2, 0x4a]),
    ("swg-source", [0x5c, 0xc8, 0xff]),
    ("swgemu", [0x7c, 0xe0, 0x7c]),
    ("core3", [0xff, 0x9f, 0x45]),
];

/// Colors for all others. Like those above, they are light enough to read against a dark scene.
const OTHER_COLORS: [[u8; 3]; 6] = [
    [0xc7, 0x9b, 0xff],
    [0xff, 0x8f, 0xb8],
    [0x4f, 0xe0, 0xc8],
    [0xff, 0x8a, 0x7a],
    [0xa9, 0xb8, 0xff],
    [0xe0, 0xb4, 0x8a],
];

/// What the badge of one Origin Galaxy says, and its color.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GalaxyBadge {
    label: String,
    color: [u8; 3],
}

impl GalaxyBadge {
    /// A badge with a color in red, green and blue. One with an empty `label` is not shown.
    pub fn new(label: &str, color: [u8; 3]) -> Self {
        Self {
            label: plain_name(label),
            color,
        }
    }

    /// The badge of a galaxy that nobody chose one for: its id in words, and always the same color.
    pub fn of(origin_galaxy_id: &str) -> Self {
        let words = origin_galaxy_id.split(|c: char| !c.is_alphanumeric());
        let words: Vec<String> = words.filter(|w| !w.is_empty()).map(title_case).collect();
        let known = KNOWN_COLORS.iter().find(|(id, _)| *id == origin_galaxy_id);
        let color = known.map_or_else(
            || {
                let hash = crc32fast::hash(origin_galaxy_id.as_bytes()) as usize;
                OTHER_COLORS[hash % OTHER_COLORS.len()]
            },
            |(_, color)| *color,
        );
        Self::new(&words.join(" "), color)
    }

    /// The badge of a galaxy as a directory lists it, with a color in the form `#rrggbb`. What is
    /// missing or unreadable is as in [`of`](Self::of).
    pub fn listed(origin_galaxy_id: &str, name: &str, color: &str) -> Self {
        let default = Self::of(origin_galaxy_id);
        let listed = Self::new(name, parse_color(color).unwrap_or(default.color));
        if listed.label.is_empty() {
            return Self {
                label: default.label,
                ..listed
            };
        }
        listed
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn color(&self) -> [u8; 3] {
        self.color
    }
}

/// Reads a color in the form `#rrggbb`.
pub fn parse_color(color: &str) -> Option<[u8; 3]> {
    let digits = color.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let [_, red, green, blue] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some([red, green, blue])
}

fn title_case(word: &str) -> String {
    match word {
        "swg" => "SWG".into(),
        "swgr" => "SWGR".into(),
        "swgemu" => "SWGEmu".into(),
        _ => {
            let mut chars = word.chars();
            let first = chars.next().into_iter().flat_map(char::to_uppercase);
            first.chain(chars).collect()
        }
    }
}

/// Names the visitors of a Shared Space for the clients of one galaxy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GalaxyBadges {
    home: String,
    chosen: BTreeMap<String, GalaxyBadge>,
    /// Used for galaxies without a chosen badge.
    listed: BTreeMap<String, GalaxyBadge>,
}

impl GalaxyBadges {
    /// The galaxy whose clients see the names. Its own characters get no badge.
    pub fn with_home(mut self, origin_galaxy_id: impl Into<String>) -> Self {
        self.home = origin_galaxy_id.into();
        self
    }

    /// Replaces the default badge of a galaxy.
    pub fn with_badge(mut self, origin_galaxy_id: impl Into<String>, badge: GalaxyBadge) -> Self {
        self.chosen.insert(origin_galaxy_id.into(), badge);
        self
    }

    /// Replaces the badges by galaxy that a directory lists. They stand in for the default ones, but
    /// not for those of [`with_badge`](Self::with_badge).
    pub fn list(&mut self, listed: BTreeMap<String, GalaxyBadge>) {
        self.listed = listed;
    }

    /// The text for `ObjectShared.name`: the plain name, and below it the badge if the character
    /// is from another galaxy.
    pub fn overhead_name(&self, display_name: &str, origin_galaxy_id: &str) -> String {
        let name = plain_name(display_name);
        if origin_galaxy_id.is_empty() || origin_galaxy_id == self.home {
            return name;
        }
        let known = self.chosen.get(origin_galaxy_id);
        let known = known.or_else(|| self.listed.get(origin_galaxy_id));
        let badge = known
            .cloned()
            .unwrap_or_else(|| GalaxyBadge::of(origin_galaxy_id));
        if badge.label.is_empty() {
            return name;
        }
        let [red, green, blue] = badge.color;
        let label = badge.label;
        format!("{name}\n\\#{red:02x}{green:02x}{blue:02x}[{label}]\\#.")
    }
}

/// `name` on one line, without anything a client would take for formatting or for a badge.
///
/// Color codes disappear, and so does every other backslash. Line breaks and control characters
/// become spaces, and square brackets, which mark a badge, become round ones.
pub fn plain_name(name: &str) -> String {
    let mut plain = String::with_capacity(name.len());
    let mut rest = name.chars();
    while let Some(c) = rest.next() {
        match c {
            '\\' => rest = without_color_code(rest.as_str()).chars(),
            '[' => plain.push('('),
            ']' => plain.push(')'),
            c if c.is_control() => plain.push(' '),
            c => plain.push(c),
        }
    }
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What follows a backslash, less the color code it introduces, if any.
fn without_color_code(escaped: &str) -> &str {
    let Some(code) = escaped.strip_prefix('#') else {
        return escaped;
    };
    if let Some(rest) = code.strip_prefix('.') {
        return rest;
    }
    match code.split_at_checked(6) {
        Some((hex, rest)) if hex.bytes().all(|b| b.is_ascii_hexdigit()) => rest,
        _ => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visitors_from_known_galaxies_have_a_colored_badge_below_the_name() {
        let badges = GalaxyBadges::default();
        for (galaxy, expected) in [
            ("restoration", "Han\n\\#ffd24a[Restoration]\\#."),
            ("swg-source", "Han\n\\#5cc8ff[SWG Source]\\#."),
            ("swgemu", "Han\n\\#7ce07c[SWGEmu]\\#."),
            ("core3", "Han\n\\#ff9f45[Core3]\\#."),
        ] {
            assert_eq!(badges.overhead_name("Han", galaxy), expected);
        }
    }

    #[test]
    fn any_galaxy_has_a_readable_label_and_a_color_that_never_changes() {
        for (galaxy, label, color) in [
            ("origin-a", "Origin A", [0xe0, 0xb4, 0x8a]),
            ("lowlight", "Lowlight", [0x4f, 0xe0, 0xc8]),
            ("swg-source-bench", "SWG Source Bench", [0xff, 0x8f, 0xb8]),
            ("swgr-main_01", "SWGR Main 01", [0xa9, 0xb8, 0xff]),
        ] {
            assert_eq!(GalaxyBadge::of(galaxy), GalaxyBadge::new(label, color));
        }
        let known = KNOWN_COLORS.iter().map(|(_, color)| *color);
        let mut colors: Vec<_> = known.chain(OTHER_COLORS).collect();
        colors.sort_unstable();
        colors.dedup();
        assert_eq!(colors.len(), KNOWN_COLORS.len() + OTHER_COLORS.len());
    }

    #[test]
    fn a_galaxys_own_characters_and_those_without_an_origin_have_no_badge() {
        let badges = GalaxyBadges::default().with_home("restoration");
        assert_eq!(badges.overhead_name("Han", "restoration"), "Han");
        assert_eq!(badges.overhead_name("Han", ""), "Han");
        assert_eq!(badges.overhead_name("\\#ff0000Han\n", ""), "Han");
        assert!(badges.overhead_name("Han", "swgemu").contains('\n'));
    }

    #[test]
    fn badges_can_be_chosen_but_not_formatted() {
        let badges = GalaxyBadges::default()
            .with_badge(
                "origin-a",
                GalaxyBadge::new("The [A]\n\\#.Team", [1, 2, 0xff]),
            )
            .with_badge("origin-b", GalaxyBadge::new("", [0; 3]));
        assert_eq!(
            badges.overhead_name("Han", "origin-a"),
            "Han\n\\#0102ff[The (A) Team]\\#."
        );
        assert_eq!(badges.overhead_name("Han", "origin-b"), "Han");
        // An id is no way to smuggle formatting in either.
        let odd = GalaxyBadge::of("a\\#ff0000]\nb");
        assert_eq!(odd.label(), "A Ff0000 B");
    }

    #[test]
    fn a_listed_color_replaces_the_default_one_but_no_chosen_badge() {
        let pink = GalaxyBadge::listed("lowlight", "Lowlight", "#f47fb0");
        let mut badges = GalaxyBadges::default().with_home("restoration");
        let teal = "Han\n\\#4fe0c8[Lowlight]\\#.";
        assert_eq!(badges.overhead_name("Han", "lowlight"), teal);

        badges.list([("lowlight".to_owned(), pink.clone())].into());
        let listed = "Han\n\\#f47fb0[Lowlight]\\#.";
        assert_eq!(badges.overhead_name("Han", "lowlight"), listed);
        assert_eq!(
            badges.overhead_name("Han", "swgemu"),
            "Han\n\\#7ce07c[SWGEmu]\\#."
        );
        assert_eq!(badges.overhead_name("Han", "restoration"), "Han");

        let mut badges = badges.with_badge("lowlight", GalaxyBadge::new("LL", [1, 2, 3]));
        badges.list([("lowlight".to_owned(), pink)].into());
        let chosen = "Han\n\\#010203[LL]\\#.";
        assert_eq!(badges.overhead_name("Han", "lowlight"), chosen);

        badges.list(BTreeMap::new());
        assert_eq!(badges.overhead_name("Han", "lowlight"), chosen);
    }

    #[test]
    fn an_unreadable_listing_falls_back_to_the_default_badge() {
        let teal = GalaxyBadge::of("lowlight");
        for color in ["", "f47fb0", "#f47fb", "#f47fb0ff", "#+47fb0", "#f47fbö"] {
            assert_eq!(parse_color(color), None, "{color:?}");
            assert_eq!(GalaxyBadge::listed("lowlight", "", color), teal);
        }
        assert_eq!(parse_color("#F47fb0"), Some([0xf4, 0x7f, 0xb0]));
        let odd = GalaxyBadge::listed("lowlight", "\\#ff0000[Low]\nlight", "#010203");
        assert_eq!(odd, GalaxyBadge::new("(Low) light", [1, 2, 3]));
    }

    #[test]
    fn a_name_cannot_pose_as_a_badge_or_change_colors() {
        for (name, plain) in [
            ("Han Solo", "Han Solo"),
            ("Ka'ry-Özel", "Ka'ry-Özel"),
            ("Han\n\\#ffd24a[Restoration]\\#.", "Han (Restoration)"),
            ("Han\r\nSolo\tJr\0", "Han Solo Jr"),
            ("Han\u{2028}Solo\u{85}", "Han Solo"),
            ("H\\#FF0000an", "Han"),
            // Codes that only appear once others are gone.
            ("\\\\##ff0000Han", "#ff0000Han"),
            ("\\\\#ff0000Han", "Han"),
            ("\\#\\#ff0000ff0000Han", "ff0000Han"),
            // Palette colors, tabs and indentation, and codes that end too early.
            ("\\#pcontrast1 Han", "pcontrast1 Han"),
            ("\\@99\\>240\\^240\\%90Han", "@99>240^240%90Han"),
            ("Han\\#ff00", "Hanff00"),
            ("Han\\#ff00Ö", "Hanff00Ö"),
            ("Han\\#", "Han"),
            ("Han\\", "Han"),
            ("\\#ff0000", ""),
        ] {
            assert_eq!(plain_name(name), plain, "{name:?}");
            let shown = GalaxyBadges::default().overhead_name(name, "swgemu");
            assert_eq!(shown, format!("{plain}\n\\#7ce07c[SWGEmu]\\#."));
        }
    }
}
