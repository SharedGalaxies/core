//! Dual-Entry Lifecycle Controller (ADR-0006).
//!
//! Supports both Origin Galaxy entry modes uniformly:
//! - [`EntryMode::CharacterSelect`]: universal baseline; enters a Shared Space directly from
//!   character select with no parked in-world body.
//! - [`EntryMode::InWorldAddon`]: optional in-world portal addon; enforces `in_combat` and
//!   `in_trade` guards, saves a [`ReturnCheckpoint`], transitions the character to `Parked`, and
//!   restores the exact checkpoint on `LeaveSpace`, `VisitorKicked`, Origin kill-switch, or
//!   `Shared Core` crash/disconnect.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sg_proto::VisitorKicked;

/// How a character entered a Shared Space (ADR-0006).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryMode {
    /// Universal baseline: player enters directly from character select without parking a body.
    CharacterSelect,
    /// Optional Origin server addon: player enters from in-world, parking their home body and
    /// saving a return checkpoint.
    InWorldAddon,
}

/// Exact Origin Galaxy return coordinates saved before parking an in-world character.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReturnCheckpoint {
    /// Origin Galaxy planet/scene identifier (e.g. `"tatooine"`).
    pub scene: String,
    /// Interior cell ID (`0` for exterior world space).
    pub cell_id: u64,
    /// Where the character stands: relative to the cell if there is one, else in the world.
    pub pos: [f32; 3],
    /// The same place in world coordinates, around which the client loads the scene.
    pub world_pos: [f32; 3],
    /// Facing yaw in radians.
    pub yaw: f32,
}

impl ReturnCheckpoint {
    /// A place in the open world.
    pub fn outdoor(scene: impl Into<String>, world_pos: [f32; 3], yaw: f32) -> Self {
        Self {
            scene: scene.into(),
            cell_id: 0,
            pos: world_pos,
            world_pos,
            yaw,
        }
    }

    /// A place inside the cell `cell_id` of a building.
    pub fn indoor(
        scene: impl Into<String>,
        cell_id: u64,
        cell_local_pos: [f32; 3],
        world_pos: [f32; 3],
        yaw: f32,
    ) -> Self {
        Self {
            scene: scene.into(),
            cell_id,
            pos: cell_local_pos,
            world_pos,
            yaw,
        }
    }
}

/// Origin-side guard snapshot required before entering via [`EntryMode::InWorldAddon`].
#[derive(Clone, Debug, PartialEq)]
pub struct InWorldGuardState {
    pub in_combat: bool,
    pub in_trade: bool,
    pub checkpoint: ReturnCheckpoint,
}

/// Request to transition an Origin character into a Shared Space.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryRequest {
    pub canonical_character_id: String,
    pub space_id: String,
    pub mode: EntryMode,
    /// Must be `Some(...)` when `mode == EntryMode::InWorldAddon`.
    pub in_world: Option<InWorldGuardState>,
}

/// Instructions for the Origin Adapter after [`EntryController::begin_entry`] succeeds.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryPlan {
    pub canonical_character_id: String,
    pub space_id: String,
    pub mode: EntryMode,
    /// `true` for [`EntryMode::InWorldAddon`] (Origin must despawn/park the home character body).
    pub despawn_home_body: bool,
    /// Exact saved checkpoint when `mode == EntryMode::InWorldAddon`.
    pub saved_checkpoint: Option<ReturnCheckpoint>,
}

/// Current lifecycle state of a tracked Origin character.
#[derive(Clone, Debug, PartialEq)]
pub enum CharacterLifecycleState {
    /// Character is not in any Shared Space.
    AtOrigin,
    /// Character entered directly from character select (no home body parked).
    VisitingFromCharacterSelect {
        space_id: String,
        visit_id: Option<u64>,
    },
    /// In-world character body is parked/despawned while visiting a Shared Space.
    Parked {
        space_id: String,
        visit_id: Option<u64>,
        checkpoint: ReturnCheckpoint,
    },
}

/// Why a Shared Space visit ended and returned control to the Origin Galaxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExitReason {
    LeaveSpace,
    VisitorKicked {
        reason: String,
        banned_from_space: bool,
    },
    OriginKillSwitch,
    CoreDisconnected,
    EntryRejected {
        reason: String,
    },
}

/// Concrete Origin-side cleanup action returned when a character exits a Shared Space.
#[derive(Clone, Debug, PartialEq)]
pub struct ReturnAction {
    pub canonical_character_id: String,
    pub space_id: String,
    pub visit_id: Option<u64>,
    pub mode: EntryMode,
    pub reason: ExitReason,
    /// `Some(checkpoint)` for [`EntryMode::InWorldAddon`] (respawn body at exact coordinates);
    /// `None` for [`EntryMode::CharacterSelect`] (return client to character select).
    pub restore_checkpoint: Option<ReturnCheckpoint>,
}

