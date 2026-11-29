//! Eigenaar: BE1. Inloggen, uitloggen, taal wisselen (SPEC §5, §9.4).
use crate::web::{
    AppError, AppState, Reader, SESSION_COOKIE, Session, field, redirect, safe_next, set_cookie,
};
use axum::{
    Form, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::users::{AuthKind, User};
use minijinja::context;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/login", get(login_form).post(login))
        .route("/logout", post(logout))
        .route("/lang", post(set_lang))
}

async fn login_form(State(s): State<AppState>, session: Option<Session>, Query(q): Query<Vec<(String, String)>>) -> Result<Response, AppError> {
    let next = field(&q, "next");
    if session.is_some() {
        return Ok(redirect(safe_next(next).unwrap_or("/")));
    }
    Ok(s.render("pages/login.html", context! { error => "", username => "", next => safe_next(next).unwrap_or("") })?.into_response())
}

enum Outcome {
    Ok(User),
    Bad,
    DirectoryDown,
}

/// Lokaal (argon2id) of LDAP-bind, afhankelijk van `users.auth`. Onbekende/uitgeschakelde gebruikers kosten evenveel tijd.
async fn check_credentials(s: &AppState, username: &str, password: &str) -> Result<Outcome, AppError> {
    let user = db::users::find_by_username(&s.pool, username).await?;
    match user {
        Some(u) if u.enabled && u.auth == AuthKind::Ldap => {
            // In een eigen taak: een fout of panic in de directory-crate mag de inlogpagina niet breken.
            let (pool, key, name, pw) = (s.pool.clone(), s.key.clone(), u.username.clone(), password.to_string());
            match tokio::spawn(async move { directory::authenticate(&pool, &key, &name, &pw).await }).await {
                Ok(Ok(true)) => Ok(Outcome::Ok(u)),
                Ok(Ok(false)) => Ok(Outcome::Bad),
                Ok(Err(e)) => {
                    tracing::warn!(error = %format!("{e:#}"), "LDAP-login kon de directory niet bereiken");
                    Ok(Outcome::DirectoryDown)
                }
                Err(e) => {
                    tracing::error!(error = %e, "LDAP-login afgebroken");
                    Ok(Outcome::DirectoryDown)
                }
            }
        }
        _ => Ok(db::users::verify_local(&s.pool, username, password).await?.map_or(Outcome::Bad, Outcome::Ok)),
    }
}

async fn login(
    State(s): State<AppState>,
    existing: Option<Session>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let username = field(&f, "username").trim().to_string();
    let password = field(&f, "password");
    let ip = peer.map(|p| p.0.0.ip().to_string()).unwrap_or_default();
    let next = safe_next(field(&f, "next")).unwrap_or("").to_string();
    let page = |status: StatusCode, error: &str| -> Result<Response, AppError> {
        let html = s.render("pages/login.html", context! { error => error, username => username.clone(), next => next.clone() })?;
        Ok((status, html).into_response())
    };
    if username.is_empty() || password.is_empty() {
        return page(StatusCode::UNAUTHORIZED, "error.invalid_credentials");
    }
    if s.login_blocked(&username, &ip) {
        return page(StatusCode::TOO_MANY_REQUESTS, "error.login_locked");
    }
    match check_credentials(&s, &username, password).await? {
        Outcome::Ok(user) => {
            s.login_ok(&username, &ip);
            if let Some(old) = existing {
                db::users::delete_session(&s.pool, old.token()).await?; // nieuw token bij elke login
            }
            let hours = s.cfg.server.session_hours.max(1);
            let (token, _csrf) = db::users::create_session(&s.pool, user.id, hours).await?;
            db::users::record_login(&s.pool, &user).await?;
            let mut r = redirect(if next.is_empty() { "/" } else { &next });
            r.headers_mut().append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, &token, Some(hours * 3600), true, s.cfg.https_enabled()));
            Ok(r)
        }
        Outcome::Bad => {
            s.login_failed(&username, &ip);
            let who = db::Actor { user_id: None, username: username.chars().take(128).collect() };
            db::audit::record(&s.pool, &who, "user.login_failed", "user", None, serde_json::json!({})).await?;
            page(StatusCode::UNAUTHORIZED, "error.invalid_credentials")
        }
        Outcome::DirectoryDown => page(StatusCode::SERVICE_UNAVAILABLE, "error.ldap_unreachable"),
    }
}

async fn logout(State(s): State<AppState>, who: Reader) -> Result<Response, AppError> {
    db::users::delete_session(&s.pool, who.token()).await?;
    db::audit::record(&s.pool, &who.actor(), "user.logout", "user", Some(who.user.id), serde_json::json!({})).await?;
    let mut r = redirect("/login");
    r.headers_mut().append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, "", Some(0), true, s.cfg.https_enabled()));
    Ok(r)
}

/// Terug naar de pagina waar de gebruiker vandaan kwam (Referer), alleen op de eigen host.
fn back_target(h: &HeaderMap) -> String {
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
    let referer = h.get(header::REFERER).and_then(|v| v.to_str().ok());
    if let (Some(host), Some(r)) = (host, referer)
        && let Some((_, rest)) = r.split_once("://")
        && let Some((h2, path)) = rest.split_once('/')
        && h2.eq_ignore_ascii_case(host)
        && let Some(p) = safe_next(&format!("/{path}"))
        && p != "/login"
    {
        return p.to_string();
    }
    "/".into()
}

async fn set_lang(
    State(s): State<AppState>,
    session: Option<Session>,
    headers: HeaderMap,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let lang = field(&f, "lang");
    if !s.i18n.has_lang(lang) {
        return Err(AppError::Invalid("error.invalid".into()));
    }
    if let Some(x) = &session {
        db::users::set_lang(&s.pool, x.user.id, Some(lang)).await?;
    }
    let mut r = redirect(&back_target(&headers));
    r.headers_mut().append(header::SET_COOKIE, set_cookie("lang", lang, Some(365 * 24 * 3600), true, s.cfg.https_enabled()));
    Ok(r)
}
