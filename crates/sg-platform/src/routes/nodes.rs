//! What Shared Core nodes report, and which creators' Spaces they should host.

use axum::extract::State;
use axum::http::request::Parts;
use axum::http::StatusCode;
use ed25519_dalek::VerifyingKey;
use sg_modules::ManifestRefError;
use sg_platform_api::hosting::{SyncAnswer, SyncReport};
use sg_platform_api::signed::{
    open_heartbeat, open_node_sync, parse_public_key, HeartbeatOpenError,
};
use sg_platform_api::{HeartbeatReport, NodeHeartbeat};

use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::note_speaker;
use crate::error::{ApiError, Json, Path};
use crate::live::{HeartbeatRefusal, MAX_SKEW_SECS};

/// Nodes ask this every second.
pub const SYNC_PATH: &str = "/api/v1/nodes/{node_id}/spaces";

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .post("/api/v1/nodes/{node_id}/heartbeat", Caller::Node, heartbeat)
        .post(SYNC_PATH, Caller::Node, sync)
}

async fn heartbeat(
    State(app): State<AppState>,
    Path(node_id): Path<String>,
    parts: Parts,
    report: Result<Json<HeartbeatReport>, ApiError>,
) -> Result<StatusCode, ApiError> {
    let Json(report) = report.map_err(|_| unauthorized_heartbeat())?;
    let heartbeat = verified(&app, &node_id, &report.heartbeat)?;
    note_speaker(&parts, &node_id);
    let now = app.clock.now();
    let live = app.live.clone();
    let presence_key = app.secrets.presence_key(&node_id).cloned();
    app.db(move |_| {
        let accepted = live.accept(heartbeat.clone(), now);
        if let (Ok(()), Some(key)) = (&accepted, &presence_key) {
            live.count_hosted_nights(&heartbeat, key, now)?;
        }
        Ok(accepted)
    })
    .await?
    .map_err(|refusal| match refusal {
        HeartbeatRefusal::ClockSkew => ApiError::conflict(
            "clock_skew",
            "The heartbeat is more than a minute away from the Platform's clock.",
        ),
        HeartbeatRefusal::Stale => ApiError::conflict(
            "stale_heartbeat",
            "A later heartbeat of this node has already been taken.",
        ),
        HeartbeatRefusal::Storage(error) => error.into(),
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// Takes in how a node's creator-made Spaces are doing, and answers with those that it should host. The
/// answer is for whoever holds the node's key, and the node believes it because of TLS.
async fn sync(
    State(app): State<AppState>,
    Path(node_id): Path<String>,
    parts: Parts,
    report: Result<Json<SyncReport>, ApiError>,
) -> Result<axum::Json<SyncAnswer>, ApiError> {
    let Json(report) = report.map_err(|_| unauthorized_sync())?;
    let keys = node_keys(&app, &node_id).ok_or_else(unauthorized_sync)?;
    let sync = open_node_sync(
        &report.sync,
        &keys,
        &node_id,
        &app.config.audience,
        app.config.allow_loopback_http_manifests,
    )
    .map_err(|error| match error {
        HeartbeatOpenError::Unauthenticated => unauthorized_sync(),
        HeartbeatOpenError::InvalidPayload(reason) => {
            ApiError::invalid(&format!("The node's report could not be parsed: {reason}"))
        }
        HeartbeatOpenError::InvalidManifest(error) => {
            ApiError::invalid(&format!("The node offers an asset pack with an {error}"))
        }
    })?;
    note_speaker(&parts, &node_id);
    let now = app.clock.now();
    if sync.sent_at_unix.abs_diff(now) > MAX_SKEW_SECS {
        return Err(ApiError::conflict(
            "clock_skew",
            "The node's clock is more than a minute away from the Platform's.",
        ));
    }
    let live = app.live.clone();
    let answer = app
        .db(move |store| {
            let _syncing = live.hosts.syncing();
            let Ok(has_catalogue) = live.hosts.hear(&sync, now) else {
                return Ok(None);
            };
            let catalogue = live.hosts.catalogue(&node_id, now);
            let expected = |space_id: &str| live.hosts.is_expected(space_id, now);
            let spaces = store.settle_spaces(&sync, catalogue.as_ref(), &expected, now)?;
            Ok(Some(SyncAnswer {
                spaces,
                send_catalogue: !has_catalogue,
            }))
        })
        .await?;
    answer.map(axum::Json).ok_or_else(|| {
        ApiError::conflict(
            "stale_sync",
            "A later report of this node has already been taken.",
        )
    })
}

fn unauthorized_sync() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_sync",
        "The report is not signed by this node for this Platform.",
    )
}

fn node_keys(app: &App, node_id: &str) -> Option<Vec<VerifyingKey>> {
    let mut nodes = app.config.nodes.iter();
    let node = nodes.find(|node| node.node_id == node_id)?;
    let keys = node.public_keys.iter();
    Some(keys.filter_map(|key| parse_public_key(key)).collect())
}

fn unauthorized_heartbeat() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_heartbeat",
        "The heartbeat is not signed by this node for this Platform.",
    )
}

/// The heartbeat, if a key of `node_id` signed it for that node and this Platform.
fn verified(app: &App, node_id: &str, report: &str) -> Result<NodeHeartbeat, ApiError> {
    let keys = node_keys(app, node_id).ok_or_else(unauthorized_heartbeat)?;
    let allow_loopback = app.config.allow_loopback_http_manifests;
    open_heartbeat(
        report,
        &keys,
        node_id,
        &app.config.audience,
        allow_loopback,
    )
    .map(|opened| opened.record)
    .map_err(|err| match err {
        HeartbeatOpenError::Unauthenticated => unauthorized_heartbeat(),
        HeartbeatOpenError::InvalidPayload(reason) => {
            ApiError::invalid(&format!("The heartbeat payload could not be parsed: {reason}"))
        }
        HeartbeatOpenError::InvalidManifest(ManifestRefError::InvalidUrl) => {
            if allow_loopback {
                ApiError::invalid(
                    "A stream manifest URL in the heartbeat must be an `https://` URL or a \
                     loopback `http://` URL.",
                )
            } else {
                ApiError::invalid(
                    "A stream manifest URL in the heartbeat must be an `https://` URL (set \
                     `allow_loopback_http_manifests = true` or pass \
                     `--allow-loopback-http-manifests` to allow loopback `http://`).",
                )
            }
        }
        HeartbeatOpenError::InvalidManifest(ManifestRefError::InvalidSignature) => {
            ApiError::invalid(
                "A stream manifest signature in the heartbeat must be non-empty without whitespace.",
            )
        }
    })
}
