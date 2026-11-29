//! Eigenaar: BE1. Assettypes en eigen velden (alleen beheerders).
use crate::web::{Admin, AppError, AppState, field, flash, is_partial, redirect};
use axum::{
    Form, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::assets::{self, FieldDefInput, FieldKind};
use minijinja::{Value, context, value::Serde};
use std::collections::BTreeMap;

const KINDS: [&str; 5] = ["text", "number", "date", "bool", "select"];
type Pairs = Vec<(String, String)>;
type Errors = BTreeMap<String, String>;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/asset-types", get(list).post(create))
        .route("/asset-types/{id}", get(detail).post(rename))
        .route("/asset-types/{id}/delete", post(delete))
        .route("/asset-types/{id}/fields", post(create_field))
        .route("/asset-types/{id}/fields/{field_id}", post(update_field))
        .route("/asset-types/{id}/fields/{field_id}/delete", post(delete_field))
}

fn errors_for(key: &str, field_name: &str) -> Errors {
    let f = match key {
        "error.duplicate_name" | "error.name_required" => "name",
        "error.field_key" | "error.duplicate_key" | "error.options_required" => "label",
        _ => "_form",
    };
    BTreeMap::from([(if field_name.is_empty() { f } else { field_name }.to_string(), key.to_string())])
}

fn split(e: db::Error) -> Result<(StatusCode, String), AppError> {
    match e {
        db::Error::Conflict(k) => Ok((StatusCode::CONFLICT, k)),
        db::Error::Invalid(k) => Ok((StatusCode::UNPROCESSABLE_ENTITY, k)),
        other => Err(other.into()),
    }
}

async fn list_page(s: &AppState, status: StatusCode, errors: Errors) -> Result<Response, AppError> {
    let ctx = context! { nav => "settings", types => Serde(assets::list_types(&s.pool).await?), errors => Serde(errors) };
    Ok((status, s.render("pages/asset_types/list.html", ctx)?).into_response())
}
async fn list(State(s): State<AppState>, _who: Admin) -> Result<Response, AppError> {
    list_page(&s, StatusCode::OK, Errors::new()).await
}
async fn create(State(s): State<AppState>, who: Admin, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    match assets::create_type(&s.pool, &who.actor(), field(&f, "name")).await {
        Ok(id) => Ok(flash(redirect(&format!("/asset-types/{id}")), "ok", "common.saved", &[])),
        Err(e) => {
            let (status, key) = split(e)?;
            list_page(&s, status, errors_for(&key, "name")).await
        }
    }
}

/// Context met sleutel `type` (een Rust-sleutelwoord, dus geen `context!`).
async fn type_ctx(s: &AppState, id: i64, errors: Errors) -> Result<Value, AppError> {
    Ok(Value::from_pairs([
        ("nav", Value::from("settings")),
        ("type", Value::from(Serde(assets::get_type(&s.pool, id).await?))),
        ("fields", Value::from(Serde(assets::list_fields(&s.pool, id).await?))),
        ("kinds", Value::from_iter(KINDS)),
        ("errors", Value::from(Serde(errors))),
    ]))
}

async fn detail_page(s: &AppState, id: i64, status: StatusCode, errors: Errors) -> Result<Response, AppError> {
    let ctx = type_ctx(s, id, errors).await?;
    Ok((status, s.render("pages/asset_types/detail.html", ctx)?).into_response())
}
async fn detail(State(s): State<AppState>, _who: Admin, Path(id): Path<i64>) -> Result<Response, AppError> {
    detail_page(&s, id, StatusCode::OK, Errors::new()).await
}
async fn rename(State(s): State<AppState>, who: Admin, Path(id): Path<i64>, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    match assets::rename_type(&s.pool, &who.actor(), id, field(&f, "name")).await {
        Ok(()) => Ok(flash(redirect(&format!("/asset-types/{id}")), "ok", "common.saved", &[])),
        Err(e) => {
            let (status, key) = split(e)?;
            detail_page(&s, id, status, errors_for(&key, "name")).await
        }
    }
}
async fn delete(State(s): State<AppState>, who: Admin, Path(id): Path<i64>) -> Result<Response, AppError> {
    Ok(match assets::delete_type(&s.pool, &who.actor(), id).await {
        Ok(()) => flash(redirect("/asset-types"), "ok", "common.saved", &[]),
        Err(db::Error::Conflict(k) | db::Error::Invalid(k)) => flash(redirect(&format!("/asset-types/{id}")), "error", &k, &[]),
        Err(e) => return Err(e.into()),
    })
}

