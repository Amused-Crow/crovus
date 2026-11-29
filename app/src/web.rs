//! Eigenaar: BE1. AppState, router, sessies, rollen, CSRF, flash, foutpagina's, templates, statische bestanden.
//!
//! Voor handler-schrijvers (BE2/BE3):
//! - `Reader`/`Issuer`/`Admin` als extractor-argument = login + minimale rol (anders 401/403). Dereft naar `Session`.
//! - `state.render("pages/x.html", context!{...})` vult de globale context (SPEC §6.2) zelf aan; je geeft alleen
//!   de paginacontext (en eventueel `nav`). Werkt via een task-local die de middleware per verzoek zet.
//! - `redirect(url)`, `hx_redirect(url)`, `flash(resp, kind, key, args)`, `is_partial(&headers)`.
//! - Fouten: geef `AppError` terug; de middleware maakt er een foutpagina (of flash-fragment bij htmx) van.
use crate::{config::Config, handlers, i18n::I18n};
use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, FromRequestParts, Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use minijinja::Value;
use rust_embed::RustEmbed;
use std::{
    collections::{BTreeMap, HashMap},
    ops::Deref,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(RustEmbed)]
#[folder = "static/"]
struct StaticFiles;

#[derive(RustEmbed)]
#[folder = "templates/"]
struct TemplateFiles;

pub const SESSION_COOKIE: &str = "sid";
const LANG_COOKIE: &str = "lang";
const FLASH_COOKIE: &str = "flash";
/// 5 mislukte pogingen per gebruikersnaam per 15 minuten, daarna 15 minuten blokkeren (SPEC §9.4).
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone)]
pub struct AppState {
    pub pool: db::Pool,
    pub cfg: Arc<Config>,
    pub key: Arc<db::settings::MasterKey>,
    pub i18n: Arc<I18n>,
    pub env: Arc<minijinja::Environment<'static>>,
    /// gebruikersnaam (kleine letters) → (aantal fouten, tijd eerste fout). Alleen in geheugen.
    // ponytail: geheugen, weg bij herstart en niet gedeeld tussen instanties; één installatie per locatie, dus genoeg.
    pub login_failures: Arc<Mutex<HashMap<String, (u32, Instant)>>>,
}

fn lock_key(username: &str, ip: &str) -> String {
    format!("{ip}|{}", username.to_lowercase())
}

impl AppState {
    pub fn new(
        pool: db::Pool,
        cfg: Config,
        key: db::settings::MasterKey,
        i18n: Arc<I18n>,
        env: minijinja::Environment<'static>,
    ) -> Self {
        Self {
            pool,
            cfg: Arc::new(cfg),
            key: Arc::new(key),
            i18n,
            env: Arc::new(env),
            login_failures: Default::default(),
        }
    }

    /// Is deze combinatie gebruikersnaam + IP geblokkeerd door te veel mislukte pogingen?
    /// Per combinatie, zodat een bezoeker niet het account van een ander kan blokkeren (B-019).
    /// ponytail: een aanvaller met veel IP-adressen kan wel meer wachtwoorden proberen; per-naam-limiet erbovenop als dat telt.
    pub fn login_blocked(&self, username: &str, ip: &str) -> bool {
        let key = lock_key(username, ip);
        let mut m = self.login_failures.lock().unwrap_or_else(|e| e.into_inner());
        match m.get(&key) {
            Some((n, since)) if since.elapsed() < LOCKOUT => *n >= MAX_FAILURES,
            Some(_) => {
                m.remove(&key);
                false
            }
            None => false,
        }
    }
    pub fn login_failed(&self, username: &str, ip: &str) {
        let mut m = self.login_failures.lock().unwrap_or_else(|e| e.into_inner());
        let e = m.entry(lock_key(username, ip)).or_insert((0, Instant::now()));
        if e.1.elapsed() >= LOCKOUT {
            *e = (0, Instant::now());
        }
        e.0 += 1;
        if m.len() > 10_000 {
            m.retain(|_, (_, t)| t.elapsed() < LOCKOUT); // voorkomt dat het geheugen volloopt bij een aanval met veel namen
        }
    }
    pub fn login_ok(&self, username: &str, ip: &str) {
        self.login_failures.lock().unwrap_or_else(|e| e.into_inner()).remove(&lock_key(username, ip));
    }

    /// Vertaling in een bepaalde taal (voor foutmeldingen buiten templates om).
    pub fn t(&self, lang: &str, key: &str, args: &[(&str, String)]) -> String {
        self.i18n.t(lang, key, args)
    }
}

// ---------------------------------------------------------------------------------------------
// Templates

/// Debug: templates van schijf met auto-reload (FE kan zonder herstart werken). Release: ingebed in de binary.
pub fn template_env(i18n: Arc<I18n>) -> minijinja::Environment<'static> {
    let mut env = minijinja::Environment::new();
    if cfg!(debug_assertions) {
        env.set_loader(minijinja::path_loader(concat!(env!("CARGO_MANIFEST_DIR"), "/templates")));
        env.set_auto_reload(true);
    } else {
        env.set_loader(|name| Ok(TemplateFiles::get(name).map(|f| String::from_utf8_lossy(&f.data).into_owned())));
    }
    let lang_of = |state: &minijinja::State| -> String {
        state.lookup("lang").map(|v| v.to_string()).unwrap_or_else(|| crate::i18n::DEFAULT_LANG.into())
    };
    // t("sleutel", arg=waarde, ...): taal uit de context-variabele `lang`.
    let i = i18n.clone();
    env.add_function("t", move |state: &minijinja::State, key: &str, kwargs: minijinja::value::Kwargs| {
        let args: Vec<(&str, String)> = kwargs
            .args()
            .map(|k| (k, kwargs.get::<Value>(k).map(|v| v.to_string()).unwrap_or_default()))
            .collect();
        let _ = kwargs.assert_all_used();
        i.t(&lang_of(state), key, &args)
    });
    // |date en |datetime: lokale tijd van de server, patroon per taal uit format.date / format.datetime.
    for (name, with_time) in [("date", false), ("datetime", true)] {
        let i = i18n.clone();
        env.add_filter(name, move |state: &minijinja::State, v: Option<String>| -> String {
            let Some(v) = v.filter(|v| !v.is_empty()) else { return String::new() };
            let lang = lang_of(state);
            let pat = |key: &str, fallback: &str| {
                let p = i.t(&lang, key, &[]);
                if p.contains('%') { p } else { fallback.into() }
            };
            format_time(&v, &pat("format.date", "%Y-%m-%d"), &pat("format.datetime", "%Y-%m-%d %H:%M"), with_time)
        });
    }
    env
}

