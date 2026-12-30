//! Visit tokens for Origin Adapters.

use std::time::Duration;

use axum::http::StatusCode;
use serde_json::json;
use sg_modules::{check_entry, SpaceRequirements};
use sg_platform_api::hosting::Lifecycle;
use sg_platform_api::{Access, SpaceStatus, StoreError, VisitGrant, VisitRequest};
use sg_space::{StubTokenIssuer, VisitTokenClaims};

use crate::app::App;
use crate::auth::random_id;
use crate::compat::Standing;
use crate::error::ApiError;
use crate::hosting::Space;
use crate::store::SpaceRefusal;

/// How long a visit token can be used.
pub const TOKEN_SECS: u64 = 120;
/// How long a visitor waits for a Space that has to wake. An Origin Adapter gives up after 10 seconds.
const WAKE_TIME: Duration = Duration::from_secs(6);
const WAKE_POLL: Duration = Duration::from_millis(100);
/// Longest character or guild ID a galaxy may send.
const MAX_ID_BYTES: usize = 256;

/// Lets one character of `galaxy_id` into a Shared Space once.
///
/// `galaxy_id` comes from a verified adapter token. The checks run in the order of the specification,
/// and the first one that fails is the answer. `request` is whatever came as the body, which matters
/// only once the galaxy may ask at all.
pub async fn grant(
    app: &App,
    galaxy_id: &str,
    space_id: &str,
    request: Result<VisitRequest, ApiError>,
) -> Result<VisitGrant, ApiError> {
    let mut door = Door::find(app, galaxy_id, space_id).await?;
    let request = request?;
    if !is_id(&request.canonical_character_id) {
        return Err(ApiError::invalid("`canonical_character_id` is not an ID."));
    }
    door.admits(app, galaxy_id, &request).await?;

    // Only now, so that nobody wakes a Space who could not enter it.
    if door.space.made.is_some() {
        wake(app, space_id).await?;
        // Its node may have started again in the meantime with other modules, or its creator may have
        // started something else. What counts is what the visitor will find.
        door = Door::find(app, galaxy_id, space_id).await?;
        door.admits(app, galaxy_id, &request).await?;
    }

    match door.status {
        SpaceStatus::Open {
            visitors,
            max_visitors,
            ..
        } if visitors >= max_visitors => Err(ApiError::conflict(
            "space_full",
            "This Shared Space is full right now.",
        )),
        SpaceStatus::Open { .. } => {
            issue(app, galaxy_id, &door.space, request.canonical_character_id)
        }
        SpaceStatus::Scheduled { starts_at_unix, .. } => {
            Err(not_open().with_details(json!({ "starts_at_unix": starts_at_unix })))
        }
        SpaceStatus::Offline => Err(not_open()),
    }
}

fn is_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= MAX_ID_BYTES
}

/// A Shared Space as a galaxy that lets its players in finds it right now.
struct Door {
    space: Space,
    standing: Standing,
    required: Option<SpaceRequirements>,
    status: SpaceStatus,
}

impl Door {
    async fn find(app: &App, galaxy_id: &str, space_id: &str) -> Result<Self, ApiError> {
        let now = app.clock.now();
        let (config, live) = (app.config.clone(), app.live.clone());
        let (galaxy, id) = (galaxy_id.to_owned(), space_id.to_owned());
        let door = app.db(move |store| {
            let Some(space) = live.find(&id)? else {
                return Ok(None);
            };
            let room = live.room(&space, now);
            Ok(Some(Self {
                standing: Standing::load(&config, store, &galaxy)?,
                required: live.requirements(&space, room.as_ref())?,
                status: live.status(&space, room.as_ref(), &store.dates(now)?, now),
                space,
            }))
        });
        let door = door.await?.ok_or_else(unknown_space)?;
        if !door.standing.allows(space_id) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "space_not_approved",
                "This galaxy does not let its players into this Shared Space.",
            ));
        }
        Ok(door)
    }

    /// Whether this character may go in once the Space is open.
    async fn admits(
        &self,
        app: &App,
        galaxy_id: &str,
        request: &VisitRequest,
    ) -> Result<(), ApiError> {
        // A Space that never ran requires nothing yet, but it is not open either.
        if let Some(required) = &self.required {
            let checked = check_entry(&self.standing.support, request.client.as_ref(), required);
            checked.map_err(|rejection| {
                ApiError::conflict(
                    "requirements_missing",
                    "This character's galaxy or client lacks something that this Shared Space \
                     requires.",
                )
                .with_details(json!(rejection))
            })?;
        }
        let Access::Guild { slug } = &self.space.access else {
            return Ok(());
        };
        let guild_id = request.origin_guild_id.clone().filter(|id| is_id(id));
        let is_member = match guild_id {
            None => false,
            Some(guild_id) => {
                let (chapters, slug) = (app.chapters.clone(), slug.clone());
                let galaxy_id = galaxy_id.to_owned();
                app.db(move |_| chapters.is_chapter(&slug, &galaxy_id, &guild_id))
                    .await?
            }
        };
        if !is_member {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "guild_members_only",
                "This Shared Space is for members of the guild that holds it.",
            ));
        }
        Ok(())
    }
}