/// "Lengte (m)" → "lengte_m": sleutel van een eigen veld (a-z, 0-9, _; begint met een letter).
fn slug(label: &str) -> String {
    let mut s = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('_') && !s.is_empty() {
            s.push('_');
        }
    }
    let s = s.trim_end_matches('_').to_string();
    if s.chars().next().is_some_and(|c| c.is_ascii_lowercase()) { s } else { format!("field_{s}").trim_end_matches('_').to_string() }
}

fn field_input(f: &Pairs, key: String, sort_order: i64) -> FieldDefInput {
    let kind = serde_json::from_value(serde_json::Value::String(field(f, "kind").into())).unwrap_or(FieldKind::Text);
    FieldDefInput {
        key,
        label: field(f, "label").into(),
        kind,
        options: field(f, "options").into(),
        required: !field(f, "required").is_empty() && field(f, "required") != "0",
        sort_order,
    }
}

/// Fragment (htmx) of terug naar de detailpagina (zonder JS).
async fn field_list(s: &AppState, headers: &HeaderMap, id: i64, errors: Errors) -> Result<Response, AppError> {
    if !is_partial(headers) {
        let status = if errors.is_empty() { StatusCode::OK } else { StatusCode::UNPROCESSABLE_ENTITY };
        return if errors.is_empty() { Ok(redirect(&format!("/asset-types/{id}"))) } else { detail_page(s, id, status, errors).await };
    }
    let ctx = type_ctx(s, id, errors).await?;
    Ok(s.render("pages/asset_types/_field_list.html", ctx)?.into_response())
}

async fn create_field(
    State(s): State<AppState>,
    who: Admin,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    // Het formulier heeft geen sleutelveld: afleiden uit het label, bij een botsing een volgnummer erachter.
    let base = field(&f, "key").trim().to_string();
    let base = if base.is_empty() { slug(field(&f, "label")) } else { base };
    let sort = assets::list_fields(&s.pool, id).await?.iter().map(|d| d.sort_order).max().map_or(0, |m| m + 1);
    let mut errors = Errors::new();
    for n in 0..20 {
        let key = if n == 0 { base.clone() } else { format!("{base}_{}", n + 1) };
        match assets::create_field(&s.pool, &who.actor(), id, &field_input(&f, key, sort)).await {
            Ok(_) => {
                errors.clear();
                break;
            }
            Err(db::Error::Conflict(k)) if k == "error.duplicate_key" && field(&f, "key").is_empty() => continue,
            Err(e) => {
                let (_, key) = split(e)?;
                errors = errors_for(&key, "");
                break;
            }
        }
    }
    field_list(&s, &headers, id, errors).await
}

async fn update_field(
    State(s): State<AppState>,
    who: Admin,
    headers: HeaderMap,
    Path((id, field_id)): Path<(i64, i64)>,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    let old = assets::list_fields(&s.pool, id).await?.into_iter().find(|d| d.id == field_id).ok_or(AppError::NotFound)?;
    let key = if field(&f, "key").is_empty() { old.key.clone() } else { field(&f, "key").to_string() };
    let errors = match assets::update_field(&s.pool, &who.actor(), field_id, &field_input(&f, key, old.sort_order)).await {
        Ok(()) => Errors::new(),
        Err(e) => errors_for(&split(e)?.1, ""),
    };
    field_list(&s, &headers, id, errors).await
}

async fn delete_field(
    State(s): State<AppState>,
    who: Admin,
    headers: HeaderMap,
    Path((id, field_id)): Path<(i64, i64)>,
) -> Result<Response, AppError> {
    // Een veld van een ander type mag je niet via dit pad verwijderen.
    if !assets::list_fields(&s.pool, id).await?.iter().any(|d| d.id == field_id) {
        return Err(AppError::NotFound);
    }
    assets::delete_field(&s.pool, &who.actor(), field_id).await?;
    field_list(&s, &headers, id, Errors::new()).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn slugs() {
        assert_eq!(super::slug("Lengte (m)"), "lengte_m");
        assert_eq!(super::slug("Aantal roeiers"), "aantal_roeiers");
        assert_eq!(super::slug("2e kleur"), "field_2e_kleur");
        assert_eq!(super::slug("!!!"), "field");
    }
}