/// Errors returned by [`EntryController`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EntryError {
    #[error("character `{0}` is already visiting or parked in a Shared Space")]
    AlreadyInSharedSpace(String),

    #[error("in-world entry blocked: character `{0}` is currently in combat")]
    BlockedByCombat(String),

    #[error("in-world entry blocked: character `{0}` is currently in a trade")]
    BlockedByTrade(String),

    #[error("in-world entry requires an InWorldGuardState with ReturnCheckpoint")]
    MissingInWorldState,

    #[error("character `{0}` has no active Shared Space entry")]
    UnknownCharacter(String),

    #[error("visit_id {0} is not associated with any active entry")]
    UnknownVisit(u64),

    #[error("visit_id {0} is already bound to another character")]
    DuplicateVisitId(u64),
}

#[derive(Clone, Debug)]
struct ActiveEntry {
    space_id: String,
    mode: EntryMode,
    visit_id: Option<u64>,
    checkpoint: Option<ReturnCheckpoint>,
}

/// Tracks active Shared Space visits and enforces ADR-0006 dual-entry lifecycle invariants.
#[derive(Clone, Debug, Default)]
pub struct EntryController {
    by_character: BTreeMap<String, ActiveEntry>,
    visit_to_character: BTreeMap<u64, String>,
}

