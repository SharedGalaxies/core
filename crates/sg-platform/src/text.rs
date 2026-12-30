//! Text that people and galaxies write: one plain line, never markup.

/// Control characters, and the ones that reorder the text around them.
fn is_disruptive(character: char) -> bool {
    character.is_control()
        || matches!(character, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Whether `text` can be shown as it is, in at most `max` characters.
pub fn is_line(text: &str, max: usize) -> bool {
    !text.contains(is_disruptive) && text.trim() == text && text.chars().count() <= max
}

/// Makes a line out of any text.
pub fn to_line(text: &str, max: usize) -> String {
    let kept: String = text
        .chars()
        .filter(|character| !is_disruptive(*character))
        .collect();
    let cut: String = kept.trim().chars().take(max).collect();
    cut.trim_end().to_owned()
}

/// Whether `text` is empty, a year, a month or a day: `2025`, `2025-06` or `2025-06-14`.
pub fn is_date(text: &str) -> bool {
    if text.is_empty() {
        return true;
    }
    let number = |part: &str, digits: usize| -> Option<u32> {
        (part.len() == digits && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    let parts: Vec<&str> = text.split('-').collect();
    let year = parts.first().and_then(|part| number(part, 4));
    let month = parts.get(1).map(|part| number(part, 2));
    let day = parts.get(2).map(|part| number(part, 2));
    let Some(year) = year else { return false };
    let days = match month {
        None => return parts.len() == 1,
        Some(Some(2)) if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        Some(Some(2)) => 28,
        Some(Some(4 | 6 | 9 | 11)) => 30,
        Some(Some(1..=12)) => 31,
        Some(_) => return false,
    };
    match day {
        None => parts.len() == 2,
        Some(day) => parts.len() == 3 && day.is_some_and(|day| (1..=days).contains(&day)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_a_year_a_month_or_a_day() {
        for date in [
            "",
            "2025",
            "2025-06",
            "2025-06-14",
            "2024-02-29",
            "2025-12-31",
        ] {
            assert!(is_date(date), "{date}");
        }
        for date in [
            "25",
            "2025-",
            "2025-6",
            "2025-13",
            "2025-00",
            "2025-02-29",
            "2025-06-00",
            "2025-06-31",
            "2025-06-14-01",
            "June 2025",
            "+025",
            "2025-06-14T00:00",
        ] {
            assert!(!is_date(date), "{date}");
        }
    }

    #[test]
    fn a_line_has_nothing_that_disturbs_its_surroundings() {
        assert!(is_line("Entertainer first. Wherever the music is.", 80));
        assert!(!is_line("two\nlines", 80));
        assert!(!is_line("\u{202e}desrever", 80));
        assert!(!is_line(" padded", 80));
        assert!(!is_line("çéâ", 2));
        assert_eq!(to_line(" Mir\u{0}ren\u{202e} Vos ", 80), "Mirren Vos");
        assert_eq!(to_line("Mirren Vos", 7), "Mirren");
    }
}
