//! What creators do with their Shared Spaces, and what the operator does about creators.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Deserialize;
use sg_platform_api::hosting::{
    AdminSpace, Catalogue, CreatorSpace, InvitedCreator, MySpaces, Preview, PreviewRequest,
    SpaceAccess, SpaceBuild, SpaceDraft, Takedown,
};
use sg_platform_api::{EntryLink, StoreError};

use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::{random_id, Operator, Player};
use crate::error::{ApiError, Json, Path, Query};
use crate::hosting::{all_offers, MadeSpace, Space};
use crate::live::LiveSpaces;
use crate::store::{SavedSpace, SpaceRefusal, Start, Store, MAX_SPACES};
use crate::text::is_line;
use crate::visit::{hosting_full, unknown_space};

const MAX_NAME_CHARS: usize = 60;
const MAX_BLURB_CHARS: usize = 280;
const MAX_TAKEDOWN_CHARS: usize = 500;

pub(super) fn routes(routes: Routes) -> Routes {
    const SPACES: &str = "/api/v1/me/spaces";
    const SPACE: &str = "/api/v1/me/spaces/{space_id}";
    const CREATOR: &str = "/api/v1/admin/creators/{handle}";
    const TAKEDOWN: &str = "/api/v1/admin/spaces/{space_id}/takedown";
    routes
        .get(SPACES, Caller::Player, my_spaces)
        .post(SPACES, Caller::Player, create)
        .get("/api/v1/me/spaces/offers", Caller::Player, offers)
        .post("/api/v1/me/spaces/preview", Caller::Player, preview)
        .put(SPACE, Caller::Player, edit)
        .delete(SPACE, Caller::Player, delete)
        .post("/api/v1/me/spaces/{space_id}/start", Caller::Player, start)
        .post("/api/v1/me/spaces/{space_id}/stop", Caller::Player, stop)
        .get("/api/v1/admin/creators", Caller::Operator, creators)
        .put(CREATOR, Caller::Operator, invite)
        .delete(CREATOR, Caller::Operator, uninvite)
        .get("/api/v1/admin/spaces", Caller::Operator, all_spaces)
        .put(TAKEDOWN, Caller::Operator, take_down)
        .delete(TAKEDOWN, Caller::Operator, restore)
}

// ----------------------------------------------------------------- Creators

async fn my_spaces(
    State(app): State<AppState>,
    player: Player,
) -> Result<axum::Json<MySpaces>, ApiError> {
    let (live, url, now) = reading(&app);
    let answer = app.db(move |store| {
        let made = store.made_spaces()?.into_iter();
        let own = made.filter(|space| space.account_id == player.account_id);
        Ok(MySpaces {
            invited: store.is_creator(&player.account_id)?,
            limit: MAX_SPACES,
            spaces: own
                .map(|space| shown(store, &live, &url, space, now))
                .collect::<Result<_, _>>()?,
        })
    });
    Ok(axum::Json(answer.await?))
}

#[derive(Deserialize)]
struct OffersQuery {
    /// The Space it is for, if there is one already. Only its own node counts then.
    space: Option<String>,
}

/// Everything that a Space can be made of.
async fn offers(
    State(app): State<AppState>,
    player: Player,
    Query(query): Query<OffersQuery>,
) -> Result<axum::Json<Catalogue>, ApiError> {
    only_creators(&app, &player).await?;
    let mut catalogues = app.live.hosts.catalogues(app.clock.now());
    if let Some(space_id) = query.space {
        let space = own_space(&app, &player, space_id).await?;
        catalogues.retain(|node_id, _| *node_id == space.node_id);
    }
    let offers = all_offers(&catalogues);
    if offers.scenes.is_empty() {
        return Err(no_host());
    }
    Ok(axum::Json(offers))
}