impl EntryController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates guards and transitions a character into a Shared Space visit.
    ///
    /// - For [`EntryMode::CharacterSelect`], enters directly without parking an in-world body.
    /// - For [`EntryMode::InWorldAddon`], rejects if `in_combat` or `in_trade`, saves the exact
    ///   [`ReturnCheckpoint`], and transitions the character to [`CharacterLifecycleState::Parked`].
    pub fn begin_entry(&mut self, request: EntryRequest) -> Result<EntryPlan, EntryError> {
        if self
            .by_character
            .contains_key(&request.canonical_character_id)
        {
            return Err(EntryError::AlreadyInSharedSpace(
                request.canonical_character_id,
            ));
        }

        match request.mode {
            EntryMode::CharacterSelect => {
                self.by_character.insert(
                    request.canonical_character_id.clone(),
                    ActiveEntry {
                        space_id: request.space_id.clone(),
                        mode: EntryMode::CharacterSelect,
                        visit_id: None,
                        checkpoint: None,
                    },
                );
                Ok(EntryPlan {
                    canonical_character_id: request.canonical_character_id,
                    space_id: request.space_id,
                    mode: EntryMode::CharacterSelect,
                    despawn_home_body: false,
                    saved_checkpoint: None,
                })
            }
            EntryMode::InWorldAddon => {
                let guard = request.in_world.ok_or(EntryError::MissingInWorldState)?;
                if guard.in_combat {
                    return Err(EntryError::BlockedByCombat(request.canonical_character_id));
                }
                if guard.in_trade {
                    return Err(EntryError::BlockedByTrade(request.canonical_character_id));
                }
                let checkpoint = guard.checkpoint;
                self.by_character.insert(
                    request.canonical_character_id.clone(),
                    ActiveEntry {
                        space_id: request.space_id.clone(),
                        mode: EntryMode::InWorldAddon,
                        visit_id: None,
                        checkpoint: Some(checkpoint.clone()),
                    },
                );
                Ok(EntryPlan {
                    canonical_character_id: request.canonical_character_id,
                    space_id: request.space_id,
                    mode: EntryMode::InWorldAddon,
                    despawn_home_body: true,
                    saved_checkpoint: Some(checkpoint),
                })
            }
        }
    }

    /// Associates a Shared Core-minted `visit_id` with an active character entry once
    /// `EnterSpaceResponse` succeeds.
    pub fn confirm_visit(
        &mut self,
        canonical_character_id: &str,
        visit_id: u64,
    ) -> Result<(), EntryError> {
        if let Some(existing) = self.visit_to_character.get(&visit_id) {
            if existing != canonical_character_id {
                return Err(EntryError::DuplicateVisitId(visit_id));
            }
        }
        let entry = self
            .by_character
            .get_mut(canonical_character_id)
            .ok_or_else(|| EntryError::UnknownCharacter(canonical_character_id.to_owned()))?;
        if let Some(old_visit_id) = entry.visit_id.replace(visit_id) {
            self.visit_to_character.remove(&old_visit_id);
        }
        self.visit_to_character
            .insert(visit_id, canonical_character_id.to_owned());
        Ok(())
    }

    /// Ends a character's visit by canonical character ID and produces the exact [`ReturnAction`].
    pub fn complete_exit_by_character(
        &mut self,
        canonical_character_id: &str,
        reason: ExitReason,
    ) -> Result<ReturnAction, EntryError> {
        let entry = self
            .by_character
            .remove(canonical_character_id)
            .ok_or_else(|| EntryError::UnknownCharacter(canonical_character_id.to_owned()))?;
        if let Some(visit_id) = entry.visit_id {
            self.visit_to_character.remove(&visit_id);
        }
        Ok(ReturnAction {
            canonical_character_id: canonical_character_id.to_owned(),
            space_id: entry.space_id,
            visit_id: entry.visit_id,
            mode: entry.mode,
            reason,
            restore_checkpoint: entry.checkpoint,
        })
    }

    /// Ends a visit by its Shared Core `visit_id` and produces the exact [`ReturnAction`].
    pub fn complete_exit_by_visit(
        &mut self,
        visit_id: u64,
        reason: ExitReason,
    ) -> Result<ReturnAction, EntryError> {
        let character_id = self
            .visit_to_character
            .remove(&visit_id)
            .ok_or(EntryError::UnknownVisit(visit_id))?;
        self.complete_exit_by_character(&character_id, reason)
    }

    /// Handles a voluntary `LeaveSpace` for `visit_id`, restoring any saved checkpoint.
    pub fn handle_leave_space(&mut self, visit_id: u64) -> Result<ReturnAction, EntryError> {
        self.complete_exit_by_visit(visit_id, ExitReason::LeaveSpace)
    }

    /// Handles an incoming `VisitorKicked` frame for `visit_id`, restoring any saved checkpoint.
    pub fn handle_visitor_kicked(
        &mut self,
        visit_id: u64,
        kicked: &VisitorKicked,
    ) -> Result<ReturnAction, EntryError> {
        self.complete_exit_by_visit(
            visit_id,
            ExitReason::VisitorKicked {
                reason: kicked.reason.clone(),
                banned_from_space: kicked.banned_from_space,
            },
        )
    }

    /// Rolls back a pending entry whose `EnterSpaceRequest` was rejected by the Shared Core.
    pub fn handle_entry_rejected(
        &mut self,
        canonical_character_id: &str,
        reason: impl Into<String>,
    ) -> Result<ReturnAction, EntryError> {
        self.complete_exit_by_character(
            canonical_character_id,
            ExitReason::EntryRejected {
                reason: reason.into(),
            },
        )
    }

    /// Origin kill-switch: transitions every active/parked character back to [`CharacterLifecycleState::AtOrigin`]
    /// and returns a [`ReturnAction`] with the exact saved checkpoint for every parked character.
    pub fn handle_origin_kill_switch(&mut self) -> Vec<ReturnAction> {
        self.drain_all(ExitReason::OriginKillSwitch)
    }

    /// `Shared Core` crash/disconnect handler: transitions every active/parked character back to
    /// [`CharacterLifecycleState::AtOrigin`] and restores all saved checkpoints.
    pub fn handle_core_disconnect(&mut self) -> Vec<ReturnAction> {
        self.drain_all(ExitReason::CoreDisconnected)
    }

    fn drain_all(&mut self, reason: ExitReason) -> Vec<ReturnAction> {
        self.visit_to_character.clear();
        let drained = std::mem::take(&mut self.by_character);
        drained
            .into_iter()
            .map(|(canonical_character_id, entry)| ReturnAction {
                canonical_character_id,
                space_id: entry.space_id,
                visit_id: entry.visit_id,
                mode: entry.mode,
                reason: reason.clone(),
                restore_checkpoint: entry.checkpoint,
            })
            .collect()
    }

    /// Returns the current lifecycle state of `canonical_character_id`.
    pub fn state(&self, canonical_character_id: &str) -> CharacterLifecycleState {
        match self.by_character.get(canonical_character_id) {
            None => CharacterLifecycleState::AtOrigin,
            Some(entry) => match (&entry.mode, &entry.checkpoint) {
                (EntryMode::InWorldAddon, Some(checkpoint)) => CharacterLifecycleState::Parked {
                    space_id: entry.space_id.clone(),
                    visit_id: entry.visit_id,
                    checkpoint: checkpoint.clone(),
                },
                _ => CharacterLifecycleState::VisitingFromCharacterSelect {
                    space_id: entry.space_id.clone(),
                    visit_id: entry.visit_id,
                },
            },
        }
    }

    /// Returns the saved [`ReturnCheckpoint`] if the character is currently parked.
    pub fn checkpoint(&self, canonical_character_id: &str) -> Option<&ReturnCheckpoint> {
        self.by_character
            .get(canonical_character_id)
            .and_then(|entry| entry.checkpoint.as_ref())
    }

    /// The Shared Space that a character is in or on its way to.
    pub fn destination(&self, canonical_character_id: &str) -> Option<&str> {
        let entry = self.by_character.get(canonical_character_id);
        entry.map(|entry| entry.space_id.as_str())
    }

    /// Number of characters currently visiting or parked in a Shared Space.
    pub fn active_count(&self) -> usize {
        self.by_character.len()
    }

    /// Looks up the canonical character ID associated with a confirmed `visit_id`.
    pub fn character_for_visit(&self, visit_id: u64) -> Option<&str> {
        self.visit_to_character.get(&visit_id).map(String::as_str)
    }

    /// Looks up the confirmed `visit_id` associated with `canonical_character_id`.
    pub fn visit_for_character(&self, canonical_character_id: &str) -> Option<u64> {
        self.by_character
            .get(canonical_character_id)
            .and_then(|entry| entry.visit_id)
    }
}
