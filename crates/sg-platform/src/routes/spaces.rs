//! The list of Shared Spaces, their dates and visit tokens.

use std::collections::BTreeMap;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sg_platform_api::{
    Access, ChapterDirectory, EntryLink, SpaceReach, SpaceRow, StoreError, VisitRequest,
};
use sha2::{Digest, Sha256};

use super::communities::{invalid_cursor, paged_json, parse_limit};
use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::{random_id, OriginGalaxy, Player, Reader};
use crate::calendar::{ics_response, is_showable, render_ics, CalendarEvent, NOT_SHOWABLE};
use crate::config::Config;
use crate::error::{ApiError, Json, Path, Query};
use crate::feed::{decode_cursor, encode_cursor};
use crate::hosting::Space;
use crate::live::{list_position, DateRefusal, NewDate, SpaceDate};
use crate::store::Store;
use crate::tags;
use crate::visit::{grant, unknown_space};

const HOUR: u64 = 60 * 60;
const MAX_DATE_SECS: u64 = 12 * HOUR;
/// How long ago a date that is added may have begun, for a night that starts right now.
const LATE_SECS: u64 = 5 * 60;
/// How long a galaxy's answer about a character's guild shows its player what the guild's Shared
/// Space needs. Nothing tells the Platform when the character leaves the guild.
const GUILD_CONFIRMED_SECS: u64 = HOUR;

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .get("/api/v1/spaces", Caller::Anyone, list)
        .get("/api/v1/spaces/{space_id}", Caller::Anyone, detail)
        .get("/api/v1/spaces/{space_id}/galaxies", Caller::Reader, reach)
        .get(
            "/api/v1/origin/terminal/spaces",
            Caller::OriginGalaxy,
            terminal_list,
        )
        .get(
            "/api/v1/spaces/{space_id}/next.ics",
            Caller::Anyone,
            next_ics,
        )
        .get(
            "/api/v1/spaces/{space_id}/entry-link",
            Caller::Anyone,
            entry_link,
        )
        .post("/api/v1/spaces/{space_id}/events", Caller::Player, add_date)
        .delete(
            "/api/v1/spaces/{space_id}/events/{event_id}",
            Caller::Player,
            cancel_date,
        )
        .post(
            "/api/v1/spaces/{space_id}/visit-token",
            Caller::OriginGalaxy,
            visit_token,
        )
}

/// Where a list of Shared Spaces is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ListedOn {
    /// The Spaces that the operator lists there.
    #[default]
    Website,
    /// A picture of a terminal on `galaxy`, with those of its Spaces that everyone may see. The
    /// galaxy itself gets them all from [`terminal_list`].
    Terminal,
}

#[derive(Deserialize)]
struct ListQuery {
    /// Whose way in to describe.
    galaxy: Option<String>,
    #[serde(default)]
    on: ListedOn,
    tag: Option<String>,
    limit: Option<u32>,
    before: Option<String>,
}

/// Which part of a list to answer with.
#[derive(Deserialize)]
struct PageQuery {
    tag: Option<String>,
    limit: Option<u32>,
    before: Option<String>,
}

fn known_galaxy(app: &App, galaxy: Option<&String>) -> Result<(), ApiError> {
    if galaxy.is_some_and(|id| app.config.galaxy(id).is_none()) {
        return Err(ApiError::invalid("There is no such galaxy."));
    }
    Ok(())
}

/// Every Shared Space of a list, as `galaxy` sees it and anyone may.
pub(super) async fn rows(
    app: &App,
    on: ListedOn,
    galaxy: Option<String>,
) -> Result<Vec<SpaceRow>, ApiError> {
    known_galaxy(app, galaxy.as_ref())?;
    let (spaces, now) = (app.spaces.clone(), app.clock.now());
    match (on, galaxy) {
        (ListedOn::Website, galaxy) => app.db(move |_| spaces.rows(galaxy.as_deref(), now)).await,
        (ListedOn::Terminal, Some(galaxy)) => {
            app.db(move |_| spaces.terminal_preview(&galaxy, now)).await
        }
        (ListedOn::Terminal, None) => Err(ApiError::invalid("A terminal is on some `galaxy`.")),
    }
}

