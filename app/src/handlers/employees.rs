//! Eigenaar: BE2. Medewerkers: lijst, picker, detail, uit dienst, handmatig, sync-knop.
use crate::web::{AppError, AppState};
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use db::{employees::Show, users::Role};
use serde::Deserialize;
use std::collections::HashMap;

pub use glue::{Me, is_partial};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/employees", get(list).post(create))
        .route("/employees/new", get(new_form))
        .route("/employees/search", get(search))
        .route("/employees/gone", get(gone))
        .route("/employees/sync", post(sync_now))
        .route("/employees/{id}", get(detail))
}

pub const PAGE_SIZE: i64 = 50;

/// Gedeelde hulpjes van de BE2-handlers, bovenop BE1's `web.rs` (Session, render met globale context, flash).
pub mod glue {
    use crate::web::{AppError, AppState};
    use axum::response::Html;

    pub use crate::web::{Session as Me, is_partial};

    /// Taal van de UI voor teksten die de handler zelf vertaalt: gebruiker → installatie → en.
    pub async fn lang(state: &AppState, me: &Me) -> String {
        if let Some(l) = me.user.lang.as_deref().filter(|l| state.i18n.has_lang(l)) {
            return l.to_string();
        }
        match db::settings::get(&state.pool, "ui.default_lang").await {
            Ok(Some(l)) if state.i18n.has_lang(&l) => l,
            _ => crate::i18n::DEFAULT_LANG.to_string(),
        }
    }

    /// Rendert `name`; `data` is een JSON-object, de globale context (lang, user, csrf, ...) vult `AppState::render` aan.
    pub async fn render(
        state: &AppState,
        _me: &Me,
        nav: &str,
        name: &str,
        data: serde_json::Value,
    ) -> Result<Html<String>, AppError> {
        let mut data = data;
        if let Some(o) = data.as_object_mut() {
            o.insert("nav".into(), nav.into());
        }
        state.render(name, minijinja::Value::from(minijinja::value::Serde(&data)))
    }
}

/// Formulier als lijst velden (laatste waarde wint); zo hoeven we geen struct per formulier.
pub fn form_map(f: Vec<(String, String)>) -> HashMap<String, String> {
    f.into_iter().collect()
}

pub fn pages(total: i64) -> i64 {
    ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1)
}

/// Alleen een eigen, relatief pad: geen `//host`, geen `javascript:`.
fn safe_next(next: Option<&str>, default: &str) -> String {
    match next {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && !n.contains('\\')
                && !n.chars().any(char::is_control) =>
        {
            n.to_string()
        }
        _ => default.to_string(),
    }
}

#[derive(Deserialize)]
struct ListQ {
    q: Option<String>,
    show: Option<String>,
    page: Option<i64>,
}