/// Which galaxies could join a Space like this. Nothing is saved.
async fn preview(
    State(app): State<AppState>,
    player: Player,
    request: Result<Json<PreviewRequest>, ApiError>,
) -> Result<axum::Json<Preview>, ApiError> {
    only_creators(&app, &player).await?;
    let Json(PreviewRequest { build, space_id }) = request?;
    let live = app.live.clone();
    let space = match space_id {
        None => None,
        Some(space_id) => Some(own_space(&app, &player, space_id).await?),
    };
    let node_id = space.as_ref().map(|space| &*space.node_id);
    let (_, catalogue) = host_for(&app, &build, node_id).await?;
    let resolved = catalogue.resolve(&build);
    let resolved = resolved.map_err(|reason| ApiError::invalid(&reason))?;
    // A Space that does not exist yet has no ID that a galaxy could have decided about.
    let space_id = space.map(|space| space.space_id).unwrap_or_default();
    let required = resolved.requirements;
    let reach = app
        .db(move |_| live.reach_of(&space_id, Some(&required)))
        .await?;
    let needed_by = resolved.needed_by.into_iter().map(|(required, needers)| {
        let needers = needers.iter().map(ToString::to_string).collect();
        (required.to_string(), needers)
    });
    Ok(axum::Json(Preview {
        reach,
        needed_by: needed_by.collect(),
    }))
}

async fn create(
    State(app): State<AppState>,
    player: Player,
    draft: Result<Json<SpaceDraft>, ApiError>,
) -> Result<impl IntoResponse, ApiError> {
    only_creators(&app, &player).await?;
    let Json(draft) = draft?;
    let (space_id, now) = (random_id(), app.clock.now());
    for (node_id, catalogue) in hosts_for(&app, &draft.build, None).await? {
        let begin = draft
            .start
            .then(|| start_with(&catalogue, &draft.build))
            .transpose()?;
        let space = saved(space_id.clone(), &player, draft.clone(), &catalogue)?;
        let created = app
            .db(move |store| store.create_space(&space, &node_id, begin.as_ref(), now))
            .await?;
        match created {
            Ok(()) => return Ok((StatusCode::CREATED, answer(&app, space_id).await?)),
            // The next node may still have room.
            Err(SpaceRefusal::HostingFull) => {}
            Err(refusal) => return Err(refused(refusal)),
        }
    }
    Err(hosting_full())
}

async fn edit(
    State(app): State<AppState>,
    player: Player,
    Path(space_id): Path<String>,
    draft: Result<Json<SpaceDraft>, ApiError>,
) -> Result<axum::Json<CreatorSpace>, ApiError> {
    let known = own_space(&app, &player, space_id.clone()).await?;
    let Json(draft) = draft?;
    let (_, catalogue) = host_for(&app, &draft.build, Some(&known.node_id)).await?;
    let begin = draft
        .start
        .then(|| start_with(&catalogue, &draft.build))
        .transpose()?;
    let space = saved(space_id.clone(), &player, draft, &catalogue)?;
    let now = app.clock.now();
    app.db(move |store| store.edit_space(&space, begin.as_ref(), now))
        .await?
        .map_err(refused)?;
    answer(&app, space_id).await
}

/// Starts a Space with what its creator saved last, again if it is open.
async fn start(
    State(app): State<AppState>,
    player: Player,
    Path(space_id): Path<String>,
) -> Result<axum::Json<CreatorSpace>, ApiError> {
    let known = own_space(&app, &player, space_id.clone()).await?;
    let (_, catalogue) = host_for(&app, &known.build, Some(&known.node_id)).await?;
    let begin = start_with(&catalogue, &known.build)?;
    let (id, now) = (space_id.clone(), app.clock.now());
    app.db(move |store| store.start_space(&id, &player.account_id, &begin, now))
        .await?
        .map_err(refused)?;
    answer(&app, space_id).await
}

async fn stop(
    State(app): State<AppState>,
    player: Player,
    Path(space_id): Path<String>,
) -> Result<axum::Json<CreatorSpace>, ApiError> {
    let (id, now) = (space_id.clone(), app.clock.now());
    app.db(move |store| store.stop_space(&id, &player.account_id, now))
        .await?
        .map_err(refused)?;
    answer(&app, space_id).await
}