/// 'YYYY-MM-DD' of een UTC-tijdstempel → tekst; bij een onleesbare invoer de invoer zelf.
/// Een kale datum krijgt nooit een tijd; een tijdstempel wordt naar de lokale tijd van de server omgezet.
pub fn format_time(v: &str, date_pat: &str, datetime_pat: &str, with_time: bool) -> String {
    if v.len() == 10 {
        return v.parse::<jiff::civil::Date>().map(|d| d.strftime(date_pat).to_string()).unwrap_or_else(|_| v.into());
    }
    v.parse::<jiff::Timestamp>()
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime(if with_time { datetime_pat } else { date_pat }).to_string())
        .unwrap_or_else(|_| v.into())
}

// ---------------------------------------------------------------------------------------------
// Verzoekcontext (task-local) en render

tokio::task_local! {
    static REQ: RequestCtx;
}

#[derive(Clone, Default)]
struct RequestCtx {
    lang: String,
    user: Option<serde_json::Value>,
    csrf: String,
    login_required: bool,
    flash: Option<(String, String)>,
    banner: Option<serde_json::Value>,
    nav: &'static str,
}

impl AppState {
    /// Rendert een template. `ctx` (paginacontext van de handler) wordt aangevuld met de globale context (SPEC §6.2):
    /// lang, langs, user, csrf, login_required, nav, flash, banner, version. De globale sleutels
    /// lang/langs/user/csrf/login_required/banner/version
    /// kunnen niet door een handler overschreven worden; `nav` en `flash` wel.
    pub fn render(&self, name: &str, ctx: Value) -> Result<Html<String>, AppError> {
        self.render_inner(name, ctx, false)
    }

    fn render_inner(&self, name: &str, ctx: Value, handler_wins: bool) -> Result<Html<String>, AppError> {
        let rc = REQ.try_with(|c| c.clone()).unwrap_or_else(|_| RequestCtx {
            lang: crate::i18n::DEFAULT_LANG.into(),
            ..Default::default()
        });
        let mut map: BTreeMap<String, Value> = BTreeMap::new();
        if let Ok(keys) = ctx.try_iter() {
            for k in keys {
                if let Ok(v) = ctx.get_item(&k)
                    && !v.is_undefined()
                {
                    map.insert(k.to_string(), v);
                }
            }
        }
        let mut put = |k: &str, v: Value, overridable: bool| {
            if !(overridable || handler_wins) || !map.contains_key(k) {
                map.insert(k.into(), v);
            }
        };
        put("lang", Value::from(rc.lang.as_str()), false);
        put("langs", Value::from(minijinja::value::Serde(self.i18n.langs())), false);
        put("csrf", Value::from(rc.csrf.as_str()), false);
        put("login_required", Value::from(rc.login_required), false);
        put("version", Value::from(env!("CARGO_PKG_VERSION")), false);
        if let Some(u) = &rc.user {
            put("user", Value::from(minijinja::value::Serde(u)), false);
        }
        if let Some(b) = &rc.banner {
            put("banner", Value::from(minijinja::value::Serde(b)), false);
        }
        put("nav", Value::from(rc.nav), true);
        if let Some((kind, text)) = &rc.flash {
            put("flash", Value::from(minijinja::value::Serde(serde_json::json!({ "kind": kind, "text": text }))), true);
        }
        let tmpl = self.env.get_template(name).map_err(|e| AppError::Internal(e.into()))?;
        tmpl.render(Value::from(minijinja::value::Serde(&map)))
            .map(Html)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("{name}: {e:#}")))
    }
}

/// Is dit een htmx-verzoek om een fragment (geen volledige pagina)? `hx-boost` vraagt volledige pagina's.
pub fn is_partial(h: &HeaderMap) -> bool {
    h.contains_key("hx-request") && h.get("hx-boosted").is_none_or(|v| v != "true")
}

pub fn redirect(to: &str) -> Response {
    Redirect::to(to).into_response()
}
/// Voor htmx-fragmentroutes: laat de browser naar een volledige pagina gaan.
pub fn hx_redirect(to: &str) -> Response {
    let mut r = StatusCode::OK.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert("hx-redirect", v);
    }
    r
}

/// Zet een melding die op de eerstvolgende volledige pagina getoond wordt (cookie, één keer). `kind`: ok | warn | error.
/// `key` is een i18n-sleutel; `args` de {argumenten} daarin.
pub fn flash(resp: impl IntoResponse, kind: &str, key: &str, args: &[(&str, String)]) -> Response {
    let kind = if matches!(kind, "ok" | "warn" | "error") { kind } else { "ok" };
    let mut a = serde_urlencoded::to_string(args).unwrap_or_default();
    if a.len() > 500 {
        a.clear();
    }
    let value = pct_encode(&format!("{kind}|{key}|{a}"));
    let mut r = resp.into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("{FLASH_COOKIE}={value}; Path=/; SameSite=Strict; HttpOnly; Max-Age=120")) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    r
}

// ---------------------------------------------------------------------------------------------
// Cookies en kleine hulpjes

pub fn cookie_value(h: &HeaderMap, name: &str) -> Option<String> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .find_map(|c| c.trim().split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
}

/// `Set-Cookie`-waarde. `max_age = None` → sessiecookie; `Some(0)` wist.
pub fn set_cookie(name: &str, value: &str, max_age: Option<i64>, http_only: bool, secure: bool) -> HeaderValue {
    let mut s = format!("{name}={value}; Path=/; SameSite=Strict");
    if http_only {
        s.push_str("; HttpOnly");
    }
    if secure {
        s.push_str("; Secure");
    }
    if let Some(m) = max_age {
        s.push_str(&format!("; Max-Age={m}"));
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub fn pct_encode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}
fn pct_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// `next` na inloggen: alleen een relatief pad (SPEC §9.4).
pub fn safe_next(next: &str) -> Option<&str> {
    (next.starts_with('/') && !next.starts_with("//") && !next.starts_with("/\\") && !next.contains(['\r', '\n'])).then_some(next)
}

fn nav_for(path: &str) -> &'static str {
    let seg = path.trim_start_matches('/').split('/').next().unwrap_or("");
    match seg {
        "" => "dashboard",
        "assets" | "labels" => "assets",
        "employees" => "employees",
        "issue" | "issues" => "issue",
        "return" | "returns" => "return",
        "documents" => "documents",
        "audit" => "audit",
        "settings" | "asset-types" | "import" => "settings",
        _ => "",
    }
}

