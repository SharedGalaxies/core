//! Generic Server-Driven UI (SUI) session tracking and built-in Space Directory dialogs.

use std::collections::BTreeMap;

use sg_proto::{ErrorCode, ErrorResponse, SuiButton, SuiClose, SuiKind, SuiOpen, SuiResponse};

use crate::manager::Delivery;
use crate::space::RunnerWindow;

/// How many SUI windows one visit may have open at once.
pub const MAX_ACTIVE_SUIS_PER_VISIT: usize = 8;

const MAX_TITLE_CHARS: usize = 128;
const MAX_PROMPT_CHARS: usize = 4096;
const MAX_ITEMS: usize = 256;
const MAX_ITEM_CHARS: usize = 256;
/// Most bytes of all texts together, as JSON. An adapter can pass a window on to a game server in one
/// message of 64 KiB, and this leaves room for the rest of that message.
const MAX_WINDOW_BYTES: usize = 60 * 1024;

/// A visitor's answer to a window opened with [`SpaceManager::open_sui`](crate::SpaceManager::open_sui).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomSuiEvent {
    pub visit_id: u64,
    /// The id `open_sui` returned.
    pub sui_id: u32,
    /// Never `Unspecified`.
    pub button: SuiButton,
    /// As the client sent it; not checked against the rows the window offered.
    pub selected_row: Option<u32>,
    /// Within the window's `max_input_length` when `button` is `Ok`.
    pub input_text: String,
    /// The Origin Runner that wants the answer, and what it calls the window, if it opened it.
    pub runner_window: Option<RunnerWindow>,
}

/// What a visitor's answer to a SUI window causes.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct SuiOutcome {
    pub deliveries: Vec<Delivery>,
    /// Set when the host opened the window, which is then for the host to act on.
    pub custom_event: Option<CustomSuiEvent>,
}

/// Built-in SUI slash commands recognized in spatial chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuiCommand {
    Directory,
    SpaceInfo,
    Search,
}

/// Parses an in-space SUI trigger command from spatial chat text, if present.
pub(crate) fn parse_sui_command(text: &str) -> Option<SuiCommand> {
    match text.trim().to_ascii_lowercase().as_str() {
        "/directory" | "/who" => Some(SuiCommand::Directory),
        "/info" | "/welcome" => Some(SuiCommand::SpaceInfo),
        "/search" | "/find" => Some(SuiCommand::Search),
        _ => None,
    }
}

/// A generic SUI window specification that Shared Core can open for a visitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SuiPrompt {
    MessageBox {
        title: String,
        prompt: String,
        ok_label: String,
        cancel_label: String,
    },
    ListBox {
        title: String,
        prompt: String,
        items: Vec<String>,
        ok_label: String,
        cancel_label: String,
    },
    InputBox {
        title: String,
        prompt: String,
        max_input_length: u32,
        ok_label: String,
        cancel_label: String,
    },
}

