//! Eigenaar: BE2. Dashboard: tellers, recente uitgiftes/innames, sync-status. Waarschuwingen (uit dienst met items,
//! documenten in afwachting, mislukte sync) zitten in `stats` en `sync_states`; de template toont ze.
use super::employees::{Me, glue};
use crate::web::{AppError, AppState};
use axum::{Router, extract::State, response::IntoResponse, response::Response, routing::get};
use db::users::Role;

pub fn routes() -> Router<AppState> {
    Router::new().route("/", get(index))
}

async fn index(State(st): State<AppState>, me: Me) -> Result<Response, AppError> {
    me.require(Role::Readonly)?;
    let data = serde_json::json!({
        "stats": db::issues::dashboard(&st.pool).await?,
        "recent_issues": db::issues::recent_issues(&st.pool, 10).await?,
        "recent_returns": db::issues::recent_returns(&st.pool, 10).await?,
        "sync_states": db::employees::sync_states(&st.pool).await?,
    });
    Ok(
        glue::render(&st, &me, "dashboard", "pages/dashboard.html", data)
            .await?
            .into_response(),
    )
}