/// Constante-tijd vergelijking (CSRF-token).
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

// ---------------------------------------------------------------------------------------------
// Sessie en rollen

/// Ingelogde gebruiker + csrf-token van de sessie (gezet door de middleware).
#[derive(Clone)]
pub struct Session {
    pub user: db::users::User,
    pub csrf: String,
    token: String,
}
impl Session {
    /// Het sessietoken (voor uitloggen). Nooit loggen.
    pub fn token(&self) -> &str {
        &self.token
    }
    pub fn actor(&self) -> db::Actor {
        self.user.actor()
    }
    /// `Forbidden` als de rol te laag is.
    pub fn require(&self, role: db::users::Role) -> Result<(), AppError> {
        if self.user.role >= role { Ok(()) } else { Err(AppError::Forbidden) }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, AppError> {
        parts.extensions.get::<Session>().cloned().ok_or(AppError::Unauthorized)
    }
}

impl<S: Send + Sync> axum::extract::OptionalFromRequestParts<S> for Session {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Option<Self>, AppError> {
        Ok(parts.extensions.get::<Session>().cloned())
    }
}

/// Waarde van een formulier- of queryveld uit `Form<Vec<(String, String)>>` / `Query<Vec<(String, String)>>`; leeg als het ontbreekt.
/// Laatste waarde wint (checkbox met verborgen veld ervoor).
pub fn field<'a>(pairs: &'a [(String, String)], name: &str) -> &'a str {
    pairs.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or("")
}

macro_rules! role_extractor {
    ($(#[$m:meta])* $name:ident, $role:expr) => {
        $(#[$m])*
        pub struct $name(pub Session);
        impl Deref for $name {
            type Target = Session;
            fn deref(&self) -> &Session {
                &self.0
            }
        }
        impl<S: Send + Sync> FromRequestParts<S> for $name {
            type Rejection = AppError;
            async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, AppError> {
                let session = Session::from_request_parts(parts, s).await?;
                session.require($role)?;
                Ok(Self(session))
            }
        }
    };
}
role_extractor!(
    /// Ingelogd, elke rol.
    Reader,
    db::users::Role::Readonly
);
role_extractor!(
    /// Ingelogd als uitgever of beheerder.
    Issuer,
    db::users::Role::Issuer
);
role_extractor!(
    /// Ingelogd als beheerder.
    Admin,
    db::users::Role::Admin
);

// ---------------------------------------------------------------------------------------------
// Fouten

/// Fouttype voor alle handlers. Mapping: SPEC §9.2.
#[derive(Debug)]
pub enum AppError {
    NotFound,
    Forbidden,
    /// Niet ingelogd → naar /login (htmx: HX-Redirect).
    Unauthorized,
    /// CSRF-token ontbreekt of klopt niet.
    Csrf,
    /// 409; tekst = i18n-sleutel.
    Conflict(String),
    /// 422; tekst = i18n-sleutel.
    Invalid(String),
    /// Database bezet na de timeout → 503.
    Busy,
    /// Schijf vol → 500 met `error.disk`.
    Disk,
    Internal(anyhow::Error),
}

impl From<db::Error> for AppError {
    fn from(e: db::Error) -> Self {
        if e.is_busy() {
            return AppError::Busy;
        }
        if e.is_disk_full() {
            return AppError::Disk;
        }
        match e {
            db::Error::NotFound => AppError::NotFound,
            db::Error::Conflict(k) => AppError::Conflict(k),
            db::Error::Invalid(k) => AppError::Invalid(k),
            other => AppError::Internal(other.into()),
        }
    }
}
impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::Internal(e)
    }
}

/// In de response-extensions: de middleware maakt hier een pagina of flash-fragment van.
#[derive(Clone)]
struct ErrorInfo {
    key: String,
    /// Korte fout-id bij 500 (staat ook in het log).
    id: Option<String>,
    login_redirect: bool,
}
#[derive(Clone)]
struct LogUser(i64);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let mut id = None;
        let (status, key) = match &self {
            AppError::NotFound => (StatusCode::NOT_FOUND, "error.page_not_found".to_string()),
            AppError::Forbidden => (StatusCode::FORBIDDEN, "error.forbidden".into()),
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "error.session_expired".into()),
            AppError::Csrf => (StatusCode::FORBIDDEN, "error.csrf".into()),
            AppError::Conflict(k) => (StatusCode::CONFLICT, k.clone()),
            AppError::Invalid(k) => (StatusCode::UNPROCESSABLE_ENTITY, k.clone()),
            AppError::Busy => (StatusCode::SERVICE_UNAVAILABLE, "error.busy".into()),
            AppError::Disk => (StatusCode::INTERNAL_SERVER_ERROR, "error.disk".into()),
            AppError::Internal(e) => {
                let i = db::new_reference('E');
                tracing::error!(error_id = %i, error = %format!("{e:#}"), "interne fout");
                id = Some(i);
                (StatusCode::INTERNAL_SERVER_ERROR, "error.internal".into())
            }
        };
        let mut r = (status, key.clone()).into_response();
        r.extensions_mut().insert(ErrorInfo { key, id, login_redirect: matches!(self, AppError::Unauthorized) });
        r
    }
}

/// Placeholder voor routes die nog niet gebouwd zijn. Eigenaar vervangt hem door de echte handler.
pub async fn not_implemented() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

// ---------------------------------------------------------------------------------------------
// Middleware

struct ReqInfo {
    path: String,
    method: Method,
    /// Pad + query, voor `next` na inloggen.
    target: String,
    partial: bool,
}

