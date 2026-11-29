//! Eigenaar: BE1. Assets: lijst, zoeken, scannen, CRUD, status, eigen velden.
use crate::web::{AppError, AppState, Issuer, Reader, field, flash, is_partial, pct_encode, redirect};
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::assets::{self, Asset, AssetFilter, AssetInput, AssetStatus, FieldDef, FieldValue};
use minijinja::{Value, context, value::Serde};
use std::collections::BTreeMap;

pub const PAGE_SIZE: i64 = 50;
const STATUSES: [&str; 5] = ["available", "issued", "defective", "retired", "lost"];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/assets", get(list).post(create))
        .route("/assets/new", get(new_form))
        .route("/assets/scan", get(scan))
        .route("/assets/fields", get(fields))
        .route("/assets/{id}", get(detail).post(update))
        .route("/assets/{id}/edit", get(edit_form))
        .route("/assets/{id}/status", post(set_status))
}

type Pairs = Vec<(String, String)>;

pub fn pages(total: i64) -> i64 {
    ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1)
}
pub fn page_of(q: &Pairs) -> i64 {
    field(q, "page").parse::<i64>().unwrap_or(1).max(1)
}

fn parse_status(s: &str) -> Option<AssetStatus> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

async fn list(State(s): State<AppState>, _who: Reader, headers: HeaderMap, Query(q): Query<Pairs>) -> Result<Response, AppError> {
    let page = page_of(&q);
    let filter = AssetFilter {
        q: Some(field(&q, "q").trim().to_string()).filter(|v| !v.is_empty()),
        asset_type_id: field(&q, "asset_type_id").parse().ok(),
        status: parse_status(field(&q, "status")),
        missing_tag: false,
        limit: PAGE_SIZE,
        offset: (page - 1) * PAGE_SIZE,
    };
    let (rows, total) = assets::list(&s.pool, &filter).await?;
    let ctx = context! {
        nav => "assets", assets => Serde(&rows), total, page, pages => pages(total),
        q => filter.q.clone().unwrap_or_default(), asset_type_id => filter.asset_type_id,
        status => filter.status.map(|st| STATUSES[st as usize]).unwrap_or(""),
        types => Serde(assets::list_types(&s.pool).await?), statuses => STATUSES.to_vec(),
    };
    let tpl = if is_partial(&headers) { "pages/assets/_rows.html" } else { "pages/assets/list.html" };
    Ok(s.render(tpl, ctx)?.into_response())
}

/// Scanveld: tag, serienummer of IMEI → direct naar het asset, anders de zoeklijst.
async fn scan(State(s): State<AppState>, _who: Reader, Query(q): Query<Pairs>) -> Result<Response, AppError> {
    let code = [field(&q, "code"), field(&q, "q")]
        .into_iter()
        .find(|v| !v.trim().is_empty())
        .unwrap_or_default()
        .trim();
    Ok(match assets::find_by_code(&s.pool, code).await? {
        Some(a) => redirect(&format!("/assets/{}", a.id)),
        None => {
            let mut to = format!("/assets?q={}", pct_encode(code));
            for name in ["asset_type_id", "status"] {
                let value = field(&q, name).trim();
                if !value.is_empty() {
                    to.push_str(&format!("&{name}={}", pct_encode(value)));
                }
            }
            redirect(&to)
        }
    })
}

async fn type_fields(s: &AppState, type_id: i64, entered: &BTreeMap<String, String>) -> Result<Vec<FieldValue>, AppError> {
    Ok(assets::list_fields(&s.pool, type_id)
        .await?
        .into_iter()
        .map(|def| FieldValue { value: entered.get(&format!("field_{}", def.id)).cloned(), def })
        .collect())
}

fn entered(pairs: &Pairs) -> BTreeMap<String, String> {
    pairs.iter().filter(|(k, _)| k != "_csrf").cloned().collect()
}

async fn new_form(State(s): State<AppState>, _who: Issuer, Query(q): Query<Pairs>) -> Result<Response, AppError> {
    let types = assets::list_types(&s.pool).await?;
    let type_id = field(&q, "asset_type_id").parse().ok().or(types.first().map(|t| t.id)).unwrap_or(0);
    let values = BTreeMap::from([("asset_type_id".to_string(), type_id.to_string())]);
    let ctx = context! {
        nav => "assets", asset => Value::from(()), types => Serde(&types),
        fields => Serde(type_fields(&s, type_id, &BTreeMap::new()).await?), values => Serde(values), errors => Serde(BTreeMap::<String, String>::new()),
    };
    Ok(s.render("pages/assets/form.html", ctx)?.into_response())
}

/// htmx: eigen velden van het gekozen type (bij wisselen van type in het formulier).
async fn fields(State(s): State<AppState>, _who: Issuer, Query(q): Query<Pairs>) -> Result<Response, AppError> {
    let type_id = field(&q, "asset_type_id").parse().unwrap_or(0);
    let ctx = context! { fields => Serde(type_fields(&s, type_id, &BTreeMap::new()).await?), errors => Serde(BTreeMap::<String, String>::new()) };
    Ok(s.render("pages/assets/_fields.html", ctx)?.into_response())
}