impl SuiPrompt {
    /// Refuses more text than clients show well.
    pub(crate) fn check_size(&self) -> Result<(), ErrorResponse> {
        let (title, prompt, items, labels) = match self {
            Self::MessageBox {
                title,
                prompt,
                ok_label,
                cancel_label,
            }
            | Self::InputBox {
                title,
                prompt,
                ok_label,
                cancel_label,
                ..
            } => (title, prompt, &[][..], [ok_label, cancel_label]),
            Self::ListBox {
                title,
                prompt,
                items,
                ok_label,
                cancel_label,
            } => (title, prompt, &items[..], [ok_label, cancel_label]),
        };
        let long = |text: &str, max: usize| text.chars().count() > max;
        if long(title, MAX_TITLE_CHARS)
            || long(prompt, MAX_PROMPT_CHARS)
            || labels.iter().any(|label| long(label, MAX_TITLE_CHARS))
            || items.len() > MAX_ITEMS
            || items.iter().any(|item| long(item, MAX_ITEM_CHARS))
        {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                format!(
                    "a window has up to {MAX_TITLE_CHARS} characters in its title and buttons, \
                     {MAX_PROMPT_CHARS} in its prompt, and {MAX_ITEMS} rows of {MAX_ITEM_CHARS}"
                ),
            ));
        }
        let texts = serde_json::to_string(&(title, prompt, items, labels));
        if texts.is_ok_and(|texts| texts.len() > MAX_WINDOW_BYTES) {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                format!("all texts of a window together have up to {MAX_WINDOW_BYTES} bytes"),
            ));
        }
        Ok(())
    }

    pub(crate) fn kind(&self) -> SuiKind {
        match self {
            Self::MessageBox { .. } => SuiKind::MessageBox,
            Self::ListBox { .. } => SuiKind::ListBox,
            Self::InputBox { .. } => SuiKind::InputBox,
        }
    }

    pub(crate) fn max_input_length(&self) -> u32 {
        match self {
            Self::InputBox {
                max_input_length, ..
            } => *max_input_length,
            Self::MessageBox { .. } | Self::ListBox { .. } => 0,
        }
    }

    pub(crate) fn into_open(self, sui_id: u32) -> SuiOpen {
        match self {
            Self::MessageBox {
                title,
                prompt,
                ok_label,
                cancel_label,
            } => SuiOpen {
                sui_id,
                kind: SuiKind::MessageBox.into(),
                title,
                prompt,
                items: Vec::new(),
                max_input_length: 0,
                ok_label,
                cancel_label,
            },
            Self::ListBox {
                title,
                prompt,
                items,
                ok_label,
                cancel_label,
            } => SuiOpen {
                sui_id,
                kind: SuiKind::ListBox.into(),
                title,
                prompt,
                items,
                max_input_length: 0,
                ok_label,
                cancel_label,
            },
            Self::InputBox {
                title,
                prompt,
                max_input_length,
                ok_label,
                cancel_label,
            } => SuiOpen {
                sui_id,
                kind: SuiKind::InputBox.into(),
                title,
                prompt,
                items: Vec::new(),
                max_input_length,
                ok_label,
                cancel_label,
            },
        }
    }
}

/// Snapshot of a visitor row presented in a directory list box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectoryEntry {
    pub visit_id: u64,
    pub display_name: String,
    pub origin_galaxy_id: String,
    pub canonical_character_id: String,
    pub title: String,
    pub biography: String,
}

impl DirectoryEntry {
    pub fn label(&self) -> String {
        format!("{} ({})", self.display_name, self.origin_galaxy_id)
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return true;
        }
        self.display_name.to_ascii_lowercase().contains(&needle)
            || self.origin_galaxy_id.to_ascii_lowercase().contains(&needle)
            || self
                .canonical_character_id
                .to_ascii_lowercase()
                .contains(&needle)
    }
}

/// Server-side state of an active SUI window belonging to one visit.
#[derive(Clone, Debug)]
pub(crate) enum ActiveSui {
    Custom {
        kind: SuiKind,
        max_input_length: u32,
        runner_window: Option<RunnerWindow>,
    },
    SpaceInfo,
    DirectoryList {
        entries: Vec<DirectoryEntry>,
    },
    VisitorInfo,
    DirectorySearch {
        max_input_length: u32,
    },
}

impl ActiveSui {
    /// Whether the Shared Core opened the window itself, rather than its host.
    fn is_built_in(&self) -> bool {
        !matches!(self, Self::Custom { .. })
    }

    fn max_input_length(&self) -> Option<u32> {
        match self {
            Self::Custom {
                kind: SuiKind::InputBox,
                max_input_length,
                ..
            }
            | Self::DirectorySearch { max_input_length } => Some(*max_input_length),
            _ => None,
        }
    }
}

/// Per-visit SUI window allocator and active session tracker.
#[derive(Clone, Debug)]
pub(crate) struct SuiSessions {
    next_sui_id: u32,
    active: BTreeMap<u32, ActiveSui>,
}

impl Default for SuiSessions {
    fn default() -> Self {
        Self {
            next_sui_id: 1,
            active: BTreeMap::new(),
        }
    }
}

impl SuiSessions {
    /// Opens a window for the host.
    pub fn open_custom(&mut self, prompt: SuiPrompt) -> Result<SuiOpen, ErrorResponse> {
        self.open_answered_to(prompt, None)
    }