/// Buitenste laag: beveiligingsheaders, `no-store` voor pagina's en één logregel per verzoek (SPEC §9.3/§9.4).
async fn outer_layer(req: Request, next: Next) -> Response {
    let t0 = Instant::now();
    let (method, path) = (req.method().clone(), req.uri().path().to_owned());
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; img-src 'self' data:; frame-ancestors 'none'; form-action 'self'"),
    );
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    if !path.starts_with("/static/") {
        h.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    }
    let (status, ms) = (resp.status().as_u16(), t0.elapsed().as_millis() as u64);
    let user = resp.extensions().get::<LogUser>().map(|u| u.0);
    if path.starts_with("/static/") || path == "/health" {
        tracing::debug!(%method, %path, status, ms, "verzoek");
    } else {
        // Geen querystring, bodies of cookies in het log.
        tracing::info!(%method, %path, status, ms, user_id = ?user, "verzoek");
    }
    resp
}

/// Sessie laden, CSRF afdwingen, verzoekcontext zetten en fouten omzetten in pagina's.
async fn ctx_layer(State(s): State<AppState>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    if path.starts_with("/static/") || path == "/health" {
        return next.run(req).await;
    }
    let headers = req.headers().clone();
    let info = ReqInfo {
        partial: is_partial(&headers),
        method: req.method().clone(),
        target: req.uri().path_and_query().map(|p| p.as_str().to_owned()).unwrap_or_else(|| "/".into()),
        path,
    };
    let login_required = match db::users::login_required(&s.pool).await {
        Ok(value) => value,
        Err(e) => {
            let ctx = anonymous_ctx(&s, &headers, &info, true).await;
            return REQ
                .scope(ctx, async {
                    finalize(&s, AppError::from(e).into_response(), &info, false).await
                })
                .await;
        }
    };
    let mut session = match cookie_value(&headers, SESSION_COOKIE) {
        Some(t) => match db::users::get_session(&s.pool, &t).await {
            Ok(x) => x.map(|(user, csrf)| Session {
                user,
                csrf,
                token: t,
            }),
            Err(e) => {
                let ctx = anonymous_ctx(&s, &headers, &info, login_required).await;
                return REQ
                    .scope(ctx, async {
                        finalize(&s, AppError::from(e).into_response(), &info, false).await
                    })
                    .await;
            }
        },
        None => None,
    };
    let mut new_token = None;
    if session.is_none() && !login_required {
        let opened = async {
            let user = db::users::ensure_open_mode_user(&s.pool).await?;
            let (token, csrf) =
                db::users::create_session(&s.pool, user.id, s.cfg.server.session_hours.max(1))
                    .await?;
            Ok::<_, db::Error>((
                Session {
                    user,
                    csrf,
                    token: token.clone(),
                },
                token,
            ))
        }
        .await;
        match opened {
            Ok((created, token)) => {
                session = Some(created);
                new_token = Some(token);
            }
            Err(e) => {
                let ctx = anonymous_ctx(&s, &headers, &info, login_required).await;
                return REQ
                    .scope(ctx, async {
                        finalize(&s, AppError::from(e).into_response(), &info, false).await
                    })
                    .await;
            }
        }
    }
    let ctx = build_ctx(&s, session.as_ref(), &headers, &info, login_required).await;
    let had_flash = ctx.flash.is_some();
    let uid = session.as_ref().map(|x| x.user.id);
    REQ.scope(ctx, async move {
        let resp = match guard(&s, &mut req, session.as_ref(), &info).await {
            Ok(()) => {
                if let Some(x) = session {
                    req.extensions_mut().insert(x);
                }
                next.run(req).await
            }
            Err(e) => e.into_response(),
        };
        let mut resp = finalize(&s, resp, &info, had_flash).await;
        if let Some(id) = uid {
            resp.extensions_mut().insert(LogUser(id));
        }
        if let Some(token) = new_token {
            let hours = s.cfg.server.session_hours.max(1);
            resp.headers_mut().append(
                header::SET_COOKIE,
                set_cookie(SESSION_COOKIE, &token, Some(hours * 3600), true, s.cfg.https_enabled()),
            );
        }
        resp
    })
    .await
}

/// CSRF (SPEC §9.4). `/login` en `/lang` zonder sessie: Origin/Referer moet de eigen host zijn.
/// Alle andere niet-GET-verzoeken: sessie verplicht en token in header `X-CSRF-Token`, query `_csrf` of formulierveld `_csrf`.
async fn guard(s: &AppState, req: &mut Request, session: Option<&Session>, info: &ReqInfo) -> Result<(), AppError> {
    if matches!(info.method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    if info.path == "/login" || (info.path == "/lang" && session.is_none()) {
        return if same_origin(req) { Ok(()) } else { Err(AppError::Csrf) };
    }
    let session = session.ok_or(AppError::Unauthorized)?;
    let mut given = req.headers().get("x-csrf-token").and_then(|v| v.to_str().ok()).map(String::from);
    if given.is_none() {
        given = req
            .uri()
            .query()
            .and_then(|q| serde_urlencoded::from_str::<Vec<(String, String)>>(q).ok())
            .and_then(|v| v.into_iter().find(|(k, _)| k == "_csrf").map(|(_, v)| v));
    }
    let is_form = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.starts_with("application/x-www-form-urlencoded"));
    if given.is_none() && is_form {
        // Formulier lezen en teruggeven aan de handler. Multipart moet het token in de URL meesturen (SPEC §6.1).
        let limit = s.cfg.server.max_upload_mb.max(1) * 1024 * 1024;
        let bytes = axum::body::to_bytes(std::mem::take(req.body_mut()), limit)
            .await
            .map_err(|_| AppError::Invalid("error.upload_too_large".into()))?;
        given = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&bytes)
            .ok()
            .and_then(|v| v.into_iter().find(|(k, _)| k == "_csrf").map(|(_, v)| v));
        *req.body_mut() = Body::from(bytes);
    }
    match given {
        Some(g) if ct_eq(&g, &session.csrf) => Ok(()),
        _ => Err(AppError::Csrf),
    }
}

