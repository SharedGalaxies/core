//! Dates as iCalendar files (RFC 5545).

use std::ops::RangeInclusive;

use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::HeaderValue;
use axum::response::{IntoResponse, Response};

/// Maximum octets per physical line in iCalendar (RFC 5545 section 3.1), excluding CRLF.
const MAX_LINE_OCTETS: usize = 75;

/// The end of 9999 in UTC, after which a year has more digits than a calendar file has for it.
pub const LAST_SHOWABLE: u64 = 253_402_300_799;

/// The dates that every calendar here can show, from the start of 1970.
const SHOWABLE: RangeInclusive<u64> = 0..=LAST_SHOWABLE;

/// The refusal of a date that is not [showable](is_showable).
pub const NOT_SHOWABLE: &str = "A date must be in the years 1970 to 9999.";

/// Whether a date can be written as an iCalendar date and as one in a browser.
pub fn is_showable(unix_secs: u64) -> bool {
    SHOWABLE.contains(&unix_secs)
}

/// One event exported as a single-VEVENT `.ics` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarEvent {
    /// Stable unique identifier for this event occurrence.
    pub uid: String,
    pub summary: String,
    pub description: String,
    pub starts_at_unix: u64,
    /// Not written if it is no later than the start, which RFC 5545 (section 3.8.2.2) rules out.
    pub ends_at_unix: u64,
    pub dtstamp_unix: u64,
    pub url: Option<String>,
}

/// Renders an RFC 5545 iCalendar document with CRLF line endings, 75-octet folding, escaped text
/// properties and UTC timestamps.
pub fn render_ics(event: &CalendarEvent) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        "PRODID:-//Shared Galaxies//Platform//EN".to_owned(),
        "CALSCALE:GREGORIAN".to_owned(),
        "BEGIN:VEVENT".to_owned(),
        format!("UID:{}", sanitize_value(&event.uid)),
        format!("DTSTAMP:{}", format_utc(event.dtstamp_unix)),
        format!("DTSTART:{}", format_utc(event.starts_at_unix)),
    ];
    if event.ends_at_unix > event.starts_at_unix {
        lines.push(format!("DTEND:{}", format_utc(event.ends_at_unix)));
    }
    lines.push(format!("SUMMARY:{}", escape_text(&event.summary)));
    if !event.description.is_empty() {
        lines.push(format!("DESCRIPTION:{}", escape_text(&event.description)));
    }
    if let Some(url) = &event.url {
        lines.push(format!("URL:{}", sanitize_value(url)));
    }
    lines.push("END:VEVENT".to_owned());
    lines.push("END:VCALENDAR".to_owned());

    let mut out = String::new();
    for line in lines {
        out.push_str(&fold_line(&line));
        out.push_str("\r\n");
    }
    out
}

/// Wraps rendered iCalendar text in an HTTP response with `text/calendar; charset=utf-8`.
pub fn ics_response(ics: String) -> Response {
    (
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/calendar; charset=utf-8"),
            ),
            (
                CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"next.ics\""),
            ),
        ],
        ics,
    )
        .into_response()
}

