//! When a reminder falls due, and what appears in a player's inbox.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sg_platform_api::Target;

/// A reminder falls due 15 minutes before a date starts. One that nobody was there to see stays due.
pub const REMINDER_LEAD_SECS: u64 = 15 * 60;

/// One item in `GET /api/v1/me/inbox`: a reply to a notice or a due reminder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InboxItem {
    Reply {
        item_id: String,
        listing_slug: String,
        listing_name: String,
        from_handle: String,
        message: String,
        created_at_unix: u64,
    },
    Reminder {
        item_id: String,
        target: Target,
        name: String,
        starts_at_unix: u64,
        created_at_unix: u64,
    },
}

/// Where an item is in the inbox. The greatest is the newest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct InboxKey {
    pub created_at_unix: u64,
    /// [`InboxKey::REPLY`] or [`InboxKey::REMINDER`], which each count their own `seq`.
    pub source: u8,
    pub seq: i64,
}

impl InboxKey {
    pub const REPLY: u8 = 0;
    pub const REMINDER: u8 = 1;
    /// Before this key, there is every item.
    pub const NEWEST: Self = Self {
        created_at_unix: i64::MAX as u64,
        source: Self::REMINDER,
        seq: i64::MAX,
    };

    /// The `(created_at, seq)` that every item of `source` before this key is below.
    pub fn bound(&self, source: u8) -> (u64, i64) {
        let seq = match source.cmp(&self.source) {
            std::cmp::Ordering::Less => i64::MAX,
            std::cmp::Ordering::Equal => self.seq,
            std::cmp::Ordering::Greater => i64::MIN,
        };
        (self.created_at_unix, seq)
    }
}

impl fmt::Display for InboxKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.created_at_unix, self.source, self.seq)
    }
}

impl FromStr for InboxKey {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let mut parts = text.splitn(3, ':').map(str::parse::<i64>);
        let mut number = || parts.next().and_then(Result::ok).ok_or(());
        Ok(Self {
            created_at_unix: number()?.try_into().map_err(|_| ())?,
            source: number()?.try_into().map_err(|_| ())?,
            seq: number()?,
        })
    }
}