/// Origin (anders Referer) moet naar dezelfde host wijzen als het verzoek. Zonder Host/authority valt er niets te vergelijken.
fn same_origin(req: &Request) -> bool {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_owned()));
    let Some(host) = host else { return true };
    let from = req
        .headers()
        .get(header::ORIGIN)
        .or_else(|| req.headers().get(header::REFERER))
        .and_then(|v| v.to_str().ok());
    let Some(from) = from else { return false };
    from.split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .is_some_and(|h| h.eq_ignore_ascii_case(&host))
}

async fn default_lang(s: &AppState) -> String {
    let l = db::settings::get(&s.pool, "ui.default_lang").await.ok().flatten().unwrap_or_default();
    if s.i18n.has_lang(&l) { l } else { crate::i18n::DEFAULT_LANG.into() }
}

async fn anonymous_ctx(
    s: &AppState,
    headers: &HeaderMap,
    info: &ReqInfo,
    login_required: bool,
) -> RequestCtx {
    let lang = match cookie_value(headers, LANG_COOKIE).filter(|l| s.i18n.has_lang(l)) {
        Some(l) => l,
        None => default_lang(s).await,
    };
    RequestCtx {
        lang,
        login_required,
        nav: nav_for(&info.path),
        ..Default::default()
    }
}

async fn build_ctx(
    s: &AppState,
    session: Option<&Session>,
    headers: &HeaderMap,
    info: &ReqInfo,
    login_required: bool,
) -> RequestCtx {
    let mut c = anonymous_ctx(s, headers, info, login_required).await;
    if let Some(l) = session.and_then(|x| x.user.lang.clone()).filter(|l| s.i18n.has_lang(l)) {
        c.lang = l;
    }
    if let Some(x) = session {
        c.csrf = x.csrf.clone();
        let display_name = if x.user.username == db::users::OPEN_MODE_USERNAME {
            s.i18n.t(&c.lang, "open_mode.admin", &[])
        } else {
            x.user.display_name.clone()
        };
        c.user = Some(serde_json::json!({
            "id": x.user.id, "username": x.user.username, "display_name": display_name, "role": x.user.role,
        }));
    }
    let full_page = info.method == Method::GET && !info.partial;
    if full_page {
        if let Some(raw) = cookie_value(headers, FLASH_COOKIE) {
            let raw = pct_decode(&raw);
            let mut parts = raw.splitn(3, '|');
            if let (Some(kind), Some(key), Some(args)) = (parts.next(), parts.next(), parts.next())
                && matches!(kind, "ok" | "warn" | "error")
            {
                let args: Vec<(String, String)> = serde_urlencoded::from_str(args).unwrap_or_default();
                let args: Vec<(&str, String)> = args.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                c.flash = Some((kind.to_string(), s.i18n.t(&c.lang, key, &args)));
            }
        }
        if session.is_some_and(|x| x.user.role == db::users::Role::Admin) {
            c.banner = banner(s, &c.lang).await;
        }
    }
    c
}

/// Waarschuwingen voor beheerders (SPEC §6.2): alleen gevulde velden; `None` als er niets is.
async fn banner(s: &AppState, lang: &str) -> Option<serde_json::Value> {
    let mut m = serde_json::Map::new();
    let source = db::settings::get(&s.pool, "sync.source").await.ok().flatten().unwrap_or_default();
    if source != "none"
        && let Ok(states) = db::employees::sync_states(&s.pool).await
        && let Some(st) = states.iter().find(|st| st.last_error.is_some() && format!("{:?}", st.source).eq_ignore_ascii_case(&source))
    {
        let when = st
            .last_ok_at
            .as_deref()
            .map(|t| format_time(t, &s.i18n.t(lang, "format.date", &[]), &s.i18n.t(lang, "format.datetime", &[]), true))
            .unwrap_or_else(|| "—".into());
        m.insert("sync_failed_at".into(), when.into());
    }
    if !s.cfg.https_enabled() {
        m.insert("no_tls".into(), true.into());
    }
    // Zonder bedrijfsnaam krijgen de PDF's kapotte zinnen (B-007).
    if db::settings::get(&s.pool, "company.name").await.ok().flatten().unwrap_or_default().trim().is_empty() {
        m.insert("no_company".into(), true.into());
    }
    let last_backup = last_backup_action(&s.pool).await;
    if s.cfg.backup.target_dir.is_empty() || last_backup.as_deref() == Some("backup.failed") {
        m.insert("no_backup".into(), true.into());
    }
    (!m.is_empty()).then(|| m.into())
}

async fn last_backup_action(pool: &db::Pool) -> Option<String> {
    let (rows, _) = db::audit::list(
        pool,
        &db::audit::AuditFilter { entity: Some("backup".into()), limit: 1, ..Default::default() },
    )
    .await
    .ok()?;
    rows.into_iter().next().map(|r| r.action)
}

/// Zet `ErrorInfo` om in een inlog-redirect, flash-fragment (htmx) of foutpagina, en ruimt de flash-cookie op.
async fn finalize(s: &AppState, mut resp: Response, info: &ReqInfo, had_flash: bool) -> Response {
    if let Some(e) = resp.extensions().get::<ErrorInfo>().cloned() {
        let status = resp.status();
        let lang = REQ.try_with(|c| c.lang.clone()).unwrap_or_else(|_| crate::i18n::DEFAULT_LANG.into());
        if e.login_redirect {
            let to = if info.method == Method::GET
                && !matches!(info.path.as_str(), "/" | "/login")
            {
                format!("/login?next={}", pct_encode(&info.target))
            } else {
                "/login".into()
            };
            resp = if info.partial { hx_redirect(&to) } else { redirect(&to) };
        } else {
            let mut text = s.i18n.t(&lang, &e.key, &[]);
            if let Some(id) = &e.id {
                text = format!("{text} ({id})");
            }
            let rendered = if info.partial {
                s.render("components/flash.html", Value::from(minijinja::value::Serde(serde_json::json!({ "flash": { "kind": "error", "text": text } }))))
            } else {
                s.render("pages/error.html", Value::from(minijinja::value::Serde(serde_json::json!({ "status": status.as_u16(), "message": text }))))
            };
            resp = match rendered {
                Ok(Html(body)) => {
                    let mut r = (status, Html(body)).into_response();
                    if info.partial {
                        r.headers_mut().insert("hx-retarget", HeaderValue::from_static("#flash"));
                        r.headers_mut().insert("hx-reswap", HeaderValue::from_static("innerHTML"));
                    }
                    r
                }
                Err(_) => (status, text).into_response(), // template ontbreekt of faalt: platte tekst
            };
        }
    }
    let is_redirect = resp.status().is_redirection() || resp.headers().contains_key("hx-redirect");
    if had_flash && !info.partial && !is_redirect {
        resp.headers_mut().append(header::SET_COOKIE, set_cookie(FLASH_COOKIE, "", Some(0), true, s.cfg.https_enabled()));
    }
    resp
}

