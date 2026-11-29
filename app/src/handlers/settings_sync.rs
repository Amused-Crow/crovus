//! Eigenaar: BE2. Sync-instellingen (AD/LDAP, Entra): opslaan met versleutelde secrets, en een testknop.
use super::employees::{Me, form_map, glue};
use crate::web::{AppError, AppState};
use axum::{
    Form, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use db::{employees::Source, users::Role};
use std::collections::BTreeMap;

pub fn routes() -> Router<AppState> {
    Router::new().route("/settings/sync", get(form).post(save))
}

/// Instellingen die als gewone tekst in het formulier staan (naam van het veld = settings-sleutel).
const TEXT_KEYS: &[&str] = &[
    "sync.source",
    "sync.interval_minutes",
    "ldap.url",
    "ldap.bind_dn",
    "ldap.base_dn",
    "ldap.user_filter",
    "ldap.login_format",
    "entra.tenant_id",
    "entra.client_id",
];
/// "true"/"false"; ontbreekt het veld in het formulier, dan blijft de bestaande waarde staan.
const BOOL_KEYS: &[&str] = &["ldap.starttls", "ldap.insecure_skip_verify"];

type Errors = BTreeMap<String, &'static str>;

/// Controleert de samengevoegde (bestaand + ingestuurd) waarden. Fouten: veld → i18n-sleutel.
fn validate(v: &BTreeMap<String, String>, ldap_pw_set: bool, entra_secret_set: bool) -> Errors {
    let g = |k: &str| v.get(k).map(String::as_str).unwrap_or("");
    let mut e = Errors::new();
    let source = g("sync.source");
    if !matches!(source, "none" | "ldap" | "entra") {
        e.insert("_form".into(), "error.invalid");
    }
    if g("sync.interval_minutes")
        .parse::<u32>()
        .map_or(true, |n| !(1..=1440).contains(&n))
    {
        e.insert("sync.interval_minutes".into(), "error.invalid");
    }
    for k in TEXT_KEYS {
        if g(k).chars().count() > 512 || g(k).chars().any(char::is_control) {
            e.insert((*k).into(), "error.invalid");
        }
    }
    let url = g("ldap.url").to_ascii_lowercase();
    if !url.is_empty() {
        if !(url.starts_with("ldaps://") || url.starts_with("ldap://")) {
            e.insert("ldap.url".into(), "error.invalid");
        } else if url.starts_with("ldap://") && g("ldap.starttls") != "true" {
            e.insert("ldap.url".into(), "settings.err_ldap_plain");
        }
    }
    if !g("ldap.login_format").contains("{username}") {
        e.insert("ldap.login_format".into(), "error.invalid");
    }
    let filter = g("ldap.user_filter");
    if !(filter.starts_with('(') && filter.ends_with(')')) {
        e.insert("ldap.user_filter".into(), "error.invalid");
    }
    let tenant = g("entra.tenant_id");
    if !tenant.is_empty()
        && !tenant
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        e.insert("entra.tenant_id".into(), "error.invalid");
    }
    let need = |e: &mut Errors, k: &str, set: bool| {
        if !set {
            e.entry(k.into()).or_insert("error.required");
        }
    };
    match source {
        "ldap" => {
            for k in ["ldap.url", "ldap.bind_dn", "ldap.base_dn"] {
                need(&mut e, k, !g(k).is_empty());
            }
            need(&mut e, "ldap.password", ldap_pw_set);
        }
        "entra" => {
            for k in ["entra.tenant_id", "entra.client_id"] {
                need(&mut e, k, !g(k).is_empty());
            }
            need(&mut e, "entra.client_secret", entra_secret_set);
        }
        _ => {}
    }
    e
}

async fn page(
    st: &AppState,
    me: &Me,
    status: StatusCode,
    values: BTreeMap<String, String>,
    errors: Errors,
    result: Option<serde_json::Value>,
) -> Result<Response, AppError> {
    let data = serde_json::json!({
        "values": values,
        "has_ldap_password": db::settings::has_secret(&st.pool, "ldap.bind_password").await?,
        "has_entra_secret": db::settings::has_secret(&st.pool, "entra.client_secret").await?,
        "sync_states": db::employees::sync_states(&st.pool).await?,
        "errors": errors,
        "result": result,
    });
    let html = glue::render(st, me, "settings", "pages/settings/sync.html", data).await?;
    Ok((status, html).into_response())
}

async fn form(State(st): State<AppState>, me: Me) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let values = directory::sync_settings(&st.pool).await?;
    page(&st, &me, StatusCode::OK, values, Errors::new(), None).await
}

