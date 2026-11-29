//! Eigenaar: BE1. Opstarten van de server; gedeeld door main.rs en de integratietests van de tester (app/tests/).
pub mod config;
pub mod demo;
pub mod handlers;
pub mod https;
pub mod i18n;
pub mod jobs;
pub mod logging;
#[cfg(windows)]
pub mod service;
pub mod web;

use rust_embed::RustEmbed;
use std::sync::Arc;

/// Meegeleverde overeenkomstteksten (SPEC §8.2): `issue_agreement.<taal>.md` en `return_receipt.<taal>.md`.
#[derive(RustEmbed)]
#[folder = "../content/agreements"]
struct Agreements;

/// Bouwt de complete state (DB, sleutel, i18n, templates). Ook bruikbaar in tests met een tijdelijke data_dir.
pub async fn build_state(cfg: config::Config) -> anyhow::Result<web::AppState> {
    let data = &cfg.paths.data_dir;
    for d in ["", "documents", "letterhead", "tmp", "logs"] {
        std::fs::create_dir_all(data.join(d))?;
    }
    let pool = db::connect(&data.join("crovus.db")).await?;
    let key = db::settings::MasterKey::load_or_create(&data.join("secret.key"))?;
    let i18n = Arc::new(i18n::I18n::load()?);
    let env = web::template_env(i18n.clone());
    seed_agreements(&pool).await?;
    Ok(web::AppState::new(pool, cfg, key, i18n, env))
}

/// Zet elk meegeleverd tekstbestand als builtin-versie in de DB (idempotent, zie `db::documents::ensure_builtin_agreement`).
async fn seed_agreements(pool: &db::Pool) -> anyhow::Result<()> {
    use db::documents::{AgreementKind, ensure_builtin_agreement};
    for file in Agreements::iter() {
        let Some(stem) = file.strip_suffix(".md") else { continue };
        let Some((name, lang)) = stem.rsplit_once('.') else { continue };
        let kind = match name {
            "issue_agreement" => AgreementKind::Issue,
            "return_receipt" => AgreementKind::Return,
            _ => continue,
        };
        let body = Agreements::get(&file).map(|f| String::from_utf8_lossy(&f.data).into_owned()).unwrap_or_default();
        ensure_builtin_agreement(pool, kind, lang, "Standard", &body).await?;
    }
    Ok(())
}

/// Start jobs en de webserver; keert terug bij `shutdown`.
pub async fn run(cfg: config::Config, shutdown: impl std::future::Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
    run_with(cfg, false, shutdown).await
}

/// Als `run`, met `demo` = voorbeeldgegevens in een lege database (`--demo`).
pub async fn run_with(
    cfg: config::Config,
    demo: bool,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let state = build_state(cfg).await?;
    if demo {
        demo::seed(&state.pool).await?;
    }
    jobs::spawn(state.clone());
    https::serve(state, shutdown).await
}

/// Lokaal noodaccount (admin): maakt het aan of zet een nieuw wachtwoord (en activeert het). Gebruikt door `create-admin`.
pub async fn create_admin(cfg: &config::Config, username: &str, password: &str) -> anyhow::Result<()> {
    use db::users::{AuthKind, NewUser, Role};
    std::fs::create_dir_all(&cfg.paths.data_dir)?;
    let pool = db::connect(&cfg.paths.data_dir.join("crovus.db")).await?;
    let actor = db::Actor { user_id: None, username: "cli".into() };
    match db::users::find_by_username(&pool, username).await? {
        Some(u) if u.auth == AuthKind::Local => {
            db::users::set_password(&pool, &actor, u.id, password).await?;
            db::users::update(&pool, &actor, u.id, &u.display_name, Role::Admin, true).await?;
        }
        Some(_) => anyhow::bail!("gebruiker '{username}' is een LDAP-account; kies een andere naam"),
        None => {
            let new = NewUser {
                username: username.into(),
                display_name: username.into(),
                role: Role::Admin,
                auth: AuthKind::Local,
                password: Some(password.into()),
            };
            db::users::create(&pool, &actor, &new).await?;
        }
    }
    Ok(())
}