/// Returns once the node of a creator's Space runs it, and keeps it from going to sleep before someone
/// with a token is there.
async fn wake(app: &App, space_id: &str) -> Result<(), ApiError> {
    let deadline = tokio::time::Instant::now() + WAKE_TIME;
    loop {
        let now = app.clock.now();
        // Before the look at its state: whoever puts it to sleep looks at this first.
        app.live.hosts.expect(space_id, now);
        let (live, id) = (app.live.clone(), space_id.to_owned());
        let is_ready = app
            .db(move |store| {
                let Some(space) = store.made_space(&id)?.filter(|space| space.state.is_open())
                else {
                    return Ok(Err(SpaceRefusal::NotOpen));
                };
                if !live.hosts.is_reachable(&space.node_id, now) {
                    return Ok(Err(SpaceRefusal::NotOpen));
                }
                if space.state == Lifecycle::IdleSleeping {
                    if let Some(catalogue) = live.hosts.catalogue(&space.node_id, now) {
                        let woken = store.wake_space(&id, catalogue.max_spaces)?;
                        return Ok(woken.map(|()| false));
                    }
                }
                let is_running = space.state == Lifecycle::Running;
                Ok(Ok(is_running && live.hosts.runs(&space, now)))
            })
            .await?
            .map_err(|refusal| match refusal {
                SpaceRefusal::HostingFull => hosting_full(),
                _ => not_open(),
            })?;
        if is_ready {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ApiError::conflict(
                "space_waking",
                "This Shared Space is being made ready. Try again in a few seconds.",
            ));
        }
        tokio::time::sleep(WAKE_POLL).await;
    }
}

fn issue(
    app: &App,
    galaxy_id: &str,
    space: &crate::config::SpaceConfig,
    canonical_character_id: String,
) -> Result<VisitGrant, ApiError> {
    let mut nodes = app.config.nodes.iter();
    let node = nodes
        .find(|node| node.node_id == space.node_id)
        .ok_or_else(|| StoreError(format!("`{}` has no node", space.space_id)))?;
    let key = app
        .secrets
        .visit_key(galaxy_id)
        .ok_or_else(|| StoreError(format!("`{galaxy_id}` has no visit key")))?;
    let now = app.clock.now();
    let claims = VisitTokenClaims {
        origin_galaxy_id: galaxy_id.to_owned(),
        canonical_character_id,
        space_id: space.space_id.clone(),
        issued_at_unix: now,
        expires_at_unix: now + TOKEN_SECS,
        node_audience: Some(node.node_audience.clone()),
        admission_id: Some(random_id()),
    };
    let visit_token = StubTokenIssuer::new(key.clone())
        .try_issue(&claims)
        .map_err(|error| StoreError(format!("cannot sign a visit token: {error}")))?;
    Ok(VisitGrant {
        space_id: claims.space_id,
        gateway_url: node.gateway_url.clone(),
        node_audience: node.node_audience.clone(),
        visit_token,
        expires_at_unix: claims.expires_at_unix,
    })
}

pub fn unknown_space() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "unknown_space",
        "There is no such Shared Space.",
    )
}

pub fn hosting_full() -> ApiError {
    ApiError::conflict(
        "hosting_full",
        "As many Shared Spaces are open as can be hosted at once. Try again later.",
    )
}

fn not_open() -> ApiError {
    ApiError::conflict("space_not_open", "This Shared Space is not open right now.")
}