    /// Opens a window whose answer an Origin Runner wants.
    pub fn open_for_runner(
        &mut self,
        prompt: SuiPrompt,
        window: RunnerWindow,
    ) -> Result<SuiOpen, ErrorResponse> {
        self.open_answered_to(prompt, Some(window))
    }

    fn open_answered_to(
        &mut self,
        prompt: SuiPrompt,
        runner_window: Option<RunnerWindow>,
    ) -> Result<SuiOpen, ErrorResponse> {
        let state = ActiveSui::Custom {
            kind: prompt.kind(),
            max_input_length: prompt.max_input_length(),
            runner_window,
        };
        self.open(prompt, state)
    }

    /// The open window that an Origin Runner knows as `window`.
    pub fn of_runner(&self, window: &RunnerWindow) -> Option<u32> {
        let mut active = self.active.iter();
        let found = active.find(|(_, active)| match active {
            ActiveSui::Custom { runner_window, .. } => runner_window.as_ref() == Some(window),
            _ => false,
        });
        found.map(|(sui_id, _)| *sui_id)
    }

    /// Opens a built-in window in place of the one already open, if any. Returns the replaced
    /// window's withdrawal.
    pub fn open_built_in(
        &mut self,
        prompt: SuiPrompt,
        state: ActiveSui,
    ) -> Result<(Option<SuiClose>, SuiOpen), ErrorResponse> {
        let replaced = self
            .active
            .iter()
            .find(|(_, active)| active.is_built_in())
            .map(|(sui_id, _)| *sui_id);
        if let Some(sui_id) = replaced {
            self.active.remove(&sui_id);
        }
        let open = self.open(prompt, state)?;
        Ok((replaced.map(|sui_id| SuiClose { sui_id }), open))
    }

    fn open(&mut self, prompt: SuiPrompt, state: ActiveSui) -> Result<SuiOpen, ErrorResponse> {
        if self.active.len() >= MAX_ACTIVE_SUIS_PER_VISIT {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                format!("the visitor already has {MAX_ACTIVE_SUIS_PER_VISIT} SUI windows open"),
            ));
        }
        let sui_id = self.allocate_id();
        self.active.insert(sui_id, state);
        Ok(prompt.into_open(sui_id))
    }

    pub fn close(&mut self, visit_id: u64, sui_id: u32) -> Result<SuiClose, ErrorResponse> {
        if self.active.remove(&sui_id).is_none() {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                format!("SUI window {sui_id} is not active for visit {visit_id}"),
            ));
        }
        Ok(SuiClose { sui_id })
    }

    pub fn take_response(
        &mut self,
        visit_id: u64,
        response: &SuiResponse,
    ) -> Result<(ActiveSui, SuiButton), ErrorResponse> {
        let button = match SuiButton::try_from(response.button) {
            Ok(button @ (SuiButton::Ok | SuiButton::Cancel)) => button,
            _ => {
                return Err(ErrorResponse::new(
                    ErrorCode::UnexpectedPayload,
                    "a SuiResponse must specify OK or CANCEL",
                ))
            }
        };
        let Some(existing) = self.active.get(&response.sui_id) else {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                format!(
                    "SUI window {} is not active for visit {visit_id}",
                    response.sui_id
                ),
            ));
        };
        if button == SuiButton::Ok {
            if let Some(limit) = existing.max_input_length() {
                if limit > 0 && response.input_text.chars().count() > limit as usize {
                    return Err(ErrorResponse::new(
                        ErrorCode::UnexpectedPayload,
                        format!("SUI input exceeds maximum length of {limit} characters"),
                    ));
                }
            }
        }
        let active = self
            .active
            .remove(&response.sui_id)
            .expect("checked active above");
        Ok((active, button))
    }

    fn allocate_id(&mut self) -> u32 {
        loop {
            let candidate = self.next_sui_id;
            self.next_sui_id = self.next_sui_id.wrapping_add(1).max(1);
            if !self.active.contains_key(&candidate) {
                return candidate;
            }
        }
    }
}
