//! Shared Space runtime: visit and adapter tokens, visit lifecycle, authoritative movement, social presence,
//! SUI dialogs, space-scoped moderation and module routing.
//!
//! [`SpaceManager`] holds every hosted Shared Space and has no I/O or clock of its own. Each
//! operation takes what an Origin Adapter asked for and returns the [`Delivery`]s it causes; the
//! caller sends them, in order, to the Origin Adapters they name. What a space consists of before
//! anyone is there is its [`Scene`](scene::Scene).

mod event;
mod manager;
mod module;
mod movement;
mod presentation;
mod published;
pub mod scene;
mod space;
mod sui;
mod token;

pub use event::{place_data, posture_from_name, posture_name, SpaceEvent};
pub use manager::{Delivery, Now, SpaceManager, SpaceOccupancy};
pub use module::{
    ModuleBudgets, ModuleContext, ModuleFrameOutcome, ModuleHandler,
    DEFAULT_MAX_ENTITIES_PER_MODULE, DEFAULT_MAX_ENTITIES_PER_SPACE,
    DEFAULT_MAX_NOTIFICATIONS_PER_CALL, DEFAULT_MAX_NOTIFICATIONS_PER_SECOND,
    DEFAULT_MAX_NOTIFICATION_BYTES_PER_CALL, DEFAULT_MAX_NOTIFICATION_BYTES_PER_SECOND,
    DEFAULT_MAX_STATE_BYTES, DEFAULT_MAX_VISITOR_MODULE_STATES,
    DEFAULT_MAX_VISITOR_MODULE_STATE_BYTES, MAX_TEMPLATE_PATH_BYTES,
};
pub use presentation::{Blocked, ClientProfile, PackContents, SupplementalBuff};
pub use published::{MAX_OPTIONAL_PACKS, MAX_PUBLISHED_PACKS};
pub use space::{
    AttributeChange, CharacterRef, Committed, EntityChange, FlightPresence, HostError,
    OriginAnswer, RuleSet, RunnerWindow, Shot, SpaceConfig, SpacePolicy, Subject,
    DEFAULT_PREPARE_TIMEOUT, DEFAULT_SPATIAL_CHAT_RANGE, MAX_USE_RANGE, USE_RANGE,
};
pub use sui::{CustomSuiEvent, SuiOutcome, SuiPrompt, MAX_ACTIVE_SUIS_PER_VISIT};
pub use token::{
    AdapterTokenClaims, AdapterTokenIssuer, AdapterTokenVerifier, StubTokenIssuer, TokenError,
    TrustStore, VisitTokenClaims, VisitTokenVerifier, DEFAULT_MAX_REPLAY_ENTRIES,
    DEFAULT_MAX_REPLAY_ENTRIES_PER_ORIGIN, DEFAULT_MAX_REPLAY_TTL_SECS, MAX_ADMISSION_ID_LEN,
};
