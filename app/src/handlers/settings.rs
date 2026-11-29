//! Eigenaar: BE1. Instellingen: overzicht, algemeen (taal, organisatie, bewaartermijn), gebruikers en rollen.
use crate::web::{Admin, AppError, AppState, field, flash, redirect};
use axum::{
    Form, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::users::{AuthKind, NewUser, Role};
use minijinja::{context, value::Serde};
use std::collections::BTreeMap;

type Pairs = Vec<(String, String)>;
type Map = BTreeMap<String, String>;
const ROLES: [&str; 3] = ["admin", "issuer", "readonly"];
/// Instellingen die op het algemene scherm staan.
const GENERAL: [&str; 4] = ["ui.default_lang", "company.name", "company.location", "retention.days"];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/settings", get(index))
        .route("/settings/general", get(general).post(save_general))
        .route("/settings/users", get(users).post(create_user))
        .route("/settings/users/login-required", post(set_login_required))
        .route("/settings/users/{id}", post(update_user))
        .route("/settings/users/{id}/password", post(set_password))
}

fn parse<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

async fn index(State(s): State<AppState>, _who: Admin) -> Result<Response, AppError> {
    Ok(s.render("pages/settings/index.html", context! { nav => "settings" })?.into_response())
}

async fn general_page(s: &AppState, status: StatusCode, values: Map, errors: Map) -> Result<Response, AppError> {
    let ctx = context! { nav => "settings", values => Serde(values), langs => s.i18n.langs(), errors => Serde(errors) };
    Ok((status, s.render("pages/settings/general.html", ctx)?).into_response())
}

async fn general(State(s): State<AppState>, _who: Admin) -> Result<Response, AppError> {
    let all = db::settings::get_all(&s.pool).await?;
    let values = GENERAL.iter().map(|k| (k.to_string(), all.get(*k).cloned().unwrap_or_default())).collect();
    general_page(&s, StatusCode::OK, values, Map::new()).await
}

async fn save_general(State(s): State<AppState>, who: Admin, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    let values: Map = GENERAL.iter().map(|k| (k.to_string(), field(&f, k).trim().to_string())).collect();
    let mut errors = Map::new();
    if !s.i18n.has_lang(&values["ui.default_lang"]) {
        errors.insert("ui.default_lang".into(), "error.invalid".into());
    }
    if values["company.name"].is_empty() {
        errors.insert("company.name".into(), "error.required".into());
    }
    if !values["retention.days"].parse::<i64>().is_ok_and(|n| (0..=36_500).contains(&n)) {
        errors.insert("retention.days".into(), "error.invalid".into());
    }
    if !errors.is_empty() {
        return general_page(&s, StatusCode::UNPROCESSABLE_ENTITY, values, errors).await;
    }
    let pairs: Vec<(&str, &str)> = values.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    db::settings::set_many(&s.pool, &who.actor(), &pairs).await?;
    Ok(flash(redirect("/settings/general"), "ok", "settings.saved", &[]))
}

async fn users_page(s: &AppState, status: StatusCode, values: Map, errors: Map) -> Result<Response, AppError> {
    let ctx = context! {
        nav => "settings", users => Serde(db::users::list(&s.pool).await?), roles => ROLES.to_vec(),
        values => Serde(values), errors => Serde(errors),
    };
    Ok((status, s.render("pages/settings/users.html", ctx)?).into_response())
}

async fn users(State(s): State<AppState>, _who: Admin) -> Result<Response, AppError> {
    users_page(&s, StatusCode::OK, Map::new(), Map::new()).await
}

async fn set_login_required(
    State(s): State<AppState>,
    who: Admin,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    let required = matches!(field(&f, "login_required"), "1" | "true" | "on");
    match db::users::set_login_required(&s.pool, &who.actor(), required).await {
        Ok(()) => Ok(flash(
            redirect(if required { "/login" } else { "/settings/users" }),
            "ok",
            if required { "settings.login_enabled" } else { "settings.login_disabled" },
            &[],
        )),
        Err(db::Error::Invalid(k)) => {
            users_page(
                &s,
                StatusCode::UNPROCESSABLE_ENTITY,
                Map::new(),
                Map::from([("login_required".into(), k)]),
            )
            .await
        }
        Err(e) => Err(e.into()),
    }
}

fn user_error_field(key: &str) -> &'static str {
    match key {
        "error.duplicate_username" | "error.username_required" => "username",
        "error.password_too_short" => "password",
        _ => "_form",
    }
}

async fn create_user(State(s): State<AppState>, who: Admin, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    // Het wachtwoord komt nooit terug in `values`.
    let values: Map = ["username", "display_name", "role", "auth"].iter().map(|k| (k.to_string(), field(&f, k).trim().to_string())).collect();
    let (Some(role), Some(auth)) = (parse::<Role>(&values["role"]), parse::<AuthKind>(&values["auth"])) else {
        return users_page(&s, StatusCode::UNPROCESSABLE_ENTITY, values, Map::from([("_form".into(), "error.invalid".into())])).await;
    };
    let new = NewUser {
        username: values["username"].clone(),
        display_name: values["display_name"].clone(),
        role,
        auth,
        password: (auth == AuthKind::Local).then(|| field(&f, "password").to_string()),
    };
    match db::users::create(&s.pool, &who.actor(), &new).await {
        Ok(_) => Ok(flash(redirect("/settings/users"), "ok", "common.saved", &[])),
        Err(db::Error::Conflict(k)) => users_page(&s, StatusCode::CONFLICT, values, Map::from([(user_error_field(&k).into(), k)])).await,
        Err(db::Error::Invalid(k)) => users_page(&s, StatusCode::UNPROCESSABLE_ENTITY, values, Map::from([(user_error_field(&k).into(), k)])).await,
        Err(e) => Err(e.into()),
    }
}