async fn delete(
    State(app): State<AppState>,
    player: Player,
    Path(space_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    app.db(move |store| store.delete_space(&space_id, &player.account_id))
        .await?
        .map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------- Operator

async fn creators(
    _: Operator,
    State(app): State<AppState>,
) -> Result<axum::Json<Vec<InvitedCreator>>, ApiError> {
    Ok(axum::Json(app.db(|store| store.creators()).await?))
}

async fn invite(
    _: Operator,
    State(app): State<AppState>,
    Path(handle): Path<String>,
) -> Result<StatusCode, ApiError> {
    set_creator(&app, handle, true).await
}

/// Also stops every Space that the creator has open.
async fn uninvite(
    _: Operator,
    State(app): State<AppState>,
    Path(handle): Path<String>,
) -> Result<StatusCode, ApiError> {
    set_creator(&app, handle, false).await
}

async fn set_creator(app: &App, handle: String, invited: bool) -> Result<StatusCode, ApiError> {
    let now = app.clock.now();
    let is_account = app
        .db(move |store| store.set_creator(&handle, invited, now))
        .await?;
    if is_account {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

async fn all_spaces(
    _: Operator,
    State(app): State<AppState>,
) -> Result<axum::Json<Vec<AdminSpace>>, ApiError> {
    let (live, url, now) = reading(&app);
    let spaces = app.db(move |store| {
        let made = store.made_spaces()?.into_iter();
        made.map(|space| {
            Ok(AdminSpace {
                owner: space.owner.clone(),
                node_id: space.node_id.clone(),
                space: shown(store, &live, &url, space, now)?,
            })
        })
        .collect::<Result<_, StoreError>>()
    });
    Ok(axum::Json(spaces.await?))
}

/// No visit token is given out for the Space from now on. Its node closes it, with everyone in it,
/// when it next asks, which is within seconds.
async fn take_down(
    _: Operator,
    State(app): State<AppState>,
    Path(space_id): Path<String>,
    takedown: Result<Json<Takedown>, ApiError>,
) -> Result<StatusCode, ApiError> {
    let Json(Takedown { reason }) = takedown?;
    if reason.is_empty() || !is_line(&reason, MAX_TAKEDOWN_CHARS) {
        return Err(ApiError::invalid(
            "`reason` is one line of up to 500 characters, for the creator.",
        ));
    }
    set_takedown(&app, space_id, Some(reason)).await
}

/// Lets the creator start the Space again.
async fn restore(
    _: Operator,
    State(app): State<AppState>,
    Path(space_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    set_takedown(&app, space_id, None).await
}

async fn set_takedown(
    app: &App,
    space_id: String,
    reason: Option<String>,
) -> Result<StatusCode, ApiError> {
    let now = app.clock.now();
    let is_known = app
        .db(move |store| store.take_down(&space_id, reason.as_deref(), now))
        .await?;
    if is_known {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(unknown_space())
    }
}

// ------------------------------------------------------------------- Shared

async fn only_creators(app: &App, player: &Player) -> Result<(), ApiError> {
    let account_id = player.account_id.clone();
    if app.db(move |store| store.is_creator(&account_id)).await? {
        Ok(())
    } else {
        Err(refused(SpaceRefusal::NotInvited))
    }
}

/// A Space of this player, who may still change and run it.
async fn own_space(app: &App, player: &Player, space_id: String) -> Result<MadeSpace, ApiError> {
    let space = app.db(move |store| store.made_space(&space_id)).await?;
    let space = space.filter(|space| space.account_id == player.account_id);
    let space = space.ok_or_else(unknown_space)?;
    only_creators(app, player).await?;
    Ok(space)
}

/// Every node that can host `build`, or `node_id` alone if it can. Those that have room right now come
/// first. There is at least one.
async fn hosts_for(
    app: &App,
    build: &SpaceBuild,
    node_id: Option<&str>,
) -> Result<Vec<(String, Catalogue)>, ApiError> {
    let mut catalogues = app.live.hosts.catalogues(app.clock.now());
    catalogues.retain(|id, _| node_id.is_none_or(|node_id| node_id == id));
    let mut problem = None;
    let mut hosts = Vec::new();
    for (id, catalogue) in catalogues {
        match catalogue.resolve(build) {
            Ok(_) => hosts.push((id, catalogue)),
            Err(reason) => {
                problem.get_or_insert(reason);
            }
        }
    }
    if hosts.is_empty() {
        return Err(problem.map_or_else(no_host, |reason| ApiError::invalid(&reason)));
    }
    let awake = app.db(|store| store.awake_spaces()).await?;
    hosts.sort_by_key(|(id, catalogue)| {
        let awake = awake.get(id).copied().unwrap_or(0);
        awake >= catalogue.max_spaces
    });
    Ok(hosts)
}

/// The first of [`hosts_for`], which is where a new Space would go now.
async fn host_for(
    app: &App,
    build: &SpaceBuild,
    node_id: Option<&str>,
) -> Result<(String, Catalogue), ApiError> {
    let hosts = hosts_for(app, build, node_id).await?;
    hosts.into_iter().next().ok_or_else(no_host)
}

fn start_with(catalogue: &Catalogue, build: &SpaceBuild) -> Result<Start, ApiError> {
    Start::new(catalogue, build).map_err(|reason| ApiError::invalid(&reason))
}

/// What to keep of a draft whose build `catalogue` has.
fn saved(
    space_id: String,
    player: &Player,
    draft: SpaceDraft,
    catalogue: &Catalogue,
) -> Result<SavedSpace, ApiError> {
    if draft.name.is_empty() || !is_line(&draft.name, MAX_NAME_CHARS) {
        return Err(ApiError::invalid(
            "A name is one line of up to 60 characters.",
        ));
    }
    if !is_line(&draft.blurb, MAX_BLURB_CHARS) {
        return Err(ApiError::invalid(
            "A description is one line of up to 280 characters.",
        ));
    }
    if draft.listed && draft.access == SpaceAccess::Link {
        return Err(ApiError::invalid(
            "A Shared Space that only its link leads to cannot be listed.",
        ));
    }
    let scene = catalogue.scene(&draft.build.scene);
    let scene = scene.ok_or_else(|| ApiError::invalid("There is no such scene."))?;
    Ok(SavedSpace {
        space_id,
        account_id: player.account_id.clone(),
        name: draft.name,
        blurb: draft.blurb,
        scene_id: scene.scene_id.clone(),
        max_visitors: scene.max_visitors,
        build: draft.build,
        access: draft.access,
        listed: draft.listed,
    })
}

fn reading(app: &App) -> (std::sync::Arc<LiveSpaces>, String, u64) {
    let url = app.config.public_url.clone();
    (app.live.clone(), url, app.clock.now())
}

/// The Space as it is after something was done to it.
async fn answer(app: &App, space_id: String) -> Result<axum::Json<CreatorSpace>, ApiError> {
    let (live, url, now) = reading(app);
    let space = app
        .db(move |store| {
            let space = store.made_space(&space_id)?;
            space
                .map(|space| shown(store, &live, &url, space, now))
                .transpose()
        })
        .await?;
    Ok(axum::Json(space.ok_or_else(unknown_space)?))
}

fn shown(
    store: &dyn Store,
    live: &LiveSpaces,
    public_url: &str,
    space: MadeSpace,
    now: u64,
) -> Result<CreatorSpace, StoreError> {
    let log = store.space_log(&space.space_id)?;
    let link = EntryLink {
        platform: public_url.to_owned(),
        space_id: space.space_id.clone(),
    };
    let known = Space::from(space.clone());
    let room = live.room(&known, now).filter(|_| space.state.is_awake());
    let started = space.started.as_ref().map(|started| &started.build);
    Ok(CreatorSpace {
        needs_restart: space.state.is_open() && started != Some(&space.build),
        visitors: room.map_or(0, |room| room.visitors),
        link: link.web_url(),
        launch_uri: link.launch_uri(),
        log,
        space_id: space.space_id,
        name: space.name,
        blurb: space.blurb,
        build: space.build,
        access: space.access,
        listed: space.listed,
        state: space.state,
        problem: space.problem,
        takedown_reason: space.takedown_reason,
    })
}

fn no_host() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "no_hosting",
        "Hosting for Shared Spaces cannot be reached right now. Try again in a minute.",
    )
}

fn refused(refusal: SpaceRefusal) -> ApiError {
    let forbidden = |code, message| ApiError::new(StatusCode::FORBIDDEN, code, message);
    match refusal {
        SpaceRefusal::NotFound => unknown_space(),
        SpaceRefusal::NotInvited => forbidden(
            "not_a_creator",
            "Only invited creators can make Shared Spaces.",
        ),
        SpaceRefusal::TooMany => ApiError::conflict(
            "too_many_spaces",
            "You have 10 Shared Spaces, which is the most a creator can have. Delete one first.",
        ),
        SpaceRefusal::NotYourCommunity => ApiError::invalid(
            "A Shared Space can be opened only to a guild that you listed yourself.",
        ),
        SpaceRefusal::TakenDown => forbidden(
            "taken_down",
            "Shared Galaxies took this Shared Space down, so it cannot be changed or started.",
        ),
        SpaceRefusal::HostingFull => hosting_full(),
        SpaceRefusal::NotOpen => {
            ApiError::conflict("space_not_open", "This Shared Space is not open right now.")
        }
        SpaceRefusal::Changed => ApiError::conflict(
            "space_changed",
            "This Shared Space was changed at the same moment. Look at it again, and then start it.",
        ),
    }
}
