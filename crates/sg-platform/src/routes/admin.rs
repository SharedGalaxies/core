//! The operator's answer to abuse reports.

use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;

use super::{Caller, Routes};
use crate::app::AppState;
use crate::auth::Operator;
use crate::error::{ApiError, Json};
use crate::store::HiddenKind;

pub(super) fn routes(routes: Routes) -> Routes {
    routes.post("/api/v1/admin/hidden", Caller::Operator, set_hidden)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetHidden {
    kind: HiddenKind,
    /// A passport's handle, or the ID of a listing, story or event.
    id: String,
    hidden: bool,
}

/// Takes one thing out of every public read, or puts it back. It bans nobody.
async fn set_hidden(
    _: Operator,
    State(app): State<AppState>,
    Json(SetHidden { kind, id, hidden }): Json<SetHidden>,
) -> Result<StatusCode, ApiError> {
    app.db(move |store| store.set_hidden(kind, &id, hidden))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