fn clean(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

async fn list(
    State(st): State<AppState>,
    me: Me,
    headers: HeaderMap,
    Query(p): Query<ListQ>,
) -> Result<Response, AppError> {
    me.require(Role::Readonly)?;
    let (show, show_str) = match p.show.as_deref() {
        Some("gone") => (Show::Gone, "gone"),
        Some("all") => (Show::All, "all"),
        _ => (Show::Active, "active"),
    };
    let page = p.page.unwrap_or(1).max(1);
    let q = clean(&p.q);
    let (employees, total) =
        db::employees::list(&st.pool, q, show, PAGE_SIZE, (page - 1) * PAGE_SIZE).await?;
    let tpl = if is_partial(&headers) {
        "pages/employees/_rows.html"
    } else {
        "pages/employees/list.html"
    };
    let data = serde_json::json!({
        "employees": employees, "total": total, "page": page, "pages": pages(total),
        "q": q.unwrap_or(""), "show": show_str,
        "sync_states": db::employees::sync_states(&st.pool).await?,
    });
    Ok(glue::render(&st, &me, "employees", tpl, data)
        .await?
        .into_response())
}

#[derive(Deserialize)]
struct SearchQ {
    q: Option<String>,
    next: Option<String>,
}

/// Picker (htmx-fragment) voor uitgifte en inname. Bij inname ook uit-dienst-medewerkers (die leveren hun items in).
async fn search(
    State(st): State<AppState>,
    me: Me,
    Query(p): Query<SearchQ>,
) -> Result<Response, AppError> {
    me.require(Role::Issuer)?;
    let next = safe_next(p.next.as_deref(), "/issue/items");
    let show = if next.starts_with("/return") {
        Show::All
    } else {
        Show::Active
    };
    let q = clean(&p.q);
    // Zonder zoekterm geen lijst: een picker met alle medewerkers is nutteloos en traag.
    let employees = match q {
        Some(_) => db::employees::list(&st.pool, q, show, 10, 0).await?.0,
        None => vec![],
    };
    let data = serde_json::json!({ "employees": employees, "q": q.unwrap_or(""), "next": next });
    Ok(
        glue::render(&st, &me, "issue", "pages/employees/_picker.html", data)
            .await?
            .into_response(),
    )
}

async fn gone(State(st): State<AppState>, me: Me) -> Result<Response, AppError> {
    me.require(Role::Readonly)?;
    let data = serde_json::json!({ "employees": db::employees::gone_with_items(&st.pool).await? });
    Ok(
        glue::render(&st, &me, "employees", "pages/employees/gone.html", data)
            .await?
            .into_response(),
    )
}

async fn new_form(State(st): State<AppState>, me: Me) -> Result<Response, AppError> {
    me.require(Role::Issuer)?;
    let data = serde_json::json!({ "values": {}, "errors": {} });
    Ok(
        glue::render(&st, &me, "employees", "pages/employees/form.html", data)
            .await?
            .into_response(),
    )
}

/// Handmatig toevoegen (mensen die niet in AD/Entra staan).
async fn create(
    State(st): State<AppState>,
    me: Me,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    me.require(Role::Issuer)?;
    let f = form_map(f);
    let v = |k: &str| f.get(k).map(|s| s.trim().to_string()).unwrap_or_default();
    let (name, email, dept, number) =
        (v("name"), v("email"), v("department"), v("employee_number"));
    let mut errors = serde_json::Map::new();
    if name.is_empty() || name.chars().count() > 200 {
        errors.insert("name".into(), "error.required".into());
    }
    // ponytail: lichte e-mailcontrole (één @, niet aan de rand); echte validatie doet de mailserver.
    if !email.is_empty()
        && !(email.len() <= 254
            && email.matches('@').count() == 1
            && !email.starts_with('@')
            && !email.ends_with('@'))
    {
        errors.insert("email".into(), "error.invalid".into());
    }
    if dept.chars().count() > 200 || number.chars().count() > 64 {
        errors.insert("department".into(), "error.invalid".into());
    }
    let opt = |s: &str| {
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    };
    let mut status = StatusCode::UNPROCESSABLE_ENTITY;
    if errors.is_empty() {
        match db::employees::create_manual(
            &st.pool,
            &me.actor(),
            &name,
            opt(&email).as_deref(),
            opt(&dept).as_deref(),
            opt(&number).as_deref(),
        )
        .await
        {
            Ok(id) => return Ok(Redirect::to(&format!("/employees/{id}")).into_response()),
            Err(db::Error::Conflict(k)) => {
                status = StatusCode::CONFLICT;
                errors.insert("name".into(), k.into());
            }
            Err(db::Error::Invalid(k)) => {
                errors.insert("name".into(), k.into());
            }
            Err(e) => return Err(e.into()),
        }
    }
    let data = serde_json::json!({
        "values": { "name": name, "email": email, "department": dept, "employee_number": number },
        "errors": errors,
    });
    let page = glue::render(&st, &me, "employees", "pages/employees/form.html", data).await?;
    Ok((status, page).into_response())
}

async fn detail(
    State(st): State<AppState>,
    me: Me,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    me.require(Role::Readonly)?;
    let employee = db::employees::get(&st.pool, id).await?;
    let docs = db::documents::DocumentFilter {
        employee_id: Some(id),
        limit: 100,
        ..Default::default()
    };
    let data = serde_json::json!({
        "employee": employee,
        "open_items": db::issues::open_items(&st.pool, id).await?,
        "history": db::issues::employee_history(&st.pool, id).await?,
        "documents": db::documents::list(&st.pool, &docs).await?.0,
    });
    Ok(
        glue::render(&st, &me, "employees", "pages/employees/detail.html", data)
            .await?
            .into_response(),
    )
}

/// Handmatige sync (htmx-fragment). Een mislukte sync is geen HTTP-fout: het fragment toont de melding en de cache blijft.
async fn sync_now(State(st): State<AppState>, me: Me) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let lang = glue::lang(&st, &me).await;
    let t = |k: &str, a: &[(&str, String)]| st.i18n.t(&lang, k, a);
    let (message, kind) = match directory::run_sync(&st.pool, &st.key).await {
        Ok(Some(o)) => (
            t("employees.sync_done", &[("n", o.count.to_string())]),
            "ok",
        ),
        Ok(None) => (t("employees.sync_off", &[]), "ok"),
        Err(e) => {
            let text = format!("{e:#}");
            // `directory` geeft "sync al bezig" of een i18n-sleutel (error.sync_err_*); de details staan in het log.
            if text == "sync al bezig" {
                (t("employees.sync_busy", &[]), "error")
            } else {
                let key = if text.starts_with("error.sync_err_") {
                    text
                } else {
                    tracing::warn!(error = %text, "handmatige sync mislukt");
                    "error.sync_err_other".to_string()
                };
                (
                    t("employees.sync_failed", &[("error", t(&key, &[]))]),
                    "error",
                )
            }
        }
    };
    let data = serde_json::json!({
        "sync_states": db::employees::sync_states(&st.pool).await?,
        "message": message, "message_kind": kind,
    });
    Ok(glue::render(
        &st,
        &me,
        "employees",
        "pages/employees/_sync_status.html",
        data,
    )
    .await?
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_must_be_local() {
        assert_eq!(safe_next(Some("/return/new"), "/x"), "/return/new");
        for bad in [
            "//evil.example",
            "https://evil.example",
            "javascript:alert(1)",
            "/a\\b",
            "/a\nb",
        ] {
            assert_eq!(safe_next(Some(bad), "/x"), "/x", "{bad}");
        }
        assert_eq!(safe_next(None, "/x"), "/x");
    }

    #[test]
    fn page_count() {
        assert_eq!((pages(0), pages(50), pages(51)), (1, 1, 2));
    }
}