// ---------------------------------------------------------------------------------------------
// Statisch, dev en router

async fn static_file(Path(path): Path<String>) -> Response {
    match StaticFiles::get(&path) {
        Some(f) => {
            let mime = match path.rsplit('.').next() {
                Some("css") => "text/css; charset=utf-8",
                Some("js") => "text/javascript; charset=utf-8",
                Some("svg") => "image/svg+xml",
                Some("png") => "image/png",
                Some("woff2") => "font/woff2",
                Some("txt") => "text/plain; charset=utf-8",
                Some("ico") => "image/x-icon",
                Some("wasm") => "application/wasm",
                _ => "application/octet-stream",
            };
            ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=3600")], f.data.into_owned()).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Alleen in debug-builds: GET /_dev/pages/x.html rendert een template met voorbeeldcontext uit
/// app/dev-context/pages/x.json (eigenaar FE2). Zo kan FE werken voordat de handler bestaat.
/// De voorbeeldcontext mag hier ook `user`, `lang` en `csrf` zetten (anders dan bij echte handlers).
async fn dev_template(State(state): State<AppState>, Path(name): Path<String>) -> Result<Html<String>, AppError> {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("dev-context").join(&name).with_extension("json");
    let ctx: serde_json::Value = match std::fs::read_to_string(&file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| AppError::Internal(e.into()))?,
        Err(_) => serde_json::json!({}),
    };
    state.render_inner(&name, Value::from(minijinja::value::Serde(&ctx)), true)
}

pub fn router(state: AppState) -> Router {
    let r = Router::new();
    let r = if cfg!(debug_assertions) { r.route("/_dev/{*name}", get(dev_template)) } else { r };
    let body_limit = (state.cfg.server.max_upload_mb.max(1) + 1) * 1024 * 1024;
    r.route("/health", get(|| async { "ok" }))
        .route("/static/{*path}", get(static_file))
        .merge(handlers::routes())
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(middleware::from_fn_with_state(state.clone(), ctx_layer))
        .layer(middleware::from_fn(outer_layer))
        .layer(tower_http::catch_panic::CatchPanicLayer::new())
        .with_state(state)
}

/// Hulpmiddelen voor tests: een complete app op een tijdelijke data_dir, en een kleine HTTP-client (`oneshot`).
#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use axum::body::to_bytes;
    use tower::ServiceExt;

    pub struct Fx {
        pub state: AppState,
        pub app: Router,
        pub dir: std::path::PathBuf,
    }
    impl Drop for Fx {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
    pub struct Resp {
        pub status: StatusCode,
        pub headers: HeaderMap,
        pub body: String,
    }
    impl Resp {
        pub fn location(&self) -> &str {
            self.headers.get(header::LOCATION).and_then(|v| v.to_str().ok()).unwrap_or("")
        }
        pub fn cookie(&self, name: &str) -> Option<String> {
            self.headers
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find_map(|c| c.strip_prefix(&format!("{name}=")).map(|r| r.split(';').next().unwrap_or("").to_string()))
        }
    }

    pub async fn fx() -> Fx {
        let dir = std::env::temp_dir().join(format!("crovus-app-{}", db::new_reference('T')));
        let mut cfg = Config::default();
        cfg.paths.data_dir = dir.clone();
        let state = crate::build_state(cfg).await.unwrap();
        Fx { app: router(state.clone()), state, dir }
    }

    pub async fn user(f: &Fx, name: &str, role: db::users::Role) -> i64 {
        let new = db::users::NewUser {
            username: name.into(),
            display_name: name.into(),
            role,
            auth: db::users::AuthKind::Local,
            password: Some("een-lang-wachtwoord".into()),
        };
        db::users::create(&f.state.pool, &db::Actor::system(), &new).await.unwrap()
    }

    /// Verstuurt een verzoek. `cookie` en extra headers optioneel; Host/Origin staan standaard op localhost.
    pub async fn send(f: &Fx, method: &str, uri: &str, cookie: Option<&str>, extra: &[(&str, &str)], body: &str) -> Resp {
        let mut b = axum::http::Request::builder().method(method).uri(uri).header("host", "localhost");
        if !extra.iter().any(|(k, _)| *k == "origin") {
            b = b.header("origin", "http://localhost");
        }
        if let Some(c) = cookie {
            b = b.header("cookie", c);
        }
        if method == "POST" {
            b = b.header("content-type", "application/x-www-form-urlencoded");
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        let resp = f.app.clone().oneshot(b.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let (parts, body) = resp.into_parts();
        Resp { status: parts.status, headers: parts.headers, body: String::from_utf8_lossy(&to_bytes(body, 10 << 20).await.unwrap()).into_owned() }
    }

    /// Logt in via /login; geeft (cookiehuid `sid=...`, csrf-token).
    pub async fn login(f: &Fx, name: &str) -> (String, String) {
        let r = send(f, "POST", "/login", None, &[], &format!("username={name}&password=een-lang-wachtwoord")).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
        let sid = r.cookie(SESSION_COOKIE).expect("sessiecookie");
        let (_, csrf) = db::users::get_session(&f.state.pool, &sid).await.unwrap().unwrap();
        (format!("{SESSION_COOKIE}={sid}"), csrf)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_must_be_relative() {
        assert_eq!(safe_next("/assets?q=1"), Some("/assets?q=1"));
        for bad in ["//evil.com", "https://evil.com", "/\\evil.com", "evil", "", "/a\r\nSet-Cookie: x=y"] {
            assert_eq!(safe_next(bad), None, "{bad}");
        }
    }

    #[test]
    fn cookies_and_compare() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; sid=abc; lang=nl"));
        assert_eq!(cookie_value(&h, "sid").as_deref(), Some("abc"));
        assert_eq!(cookie_value(&h, "nope"), None);
        let c = set_cookie("sid", "x", Some(60), true, true);
        let c = c.to_str().unwrap();
        assert!(c.contains("HttpOnly") && c.contains("Secure") && c.contains("SameSite=Strict") && c.contains("Max-Age=60"));
        assert!(ct_eq("abc", "abc") && !ct_eq("abc", "abd") && !ct_eq("abc", "ab"));
    }

    #[test]
    fn dates_use_pattern() {
        let (d, dt) = ("%d-%m-%Y", "%d-%m-%Y %H:%M");
        assert_eq!(format_time("2026-11-22", d, dt, false), "22-11-2026");
        assert_eq!(format_time("2026-11-22", d, dt, true), "22-11-2026"); // kale datum: nooit een tijd
        assert_eq!(format_time("kapot", d, dt, false), "kapot");
        assert_eq!(format_time("2026-11-22T10:15:00Z", d, dt, false).len(), 10);
        assert_eq!(format_time("2026-11-22T10:15:00Z", d, dt, true).len(), 16);
    }

    #[test]
    fn partial_means_htmx_without_boost() {
        let mut h = HeaderMap::new();
        assert!(!is_partial(&h));
        h.insert("hx-request", HeaderValue::from_static("true"));
        assert!(is_partial(&h));
        h.insert("hx-boosted", HeaderValue::from_static("true"));
        assert!(!is_partial(&h));
    }

    use super::testutil::*;
    use db::users::Role;

    #[tokio::test]
    async fn health_headers_and_unknown_route() {
        let f = fx().await;
        let r = send(&f, "GET", "/health", None, &[], "").await;
        assert_eq!((r.status, r.body.as_str()), (StatusCode::OK, "ok"));
        let csp = r.headers.get("content-security-policy").unwrap().to_str().unwrap();
        assert!(csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"));
        assert_eq!(r.headers.get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(r.headers.get("referrer-policy").unwrap(), "same-origin");
        assert_eq!(send(&f, "GET", "/bestaat-niet", None, &[], "").await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn login_session_cookie_and_logout() {
        let f = fx().await;
        user(&f, "admin", Role::Admin).await;
        // Niet ingelogd → naar /login met next.
        let r = send(&f, "GET", "/assets?q=a", None, &[], "").await;
        assert_eq!((r.status, r.location()), (StatusCode::SEE_OTHER, "/login?next=%2Fassets%3Fq%3Da"));
        // Loginpagina rendert met de echte template.
        let r = send(&f, "GET", "/login", None, &[], "").await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.body.contains("name=\"username\"") && r.body.contains("name=\"password\""), "{}", r.body);
        // Fout wachtwoord → 401, geen cookie.
        let r = send(&f, "POST", "/login", None, &[], "username=admin&password=fout").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert!(r.cookie(SESSION_COOKIE).is_none());
        // Goed: cookie is HttpOnly + SameSite=Strict; next alleen relatief.
        let r = send(&f, "POST", "/login", None, &[], "username=Admin&password=een-lang-wachtwoord&next=%2Fassets").await;
        assert_eq!((r.status, r.location()), (StatusCode::SEE_OTHER, "/assets"));
        let c = r.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
        assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && c.contains("Path=/") && c.contains("Max-Age=43200"));
        assert!(c.contains("Secure"), "zelfgetekend HTTPS is standaard actief");
        let r = send(&f, "POST", "/login", None, &[], "username=admin&password=een-lang-wachtwoord&next=https%3A%2F%2Fevil.example").await;
        assert_eq!(r.location(), "/");
        let sid = r.cookie(SESSION_COOKIE).unwrap();
        let cookie = format!("sid={sid}");
        // Pagina's met de globale context (gebruiker, csrf-token in de meta-tag).
        let r = send(&f, "GET", "/", Some(&cookie), &[], "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let (_, csrf) = db::users::get_session(&f.state.pool, &sid).await.unwrap().unwrap();
        assert!(r.body.contains(&csrf), "csrf-token ontbreekt in de pagina");
        // Uitloggen wist de sessie.
        let r = send(&f, "POST", "/logout", Some(&cookie), &[("x-csrf-token", &csrf)], "").await;
        assert_eq!((r.status, r.location()), (StatusCode::SEE_OTHER, "/login"));
        assert!(db::users::get_session(&f.state.pool, &sid).await.unwrap().is_none());
        let actions: Vec<String> = db::audit::list(&f.state.pool, &db::audit::AuditFilter { limit: 50, ..Default::default() })
            .await.unwrap().0.into_iter().map(|e| e.action).collect();
        for a in ["user.login", "user.login_failed", "user.logout"] {
            assert!(actions.iter().any(|x| x == a), "{a} ontbreekt in {actions:?}");
        }
    }

    #[tokio::test]
    async fn csrf_is_enforced() {
        let f = fx().await;
        user(&f, "admin", Role::Admin).await;
        let (cookie, csrf) = login(&f, "admin").await;
        let body = "name=Roeiboot";
        // Geen token, fout token → 403 en er is niets aangemaakt.
        assert_eq!(send(&f, "POST", "/asset-types", Some(&cookie), &[], body).await.status, StatusCode::FORBIDDEN);
        assert_eq!(send(&f, "POST", "/asset-types", Some(&cookie), &[("x-csrf-token", "fout")], body).await.status, StatusCode::FORBIDDEN);
        assert_eq!(db::assets::list_types(&f.state.pool).await.unwrap().len(), 10);
        // Header, formulierveld en querystring werken alle drie.
        assert_eq!(send(&f, "POST", "/asset-types", Some(&cookie), &[("x-csrf-token", &csrf)], body).await.status, StatusCode::SEE_OTHER);
        let r = send(&f, "POST", "/asset-types", Some(&cookie), &[], &format!("name=Kano&_csrf={csrf}")).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        let r = send(&f, "POST", &format!("/asset-types?_csrf={csrf}"), Some(&cookie), &[], "name=Kajak").await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        assert_eq!(db::assets::list_types(&f.state.pool).await.unwrap().len(), 13);
        // Zonder sessie: POST naar een beschermde route is 401/redirect, nooit uitgevoerd.
        let r = send(&f, "POST", "/asset-types", None, &[], body).await;
        assert_eq!((r.status, r.location()), (StatusCode::SEE_OTHER, "/login"));
        // Login en taal: Origin moet de eigen host zijn.
        let r = send(&f, "POST", "/login", None, &[("origin", "http://evil.example")], "username=admin&password=een-lang-wachtwoord").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = send(&f, "POST", "/lang", None, &[("origin", "http://evil.example")], "lang=nl").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn roles_are_checked_on_every_route() {
        let f = fx().await;
        for (n, r) in [("admin", Role::Admin), ("issuer", Role::Issuer), ("viewer", Role::Readonly)] {
            user(&f, n, r).await;
        }
        let (admin, _) = login(&f, "admin").await;
        let (issuer, icsrf) = login(&f, "issuer").await;
        let (viewer, vcsrf) = login(&f, "viewer").await;
        macro_rules! get {
            ($c:expr, $uri:expr) => {
                send(&f, "GET", $uri, Some(&$c), &[], "")
            };
        }
        // Alleen-lezen: lijst mag, formulier en POST niet.
        assert_eq!(get!(viewer, "/assets").await.status, StatusCode::OK);
        assert_eq!(get!(viewer, "/assets/new").await.status, StatusCode::FORBIDDEN);
        assert_eq!(send(&f, "POST", "/assets", Some(&viewer), &[("x-csrf-token", &vcsrf)], "asset_type_id=1").await.status, StatusCode::FORBIDDEN);
        assert_eq!(get!(viewer, "/settings").await.status, StatusCode::FORBIDDEN);
        assert_eq!(get!(viewer, "/asset-types").await.status, StatusCode::FORBIDDEN);
        // Uitgever: assets wel, instellingen niet.
        assert_eq!(get!(issuer, "/assets/new").await.status, StatusCode::OK);
        assert_eq!(get!(issuer, "/settings/users").await.status, StatusCode::FORBIDDEN);
        assert_eq!(send(&f, "POST", "/settings/general", Some(&issuer), &[("x-csrf-token", &icsrf)], "retention.days=1").await.status, StatusCode::FORBIDDEN);
        // Beheerder: alles; foutpagina is een echte pagina met statuscode.
        for uri in ["/settings", "/settings/general", "/settings/users", "/asset-types", "/assets/new"] {
            let r = get!(admin, uri).await;
            assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
        }
        let r = get!(viewer, "/settings").await;
        assert!(r.body.contains("403"), "{}", r.body);
        // htmx-fout: flash-fragment in #flash.
        let r = send(&f, "GET", "/settings", Some(&viewer), &[("hx-request", "true")], "").await;
        assert_eq!(r.headers.get("hx-retarget").unwrap(), "#flash");
        assert_eq!(get!(admin, "/assets/999999").await.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn lockout_after_five_failures() {
        let f = fx().await;
        user(&f, "admin", Role::Admin).await;
        for _ in 0..5 {
            assert_eq!(send(&f, "POST", "/login", None, &[], "username=admin&password=fout").await.status, StatusCode::UNAUTHORIZED);
        }
        // Zesde poging is geblokkeerd, ook met het juiste wachtwoord.
        let r = send(&f, "POST", "/login", None, &[], "username=admin&password=een-lang-wachtwoord").await;
        assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(r.cookie(SESSION_COOKIE).is_none());
        // Andere gebruikers blijven kunnen inloggen.
        user(&f, "ander", Role::Issuer).await;
        login(&f, "ander").await;
    }

    /// B-019: de blokkade geldt per gebruikersnaam + IP; een ander IP kan nog inloggen.
    #[tokio::test]
    async fn lockout_is_per_ip() {
        let f = fx().await;
        for _ in 0..5 {
            f.state.login_failed("Admin", "10.0.0.1");
        }
        assert!(f.state.login_blocked("admin", "10.0.0.1"));
        assert!(!f.state.login_blocked("admin", "10.0.0.2"));
        f.state.login_ok("admin", "10.0.0.1");
        assert!(!f.state.login_blocked("admin", "10.0.0.1"));
    }

    #[tokio::test]
    async fn flash_shows_once_and_language_switch_sticks() {
        let f = fx().await;
        user(&f, "admin", Role::Admin).await;
        let (cookie, csrf) = login(&f, "admin").await;
        let r = send(&f, "POST", "/settings/general", Some(&cookie), &[("x-csrf-token", &csrf)], "ui.default_lang=en&company.name=ACME&company.location=&retention.days=30").await;
        assert_eq!((r.status, r.location()), (StatusCode::SEE_OTHER, "/settings/general"));
        let flash_cookie = format!("{cookie}; flash={}", r.cookie("flash").unwrap());
        let r = send(&f, "GET", "/settings/general", Some(&flash_cookie), &[], "").await;
        assert!(r.body.contains("Settings saved."), "{}", r.body);
        assert!(r.body.contains("ACME") && r.body.contains("value=\"30\""));
        assert!(r.cookie("flash").is_some_and(|v| v.is_empty()), "flash-cookie moet gewist worden");
        // Ongeldige waarden → 422 met het formulier.
        let r = send(&f, "POST", "/settings/general", Some(&cookie), &[("x-csrf-token", &csrf)], "ui.default_lang=xx&company.name=&company.location=&retention.days=abc").await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
        // Taal kiezen: bewaard bij de gebruiker en meteen in gebruik.
        let r = send(&f, "POST", "/lang", Some(&cookie), &[("x-csrf-token", &csrf), ("referer", "http://localhost/assets")], "lang=nl").await;
        assert_eq!((r.status, r.location()), (StatusCode::SEE_OTHER, "/assets"));
        let r = send(&f, "GET", "/assets", Some(&cookie), &[], "").await;
        assert!(r.body.contains("lang=\"nl\""), "{}", &r.body[..300.min(r.body.len())]);
        // Onbekende taal wordt geweigerd; loginpagina volgt de cookie.
        assert_eq!(send(&f, "POST", "/lang", Some(&cookie), &[("x-csrf-token", &csrf)], "lang=xx").await.status, StatusCode::UNPROCESSABLE_ENTITY);
        let r = send(&f, "GET", "/login", Some("lang=de"), &[], "").await;
        assert!(r.body.contains("lang=\"de\""));
    }
}