async fn update_user(State(s): State<AppState>, who: Admin, Path(id): Path<i64>, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    let Some(role) = parse::<Role>(field(&f, "role")) else {
        return Ok(flash(redirect("/settings/users"), "error", "error.invalid", &[]));
    };
    let enabled = matches!(field(&f, "enabled"), "1" | "true" | "on");
    Ok(match db::users::update(&s.pool, &who.actor(), id, field(&f, "display_name"), role, enabled).await {
        Ok(()) => flash(redirect("/settings/users"), "ok", "common.saved", &[]),
        Err(db::Error::Invalid(k) | db::Error::Conflict(k)) => flash(redirect("/settings/users"), "error", &k, &[]),
        Err(e) => return Err(e.into()),
    })
}

async fn set_password(State(s): State<AppState>, who: Admin, Path(id): Path<i64>, Form(f): Form<Pairs>) -> Result<Response, AppError> {
    Ok(match db::users::set_password(&s.pool, &who.actor(), id, field(&f, "password")).await {
        Ok(()) => flash(redirect("/settings/users"), "ok", "common.saved", &[]),
        Err(db::Error::Invalid(k) | db::Error::Conflict(k)) => flash(redirect("/settings/users"), "error", &k, &[]),
        Err(e) => return Err(e.into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::{SESSION_COOKIE, testutil::*};

    #[tokio::test]
    async fn empty_database_uses_open_mode_with_csrf_and_audit() {
        let f = fx().await;
        let home = send(&f, "GET", "/", None, &[], "").await;
        assert_eq!(home.status, StatusCode::OK, "{}", home.body);
        let sid = home.cookie(SESSION_COOKIE).expect("open-modussessie");
        let (open, csrf) = db::users::get_session(&f.state.pool, &sid).await.unwrap().unwrap();
        assert_eq!(open.username, db::users::OPEN_MODE_USERNAME);

        let cookie = format!("{SESSION_COOKIE}={sid}");
        let created = send(
            &f,
            "POST",
            "/assets",
            Some(&cookie),
            &[("x-csrf-token", &csrf)],
            "asset_type_id=1&brand=Test",
        )
        .await;
        assert_eq!(created.status, StatusCode::SEE_OTHER, "{}", created.body);
        let (entries, _) = db::audit::list(
            &f.state.pool,
            &db::audit::AuditFilter {
                username: Some(db::users::OPEN_MODE_USERNAME.into()),
                limit: 20,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(entries.iter().any(|entry| entry.action == "asset.create"));

        let login = send(&f, "GET", "/login", None, &[], "").await;
        assert_eq!((login.status, login.location()), (StatusCode::SEE_OTHER, "/"));
    }

    #[tokio::test]
    async fn login_toggle_requires_an_admin_and_invalidates_open_sessions() {
        let f = fx().await;
        let home = send(&f, "GET", "/", None, &[], "").await;
        let sid = home.cookie(SESSION_COOKIE).unwrap();
        let (_, csrf) = db::users::get_session(&f.state.pool, &sid).await.unwrap().unwrap();
        let open_cookie = format!("{SESSION_COOKIE}={sid}");

        let rejected = send(
            &f,
            "POST",
            "/settings/users/login-required",
            Some(&open_cookie),
            &[("x-csrf-token", &csrf)],
            "login_required=1",
        )
        .await;
        assert_eq!(rejected.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", rejected.body);
        assert!(rejected.body.contains("First create an enabled administrator"));

        let added = send(
            &f,
            "POST",
            "/settings/users",
            Some(&open_cookie),
            &[("x-csrf-token", &csrf)],
            "username=admin&display_name=Admin&role=admin&auth=local&password=een-lang-wachtwoord",
        )
        .await;
        assert_eq!(added.status, StatusCode::SEE_OTHER, "{}", added.body);

        let enabled = send(
            &f,
            "POST",
            "/settings/users/login-required",
            Some(&open_cookie),
            &[("x-csrf-token", &csrf)],
            "login_required=1",
        )
        .await;
        assert_eq!((enabled.status, enabled.location()), (StatusCode::SEE_OTHER, "/login"));
        assert!(db::users::get_session(&f.state.pool, &sid).await.unwrap().is_none());
        for cookie in [None, Some(open_cookie.as_str())] {
            let denied = send(&f, "GET", "/", cookie, &[], "").await;
            assert_eq!((denied.status, denied.location()), (StatusCode::SEE_OTHER, "/login"));
        }

        let (admin_cookie, admin_csrf) = login(&f, "admin").await;
        let disabled = send(
            &f,
            "POST",
            "/settings/users/login-required",
            Some(&admin_cookie),
            &[("x-csrf-token", &admin_csrf)],
            "",
        )
        .await;
        assert_eq!((disabled.status, disabled.location()), (StatusCode::SEE_OTHER, "/settings/users"));
        let reopened = send(&f, "GET", "/", None, &[], "").await;
        assert_eq!(reopened.status, StatusCode::OK, "{}", reopened.body);
        assert!(reopened.cookie(SESSION_COOKIE).is_some());
        let (audit, _) = db::audit::list(
            &f.state.pool,
            &db::audit::AuditFilter {
                entity: Some("settings".into()),
                limit: 20,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            audit
                .iter()
                .filter(|entry| entry.action == "auth.login_required")
                .count(),
            2
        );
    }
}