/// Formats a Unix timestamp (seconds) as UTC `YYYYMMDDTHHMMSSZ`.
pub fn format_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Howard Hinnant's civil-from-days algorithm (proleptic Gregorian calendar, days since 1970-01-01).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Escapes an RFC 5545 `TEXT` value (`\`, `;`, `,` and line breaks).
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Removes CR/LF/control characters from non-TEXT values (`UID`, `URL`).
fn sanitize_value(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

/// Folds one logical iCalendar content line so no physical line exceeds 75 UTF-8 octets.
/// Continuation lines begin with a single space (`0x20`) and never split a multi-byte UTF-8 char.
pub fn fold_line(line: &str) -> String {
    if line.len() <= MAX_LINE_OCTETS {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len() + (line.len() / MAX_LINE_OCTETS) * 3);
    let mut line_bytes = 0;
    for ch in line.chars() {
        let width = ch.len_utf8();
        if line_bytes + width > MAX_LINE_OCTETS {
            out.push_str("\r\n ");
            line_bytes = 1;
        }
        out.push(ch);
        line_bytes += width;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_timestamps_including_leap_years() {
        assert_eq!(format_utc(0), "19700101T000000Z");
        // 2000-02-29 12:34:56 UTC
        assert_eq!(format_utc(951_827_696), "20000229T123456Z");
        // 2024-02-29 23:59:59 UTC
        assert_eq!(format_utc(1_709_251_199), "20240229T235959Z");
        // 2027-01-15 08:00:00 UTC (START = 1_800_000_000)
        assert_eq!(format_utc(1_800_000_000), "20270115T080000Z");
        // 2100-03-01 00:00:00 UTC (2100 is not a leap year)
        assert_eq!(format_utc(4_107_542_400), "21000301T000000Z");
    }

    #[test]
    fn the_first_and_last_showable_second() {
        assert_eq!(format_utc(*SHOWABLE.start()), "19700101T000000Z");
        assert_eq!(format_utc(*SHOWABLE.end()), "99991231T235959Z");
        assert!(!is_showable(LAST_SHOWABLE + 1) && !is_showable(u64::MAX));
    }

    #[test]
    fn escapes_text_per_rfc_5545() {
        assert_eq!(
            escape_text("A, B; C\\D\r\nNext\nLine"),
            "A\\, B\\; C\\\\D\\nNext\\nLine"
        );
    }

    #[test]
    fn folds_at_75_octets_without_splitting_utf8() {
        // 74 ASCII bytes + 3-byte curly apostrophe forces a fold before the apostrophe.
        let line = format!("SUMMARY:{}’tail", "a".repeat(66));
        assert_eq!(line.len(), 74 + 3 + 4);
        let folded = fold_line(&line);
        for physical in folded.split("\r\n") {
            assert!(physical.len() <= 75, "too long: {} bytes", physical.len());
        }
        assert_eq!(folded.replace("\r\n ", ""), line);
    }

    #[test]
    fn renders_valid_icalendar_with_crlf_and_stable_uid() {
        let event = CalendarEvent {
            uid: "community-tuesday-armorsmiths-1800345600@platform.test".into(),
            summary: "Tuesday Armorsmiths, Clinic; Advanced\\Basics".into(),
            description: "A very long description with Mirren’s crafting clinic notes, tips; and plenty of detail so it wraps cleanly past seventy-five octets.".into(),
            starts_at_unix: 1_800_345_600,
            ends_at_unix: 1_800_349_200,
            dtstamp_unix: 1_800_345_600,
            url: Some("https://platform.example.org/communities/tuesday-armorsmiths".into()),
        };
        let ics = render_ics(&event);
        assert!(ics.ends_with("\r\n"));
        // Every LF must be preceded by CR.
        assert!(!ics.replace("\r\n", "").contains('\n'));
        assert!(!ics.replace("\r\n", "").contains('\r'));
        for physical in ics.split("\r\n") {
            assert!(
                physical.len() <= 75,
                "line exceeded 75 octets ({}): {physical}",
                physical.len()
            );
        }
        let unfolded = ics.replace("\r\n ", "");
        assert!(unfolded.contains("BEGIN:VCALENDAR\r\n"));
        assert!(unfolded.contains("VERSION:2.0\r\n"));
        assert!(unfolded.contains("UID:community-tuesday-armorsmiths-1800345600@platform.test\r\n"));
        assert!(unfolded.contains("DTSTART:20270119T080000Z\r\n"));
        assert!(unfolded.contains("DTEND:20270119T090000Z\r\n"));
        assert!(
            unfolded.contains("SUMMARY:Tuesday Armorsmiths\\, Clinic\\; Advanced\\\\Basics\r\n")
        );
        assert_eq!(ics, render_ics(&event));
    }
}