async fn list(
    State(app): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Response, ApiError> {
    let page = PageQuery {
        tag: query.tag,
        limit: query.limit,
        before: query.before,
    };
    parse_limit(page.limit)?;
    let rows = rows(&app, query.on, query.galaxy).await?;
    answer_page(&app, rows, page)
}

/// What the terminals of the galaxy that asks show, on the website or not.
async fn terminal_list(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Query(page): Query<PageQuery>,
) -> Result<Response, ApiError> {
    let (spaces, now) = (app.spaces.clone(), app.clock.now());
    let rows = app
        .db(move |_| spaces.terminal_rows(&galaxy_id, now))
        .await?;
    answer_page(&app, rows, page)
}

fn answer_page(app: &App, mut rows: Vec<SpaceRow>, query: PageQuery) -> Result<Response, ApiError> {
    let limit = parse_limit(query.limit)? as usize;
    let mut walk = Walk::new(&rows);
    if let Some(raw) = query.before.as_deref().filter(|raw| !raw.is_empty()) {
        walk.resume(raw).ok_or_else(invalid_cursor)?;
    }
    if let Some(tag) = query.tag.as_deref().filter(|tag| !tag.is_empty()) {
        let network_tags = tags::network_tags();
        let id_of = |raw: &str| tags::resolve_filter(raw, &app.config, &network_tags);
        let wanted = id_of(tag);
        rows.retain(|row| {
            let space = app.live.space(&row.space_id);
            space.is_some_and(|space| space.tags.iter().any(|tag| id_of(tag) == wanted))
        });
    }
    rows.retain(|row| !walk.has_shown(&row.space_id));
    // By status, then as the configuration lists them.
    let configured: BTreeMap<&str, usize> = (app.config.spaces.iter().enumerate())
        .map(|(at, space)| (&*space.space_id, at))
        .collect();
    rows.sort_by_cached_key(|row| {
        let at = configured.get(&*row.space_id).copied();
        (
            list_position(&row.status),
            at.unwrap_or(usize::MAX),
            row.space_id.clone(),
        )
    });
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    for row in &rows {
        walk.show(&row.space_id);
    }
    Ok(paged_json(rows, has_more.then(|| walk.encode())))
}

/// Which Shared Spaces the pages up to here had. They open and close between two pages and move in
/// the list as they do, so no place in it could say which are still to come.
struct Walk(BTreeMap<String, bool>);

impl Walk {
    fn new(rows: &[SpaceRow]) -> Self {
        Self(rows.iter().map(|r| (r.space_id.clone(), false)).collect())
    }

    fn has_shown(&self, space_id: &str) -> bool {
        self.0.get(space_id).copied().unwrap_or(false)
    }

    fn show(&mut self, space_id: &str) {
        if let Some(shown) = self.0.get_mut(space_id) {
            *shown = true;
        }
    }

    /// A digest of all IDs, then a digit for each in their order.
    fn encode(&self) -> String {
        let shown: String = self
            .0
            .values()
            .map(|&shown| if shown { '1' } else { '0' })
            .collect();
        encode_cursor("p", format!("{}:{shown}", self.digest()))
    }

    /// `None` if the cursor is not one of this list, or of other Shared Spaces than there are now.
    fn resume(&mut self, raw: &str) -> Option<()> {
        let key = decode_cursor("p", raw)?;
        let (digest, shown) = key.split_once(':')?;
        if digest != self.digest() || shown.len() != self.0.len() {
            return None;
        }
        for (known, digit) in self.0.values_mut().zip(shown.bytes()) {
            *known = match digit {
                b'0' => false,
                b'1' => true,
                _ => return None,
            };
        }
        Some(())
    }

    fn digest(&self) -> String {
        let mut ids = Sha256::new();
        for space_id in self.0.keys() {
            ids.update(space_id);
            ids.update([0]);
        }
        let digest = ids.finalize();
        digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

#[derive(Deserialize)]
struct DetailQuery {
    /// Whose way in to describe.
    galaxy: Option<String>,
}

#[derive(Serialize)]
struct Detail {
    #[serde(flatten)]
    row: SpaceRow,
    /// The running date and those to come, earliest first.
    dates: Vec<SpaceDate>,
}

async fn detail(
    State(app): State<AppState>,
    Path(space_id): Path<String>,
    Query(query): Query<DetailQuery>,
) -> Result<axum::Json<Detail>, ApiError> {
    known_galaxy(&app, query.galaxy.as_ref())?;
    let (spaces, now) = (app.spaces.clone(), app.clock.now());
    let (row, dates) = app
        .db(move |store| {
            let row = spaces.row(&space_id, query.galaxy.as_deref(), now)?;
            let mut dates = store.dates(now)?;
            dates.retain(|date| date.space_id == space_id);
            Ok((row, dates))
        })
        .await?;
    let row = row.ok_or_else(unknown_space)?;
    Ok(axum::Json(Detail { row, dates }))
}

/// What the Space requires, and what each galaxy lacks before its players can enter. To whoever may
/// not know that, the Space is one that does not exist.
async fn reach(
    State(app): State<AppState>,
    reader: Reader,
    Path(space_id): Path<String>,
) -> Result<axum::Json<SpaceReach>, ApiError> {
    let (live, chapters, now) = (app.live.clone(), app.chapters.clone(), app.clock.now());
    let config = app.config.clone();
    let reach = app
        .db(move |store| {
            let Some(space) = live.find(&space_id)? else {
                return Ok(None);
            };
            if !may_look_into(store, &*chapters, &config, &space, &reader, now)? {
                return Ok(None);
            }
            live.reach(&space, now).map(Some)
        })
        .await?;
    Ok(axum::Json(reach.ok_or_else(unknown_space)?))
}

/// Whether `reader` may see what the Space requires and how the galaxies decided about it.
fn may_look_into(
    store: &dyn Store,
    chapters: &dyn ChapterDirectory,
    config: &Config,
    space: &Space,
    reader: &Reader,
    now: u64,
) -> Result<bool, StoreError> {
    if space.is_public() {
        return Ok(true);
    }
    let player = match reader {
        Reader::Operator => return Ok(true),
        Reader::Stranger => return Ok(false),
        Reader::Player(player) => player,
    };
    let made = space.made.as_ref();
    if made.is_some_and(|made| made.account_id == player.account_id) {
        return Ok(true);
    }
    // The handle alone does not make a scheduler, since it can have changed hands.
    if space.schedulers.contains(&player.handle) && store.is_scheduler(&player.account_id)? {
        return Ok(true);
    }
    let Access::Guild { slug } = &space.access else {
        return Ok(false);
    };
    let confirmed_after = now.saturating_sub(GUILD_CONFIRMED_SECS);
    for (galaxy_id, guild_id) in store.own_guilds(&player.account_id, confirmed_after)? {
        // A galaxy that is closed vouches for nobody.
        let open = config.galaxy(&galaxy_id).is_some_and(|g| g.is_open());
        if open && chapters.is_chapter(slug, &galaxy_id, &guild_id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Serialize)]
struct Links {
    /// A page of the Platform.
    link: String,
    /// For a launcher or the character select screen.
    launch_uri: String,
}

/// The links that lead into a Shared Space. They let nobody in who could not enter without them.
async fn entry_link(
    State(app): State<AppState>,
    Path(space_id): Path<String>,
) -> Result<axum::Json<Links>, ApiError> {
    let (spaces, id, now) = (app.spaces.clone(), space_id.clone(), app.clock.now());
    let row = app.db(move |_| spaces.row(&id, None, now)).await?;
    row.ok_or_else(unknown_space)?;
    let link = EntryLink {
        platform: app.config.public_url.clone(),
        space_id,
    };
    Ok(axum::Json(Links {
        link: link.web_url(),
        launch_uri: link.launch_uri(),
    }))
}

async fn next_ics(
    State(app): State<AppState>,
    Path(space_id): Path<String>,
) -> Result<Response, ApiError> {
    let space = app.live.space(&space_id).ok_or_else(unknown_space)?;
    let now = app.clock.now();
    let mut dates = app.db(move |store| store.dates(now)).await?;
    dates.retain(|date| date.space_id == space_id);
    let next = dates.into_iter().next().ok_or_else(ApiError::not_found)?;
    let event = CalendarEvent {
        uid: format!("space-{}-{}@sharedgalaxies", space.space_id, next.event_id),
        summary: space.name.clone(),
        description: space.blurb.clone(),
        starts_at_unix: next.starts_at_unix,
        ends_at_unix: next.ends_at_unix,
        dtstamp_unix: now,
        url: Some(format!("{}/spaces", app.config.public_url)),
    };
    Ok(ics_response(render_ics(&event)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct When {
    starts_at_unix: u64,
    ends_at_unix: u64,
}

async fn add_date(
    State(app): State<AppState>,
    player: Player,
    Path(space_id): Path<String>,
    when: Result<Json<When>, ApiError>,
) -> Result<impl IntoResponse, ApiError> {
    let space = app.live.space(&space_id).ok_or_else(unknown_space)?;
    let not_a_scheduler = || {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "not_a_scheduler",
            "Only its schedulers add dates to this Shared Space.",
        )
    };
    if !space.schedulers.contains(&player.handle) {
        return Err(not_a_scheduler());
    }
    let Json(when) = when?;
    let now = app.clock.now();
    if when.ends_at_unix <= when.starts_at_unix
        || when.ends_at_unix - when.starts_at_unix > MAX_DATE_SECS
    {
        return Err(ApiError::invalid(
            "A date ends after it starts, and lasts up to 12 hours.",
        ));
    }
    if !is_showable(when.starts_at_unix) || !is_showable(when.ends_at_unix) {
        return Err(ApiError::invalid(NOT_SHOWABLE));
    }
    if when.ends_at_unix <= now || when.starts_at_unix < now.saturating_sub(LATE_SECS) {
        return Err(ApiError::invalid("A date cannot be in the past."));
    }
    let new = NewDate {
        event_id: random_id(),
        space_id,
        account_id: player.account_id,
        starts_at_unix: when.starts_at_unix,
        ends_at_unix: when.ends_at_unix,
    };
    let date = SpaceDate {
        event_id: new.event_id.clone(),
        space_id: new.space_id.clone(),
        starts_at_unix: new.starts_at_unix,
        ends_at_unix: new.ends_at_unix,
    };
    app.db(move |store| store.add_date(&new, now))
        .await?
        .map_err(|refusal| match refusal {
            DateRefusal::NotAScheduler => not_a_scheduler(),
            DateRefusal::Overlaps => ApiError::conflict(
                "dates_overlap",
                "This Shared Space already has a date at that time.",
            ),
            DateRefusal::TooMany => ApiError::conflict(
                "too_many_dates",
                "This Shared Space has 12 dates ahead, which is the most it can have.",
            ),
        })?;
    Ok((StatusCode::CREATED, axum::Json(date)))
}

async fn cancel_date(
    State(app): State<AppState>,
    player: Player,
    Path((space_id, event_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let now = app.clock.now();
    let cancelled = app
        .db(move |store| store.cancel_date(&space_id, &event_id, &player.account_id, now))
        .await?;
    if cancelled {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

async fn visit_token(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Path(space_id): Path<String>,
    request: Result<Json<VisitRequest>, ApiError>,
) -> Result<impl IntoResponse, ApiError> {
    let request = request.map(|Json(request)| request);
    let grant = grant(&app, &galaxy_id, &space_id, request).await?;
    Ok((StatusCode::CREATED, axum::Json(grant)))
}
