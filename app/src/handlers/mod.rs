//! Eigenaar: BE1. Alleen deze lijst; elke module levert zijn eigen `routes()`. Routes-tabel: SPEC §5.
//! Eigenaars per bestand: SPEC §2. Nieuwe module = afstemmen met BE1.
use crate::web::AppState;
use axum::Router;

pub mod asset_types; // BE1
pub mod assets; // BE1
pub mod audit; // BE2
pub mod auth; // BE1
pub mod dashboard; // BE2
pub mod documents; // BE3
pub mod employees; // BE2
pub mod import_export; // BE2
pub mod issues; // BE3
pub mod labels; // BE1
pub mod returns; // BE3
pub mod settings; // BE1
pub mod settings_docs; // BE3
pub mod settings_sync; // BE2

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(auth::routes())
        .merge(dashboard::routes())
        .merge(assets::routes())
        .merge(asset_types::routes())
        .merge(employees::routes())
        .merge(issues::routes())
        .merge(labels::routes())
        .merge(returns::routes())
        .merge(documents::routes())
        .merge(import_export::routes())
        .merge(settings::routes())
        .merge(settings_sync::routes())
        .merge(settings_docs::routes())
        .merge(audit::routes())
}
