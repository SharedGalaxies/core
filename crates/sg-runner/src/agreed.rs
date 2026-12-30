//! What becomes of a proposal once scripts have agreed to it.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::protocol::Effect;

/// An effect for a Shared Space to apply, with what everyone's clients are to see of it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgreedEffect {
    pub effect: Effect,
    /// What players read whose clients do not have the buff. Without it, it is the name of the buff.
    pub label: String,
    /// What each visitor sees in its place, by the id of the visit, or `None` for one who is to see
    /// nothing of it. It applies to buffs, played effects and fly text. Without any views, everyone is
    /// shown the effect itself, as far as their client has what it takes.
    pub views: Option<BTreeMap<u64, Option<Arc<Effect>>>>,
}

impl From<Effect> for AgreedEffect {
    fn from(effect: Effect) -> Self {
        Self {
            effect,
            label: String::new(),
            views: None,
        }
    }
}