async fn detail(State(s): State<AppState>, _who: Reader, Path(id): Path<i64>) -> Result<Response, AppError> {
    let asset = assets::get(&s.pool, id).await?;
    let ctx = context! {
        nav => "assets", asset => Serde(&asset), fields => Serde(assets::field_values(&s.pool, id).await?),
        history => Serde(assets::history(&s.pool, id).await?), statuses => STATUSES.to_vec(),
    };
    Ok(s.render("pages/assets/detail.html", ctx)?.into_response())
}

async fn edit_form(State(s): State<AppState>, _who: Issuer, Path(id): Path<i64>) -> Result<Response, AppError> {
    let asset = assets::get(&s.pool, id).await?;
    let ctx = context! {
        nav => "assets", asset => Serde(&asset), types => Serde(assets::list_types(&s.pool).await?),
        fields => Serde(assets::field_values(&s.pool, id).await?),
        values => Serde(BTreeMap::<String, String>::new()), errors => Serde(BTreeMap::<String, String>::new()),
    };
    Ok(s.render("pages/assets/form.html", ctx)?.into_response())
}

/// Formulier → `AssetInput`. Eigen velden: `field_<id>` per definitie van het gekozen type.
async fn parse_input(s: &AppState, pairs: &Pairs) -> Result<(AssetInput, Vec<FieldDef>), AppError> {
    let type_id = field(pairs, "asset_type_id").parse().unwrap_or(0);
    let defs = assets::list_fields(&s.pool, type_id).await?;
    let fields = defs
        .iter()
        .filter_map(|d| {
            let name = format!("field_{}", d.id);
            pairs.iter().rev().find(|(k, _)| *k == name).map(|(_, v)| (d.id, v.clone()))
        })
        .collect();
    let input = AssetInput {
        asset_type_id: type_id,
        brand: field(pairs, "brand").into(),
        model: field(pairs, "model").into(),
        serial_number: field(pairs, "serial_number").into(),
        imei: field(pairs, "imei").into(),
        asset_tag: field(pairs, "asset_tag").into(),
        purchase_date: field(pairs, "purchase_date").into(),
        notes: field(pairs, "notes").into(),
        fields,
    };
    Ok((input, defs))
}

/// Foutsleutel van de db → het veld in het formulier (of `_form`).
fn error_field(key: &str) -> &'static str {
    match key {
        "error.duplicate_serial" => "serial_number",
        "error.duplicate_tag" => "asset_tag",
        "error.duplicate_imei" => "imei",
        "error.invalid_date" => "purchase_date",
        "error.invalid_type" | "error.type_locked" => "asset_type_id",
        _ => "_form",
    }
}

/// 422/409: hetzelfde formulier met de ingevulde waarden en de fout bij het juiste veld.
async fn form_with_error(s: &AppState, asset: Option<&Asset>, pairs: &Pairs, e: db::Error) -> Result<Response, AppError> {
    let (status, key) = match e {
        db::Error::Conflict(k) => (StatusCode::CONFLICT, k),
        db::Error::Invalid(k) => (StatusCode::UNPROCESSABLE_ENTITY, k),
        other => return Err(other.into()),
    };
    let values = entered(pairs);
    let type_id = values.get("asset_type_id").and_then(|v| v.parse().ok()).unwrap_or(0);
    let ctx = context! {
        nav => "assets", asset => asset.map(Serde), types => Serde(assets::list_types(&s.pool).await?),
        fields => Serde(type_fields(s, type_id, &values).await?),
        errors => Serde(BTreeMap::from([(error_field(&key).to_string(), key)])), values => Serde(values),
    };
    Ok((status, s.render("pages/assets/form.html", ctx)?).into_response())
}

async fn create(State(s): State<AppState>, who: Issuer, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    let (input, _) = parse_input(&s, &f).await?;
    match assets::create(&s.pool, &who.actor(), &input).await {
        Ok(id) => Ok(flash(redirect(&format!("/assets/{id}")), "ok", "common.saved", &[])),
        Err(e) => form_with_error(&s, None, &f, e).await,
    }
}

async fn update(State(s): State<AppState>, who: Issuer, Path(id): Path<i64>, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    let asset = assets::get(&s.pool, id).await?;
    let (input, _) = parse_input(&s, &f).await?;
    match assets::update(&s.pool, &who.actor(), id, &input).await {
        Ok(()) => Ok(flash(redirect(&format!("/assets/{id}")), "ok", "common.saved", &[])),
        Err(e) => form_with_error(&s, Some(&asset), &f, e).await,
    }
}

async fn set_status(State(s): State<AppState>, who: Issuer, Path(id): Path<i64>, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    let to = format!("/assets/{id}");
    let Some(status) = parse_status(field(&f, "status")) else {
        return Ok(flash(redirect(&to), "error", "error.invalid_status", &[]));
    };
    Ok(match assets::set_status(&s.pool, &who.actor(), id, status).await {
        Ok(()) => flash(redirect(&to), "ok", "common.saved", &[]),
        Err(db::Error::Invalid(k) | db::Error::Conflict(k)) => flash(redirect(&to), "error", &k, &[]),
        Err(e) => return Err(e.into()),
    })
}