async fn save(
    State(st): State<AppState>,
    me: Me,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let f = form_map(f);
    let old = directory::sync_settings(&st.pool).await?;
    let mut new = old.clone();
    for k in TEXT_KEYS {
        if let Some(v) = f.get(*k) {
            new.insert((*k).into(), v.trim().to_string());
        }
    }
    for k in BOOL_KEYS {
        if let Some(v) = f.get(*k) {
            new.insert((*k).into(), (v == "true").to_string());
        }
    }
    if new.get("ldap.login_format").is_some_and(String::is_empty) {
        new.insert("ldap.login_format".into(), "{username}".into()); // leeg = standaard
    }
    // Secrets: leeg = ongewijzigd. FE2 gebruikt `ldap.password`, de settings-sleutel is `ldap.bind_password`.
    let secret = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| f.get(*n))
            .filter(|s| !s.is_empty())
            .cloned()
    };
    let ldap_pw = secret(&["ldap.password", "ldap.bind_password"]);
    let entra_secret = secret(&["entra.client_secret"]);
    let ldap_pw_set =
        ldap_pw.is_some() || db::settings::has_secret(&st.pool, "ldap.bind_password").await?;
    let entra_secret_set =
        entra_secret.is_some() || db::settings::has_secret(&st.pool, "entra.client_secret").await?;

    let errors = validate(&new, ldap_pw_set, entra_secret_set);
    if !errors.is_empty() {
        return page(
            &st,
            &me,
            StatusCode::UNPROCESSABLE_ENTITY,
            new,
            errors,
            None,
        )
        .await;
    }

    let pairs: Vec<(&str, &str)> = new.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    db::settings::set_many(&st.pool, &me.actor(), &pairs).await?;
    if let Some(p) = &ldap_pw {
        db::settings::set_secret(&st.pool, &me.actor(), &st.key, "ldap.bind_password", p).await?;
    }
    if let Some(s) = &entra_secret {
        db::settings::set_secret(&st.pool, &me.actor(), &st.key, "entra.client_secret", s).await?;
    }
    // Andere tenant/app of andere bron: de oude deltaLink hoort er niet meer bij → volgende run is volledig.
    let changed = |k: &str| old.get(k) != new.get(k);
    if changed("sync.source") || changed("entra.tenant_id") || changed("entra.client_id") {
        db::employees::reset_delta(&st.pool, Source::Entra).await?;
    }

    if f.get("action").map(String::as_str) != Some("test") {
        return Ok(crate::web::flash(
            Redirect::to("/settings/sync"),
            "ok",
            "settings.saved",
            &[],
        ));
    }
    let lang = glue::lang(&st, &me).await;
    let t = |k: &str, a: &[(&str, String)]| st.i18n.t(&lang, k, a);
    let source = match new.get("sync.source").map(String::as_str) {
        Some("ldap") => Some(Source::Ldap),
        Some("entra") => Some(Source::Entra),
        _ => None,
    };
    let result = match source {
        None => serde_json::json!({ "ok": false, "message": t("employees.sync_off", &[]) }),
        Some(src) => match directory::test_connection(&st.pool, &st.key, src).await {
            Ok(()) => {
                serde_json::json!({ "ok": true, "message": t("settings.sync_test_ok", &[("detail", String::new())]) })
            }
            Err(e) => {
                let text = format!("{e:#}");
                let key = if text.starts_with("error.sync_err_") {
                    text
                } else {
                    "error.sync_err_other".into()
                };
                serde_json::json!({ "ok": false, "message": t("settings.sync_test_failed", &[("detail", t(&key, &[]))]) })
            }
        },
    };
    page(&st, &me, StatusCode::OK, new, Errors::new(), Some(result)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> BTreeMap<String, String> {
        db::settings::DEFAULTS
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    #[test]
    fn defaults_are_valid_and_none_needs_nothing() {
        assert!(validate(&base(), false, false).is_empty());
    }

    #[test]
    fn ldap_needs_fields_secret_and_encryption() {
        let mut v = base();
        v.insert("sync.source".into(), "ldap".into());
        let e = validate(&v, false, false);
        for k in ["ldap.url", "ldap.bind_dn", "ldap.base_dn", "ldap.password"] {
            assert_eq!(e.get(k), Some(&"error.required"), "{k}");
        }
        v.insert("ldap.url".into(), "ldap://dc.corp.local".into());
        v.insert("ldap.bind_dn".into(), "svc".into());
        v.insert("ldap.base_dn".into(), "dc=corp,dc=local".into());
        assert_eq!(
            validate(&v, true, false).get("ldap.url"),
            Some(&"settings.err_ldap_plain")
        );
        v.insert("ldap.starttls".into(), "true".into());
        assert!(validate(&v, true, false).is_empty());
        v.insert("ldap.url".into(), "http://x".into());
        assert_eq!(
            validate(&v, true, false).get("ldap.url"),
            Some(&"error.invalid")
        );
    }

    #[test]
    fn entra_and_general_rules() {
        let mut v = base();
        v.insert("sync.source".into(), "entra".into());
        v.insert("entra.tenant_id".into(), "a/../b".into());
        let e = validate(&v, false, false);
        assert_eq!(e.get("entra.tenant_id"), Some(&"error.invalid"));
        assert_eq!(e.get("entra.client_id"), Some(&"error.required"));
        assert_eq!(e.get("entra.client_secret"), Some(&"error.required"));
        let mut v = base();
        v.insert("sync.source".into(), "both".into());
        v.insert("sync.interval_minutes".into(), "0".into());
        v.insert("ldap.login_format".into(), "no-placeholder".into());
        let e = validate(&v, false, false);
        assert!(
            e.contains_key("_form")
                && e.contains_key("sync.interval_minutes")
                && e.contains_key("ldap.login_format")
        );
    }
}
