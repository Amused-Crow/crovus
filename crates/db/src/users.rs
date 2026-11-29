//! Gebruikers (LDAP of lokaal noodaccount met argon2id), rollen en sessies.
use crate::{Actor, Error, Pool, Result, audit};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Row};
use std::sync::OnceLock;

pub const OPEN_MODE_USERNAME: &str = "open-mode";
const OPEN_MODE_DISPLAY_NAME: &str = "open_mode.admin";

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type,
)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Role {
    // Volgorde = rechten oplopend: Admin mag alles wat Issuer mag, enz.
    Readonly,
    Issuer,
    Admin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    Ldap,
    Local,
}

/// Bevat bewust geen password_hash.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: Role,
    pub auth: AuthKind,
    pub lang: Option<String>,
    pub enabled: bool,
    pub last_login_at: Option<String>,
}
impl User {
    pub fn actor(&self) -> Actor {
        Actor {
            user_id: Some(self.id),
            username: self.username.clone(),
        }
    }
}

// Geen Debug: bevat een wachtwoord.
#[derive(Clone, Deserialize)]
pub struct NewUser {
    pub username: String,
    pub display_name: String,
    pub role: Role,
    pub auth: AuthKind,
    /// Verplicht bij Local (min. 12 tekens → anders Invalid("error.password_too_short")), genegeerd bij Ldap.
    pub password: Option<String>,
}

pub async fn list(pool: &Pool) -> Result<Vec<User>> {
    Ok(sqlx::query_as("SELECT id, username, display_name, role, auth, lang, enabled, last_login_at FROM users WHERE username <> ? ORDER BY username COLLATE NOCASE")
        .bind(OPEN_MODE_USERNAME)
        .fetch_all(pool)
        .await?)
}
pub async fn get(pool: &Pool, id: i64) -> Result<User> {
    sqlx::query_as("SELECT id, username, display_name, role, auth, lang, enabled, last_login_at FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)
}
pub async fn find_by_username(pool: &Pool, username: &str) -> Result<Option<User>> {
    Ok(sqlx::query_as("SELECT id, username, display_name, role, auth, lang, enabled, last_login_at FROM users WHERE username = ?")
        .bind(username.trim())
        .fetch_optional(pool)
        .await?)
}

const MIN_PASSWORD: usize = 12;

fn hash(password: &str) -> Result<String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(Error::Invalid("error.password_too_short".into()));
    }
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| std::io::Error::other(e.to_string()))?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| std::io::Error::other(e.to_string()))?;
    // Argon2::default() = argon2id v19 met de aanbevolen standaardparameters van de crate.
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
}

fn verify(password: &str, phc: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

pub async fn create(pool: &Pool, actor: &Actor, new: &NewUser) -> Result<i64> {
    let username = new.username.trim();
    if username.is_empty()
        || username.chars().count() > 128
        || username.eq_ignore_ascii_case(OPEN_MODE_USERNAME)
    {
        return Err(Error::Invalid("error.username_required".into()));
    }
    let phc = match new.auth {
        AuthKind::Local => Some(hash(new.password.as_deref().unwrap_or(""))?),
        AuthKind::Ldap => None,
    };
    let mut tx = crate::begin(pool).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, display_name, role, auth, password_hash, created_at) VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(username)
    .bind(new.display_name.trim())
    .bind(new.role)
    .bind(new.auth)
    .bind(phc)
    .bind(crate::now())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| crate::unique(e, &[("users.username", "error.duplicate_username")]))?;
    audit::write(
        &mut tx,
        actor,
        "user.create",
        "user",
        Some(id),
        serde_json::json!({ "username": username, "role": new.role, "auth": new.auth }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Wijzigt rol/actief/weergavenaam. Invalid("error.last_admin") als de laatste actieve admin zou verdwijnen.
pub async fn update(
    pool: &Pool,
    actor: &Actor,
    id: i64,
    display_name: &str,
    role: Role,
    enabled: bool,
) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    let (username, old_role, old_enabled): (String, Role, bool) =
        sqlx::query_as("SELECT username, role, enabled FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
    if username == OPEN_MODE_USERNAME {
        return Err(Error::NotFound);
    }
    if old_role == Role::Admin && old_enabled && (role != Role::Admin || !enabled) {
        let others: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM users WHERE role = 'admin' AND enabled = 1 AND id <> ?",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if others == 0 {
            return Err(Error::Invalid("error.last_admin".into()));
        }
    }
    sqlx::query("UPDATE users SET display_name = ?, role = ?, enabled = ? WHERE id = ?")
        .bind(display_name.trim())
        .bind(role)
        .bind(enabled)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if !enabled {
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    audit::write(
        &mut tx,
        actor,
        "user.update",
        "user",
        Some(id),
        serde_json::json!({ "role": role, "enabled": enabled }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_lang(pool: &Pool, id: i64, lang: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE users SET lang = ? WHERE id = ?")
        .bind(lang)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Alleen voor Local. Hasht met argon2id; bestaande sessies van de gebruiker vervallen.
pub async fn set_password(pool: &Pool, actor: &Actor, id: i64, password: &str) -> Result<()> {
    let phc = hash(password)?;
    let mut tx = crate::begin(pool).await?;
    let n = sqlx::query(
        "UPDATE users SET password_hash = ? WHERE id = ? AND auth = 'local' AND username <> ?",
    )
    .bind(phc)
    .bind(id)
    .bind(OPEN_MODE_USERNAME)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        let username: Option<String> = sqlx::query_scalar("SELECT username FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        return Err(if username.is_none() || username.as_deref() == Some(OPEN_MODE_USERNAME) {
            Error::NotFound
        } else {
            Error::Invalid("error.not_local".into())
        });
    }
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit::write(
        &mut tx,
        actor,
        "user.password",
        "user",
        Some(id),
        serde_json::json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Lokaal inloggen: Some(user) bij juist wachtwoord en enabled. Constante tijd (argon2 verify ook bij onbekende gebruiker).
pub async fn verify_local(pool: &Pool, username: &str, password: &str) -> Result<Option<User>> {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, password_hash FROM users WHERE username = ? AND username <> ? AND auth = 'local' AND enabled = 1",
    )
    .bind(username.trim())
    .bind(OPEN_MODE_USERNAME)
    .fetch_optional(pool)
    .await?;
    let Some((id, phc)) = row else {
        let dummy = DUMMY.get_or_init(|| hash("dummy-wachtwoord-voor-timing").unwrap_or_default());
        verify(password, dummy);
        return Ok(None);
    };
    if verify(password, &phc) {
        Ok(Some(get(pool, id).await?))
    } else {
        Ok(None)
    }
}

/// Expliciete instelling wint. Zonder instelling blijft een bestaande installatie met gebruikers achter login.
pub async fn login_required(pool: &Pool) -> Result<bool> {
    let value: Option<String> = sqlx::query_scalar(
        "SELECT value FROM settings WHERE key = 'auth.login_required' AND is_secret = 0",
    )
    .fetch_optional(pool)
    .await?;
    match value.as_deref() {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(_) => Err(Error::Invalid("error.setting_invalid".into())),
        None => {
            let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE username <> ?")
                .bind(OPEN_MODE_USERNAME)
                .fetch_one(pool)
                .await?;
            Ok(users > 0)
        }
    }
}

async fn upsert_open_mode_user(tx: &mut sqlx::SqliteConnection, enabled: bool) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "INSERT INTO users (username, display_name, role, auth, password_hash, enabled, created_at) \
         VALUES (?, ?, 'admin', 'local', '', ?, ?) \
         ON CONFLICT(username) DO UPDATE SET display_name = excluded.display_name, role = 'admin', \
         auth = 'local', password_hash = '', enabled = excluded.enabled RETURNING id",
    )
    .bind(OPEN_MODE_USERNAME)
    .bind(OPEN_MODE_DISPLAY_NAME)
    .bind(enabled)
    .bind(crate::now())
    .fetch_one(tx)
    .await?)
}

/// Maakt de ingebouwde beheerder en de expliciete open-modusinstelling lazy en idempotent aan.
pub async fn ensure_open_mode_user(pool: &Pool) -> Result<User> {
    let mut tx = crate::begin(pool).await?;
    let configured: Option<String> = sqlx::query_scalar(
        "SELECT value FROM settings WHERE key = 'auth.login_required' AND is_secret = 0",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let allowed = match configured.as_deref() {
        Some("false") => true,
        Some("true") => false,
        Some(_) => return Err(Error::Invalid("error.setting_invalid".into())),
        None => {
            let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE username <> ?")
                .bind(OPEN_MODE_USERNAME)
                .fetch_one(&mut *tx)
                .await?;
            users == 0
        }
    };
    if !allowed {
        return Err(Error::Invalid("error.invalid".into()));
    }
    let existed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE username = ?")
        .bind(OPEN_MODE_USERNAME)
        .fetch_one(&mut *tx)
        .await?;
    let id = upsert_open_mode_user(&mut tx, true).await?;
    let setting_created = sqlx::query(
        "INSERT INTO settings (key, value, is_secret, updated_at) VALUES ('auth.login_required', 'false', 0, ?) \
         ON CONFLICT(key) DO NOTHING",
    )
    .bind(crate::now())
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if existed == 0 || setting_created {
        audit::write(
            &mut tx,
            &Actor::system(),
            "open_mode.enable",
            "user",
            Some(id),
            serde_json::json!({}),
        )
        .await?;
    }
    tx.commit().await?;
    get(pool, id).await
}

/// Zet login aan of uit, inclusief de open-modusgebruiker en diens sessies, in één transactie.
pub async fn set_login_required(pool: &Pool, actor: &Actor, required: bool) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    let open_id = upsert_open_mode_user(&mut tx, !required).await?;
    if required {
        let admins: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM users WHERE username <> ? AND enabled = 1 AND role = 'admin' \
             AND (auth = 'ldap' OR (auth = 'local' AND length(password_hash) > 0))",
        )
        .bind(OPEN_MODE_USERNAME)
        .fetch_one(&mut *tx)
        .await?;
        if admins == 0 {
            return Err(Error::Invalid("error.login_admin_required".into()));
        }
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(open_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO settings (key, value, is_secret, updated_at) VALUES ('auth.login_required', ?, 0, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, is_secret = 0, updated_at = excluded.updated_at",
    )
    .bind(if required { "true" } else { "false" })
    .bind(crate::now())
    .execute(&mut *tx)
    .await?;
    audit::write(
        &mut tx,
        actor,
        "auth.login_required",
        "settings",
        None,
        serde_json::json!({ "value": required }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Zet last_login_at en schrijft audit 'user.login'.
pub async fn record_login(pool: &Pool, user: &User) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
        .bind(crate::now())
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    audit::write(
        &mut tx,
        &user.actor(),
        "user.login",
        "user",
        Some(user.id),
        serde_json::json!({ "auth": user.auth }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

// ---------- sessies ----------

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
fn random_hex(n: usize) -> Result<String> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(hex::encode(b))
}

/// Nieuw token (32 random bytes, hex) + csrf-token. In de DB staat alleen sha256(token).
pub async fn create_session(pool: &Pool, user_id: i64, ttl_hours: i64) -> Result<(String, String)> {
    let (token, csrf) = (random_hex(32)?, random_hex(32)?);
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, csrf_token, created_at, expires_at) \
         VALUES (?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' hours'))",
    )
    .bind(token_hash(&token))
    .bind(user_id)
    .bind(&csrf)
    .bind(crate::now())
    .bind(ttl_hours)
    .execute(pool)
    .await?;
    Ok((token, csrf))
}

/// Some((user, csrf_token)) bij geldig, niet-verlopen token en enabled gebruiker.
pub async fn get_session(pool: &Pool, token: &str) -> Result<Option<(User, String)>> {
    let row = sqlx::query(
        "SELECT u.id, u.username, u.display_name, u.role, u.auth, u.lang, u.enabled, u.last_login_at, s.csrf_token \
         FROM sessions s JOIN users u ON u.id = s.user_id \
         WHERE s.token_hash = ? AND u.enabled = 1 AND s.expires_at > strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
    )
    .bind(token_hash(token))
    .fetch_optional(pool)
    .await?;
    match row {
        Some(r) => Ok(Some((User::from_row(&r)?, r.try_get("csrf_token")?))),
        None => Ok(None),
    }
}
pub async fn delete_session(pool: &Pool, token: &str) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
        .bind(token_hash(token))
        .execute(pool)
        .await?;
    Ok(())
}
pub async fn purge_expired_sessions(pool: &Pool) -> Result<u64> {
    Ok(sqlx::query(
        "DELETE FROM sessions WHERE expires_at <= strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
    )
    .execute(pool)
    .await?
    .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(name: &str, role: Role) -> NewUser {
        NewUser {
            username: name.into(),
            display_name: name.into(),
            role,
            auth: AuthKind::Local,
            password: Some("een-lang-wachtwoord".into()),
        }
    }

    #[tokio::test]
    async fn local_login_roles_and_last_admin() {
        let p = crate::connect_memory().await.unwrap();
        let sys = Actor::system();
        let admin = create(&p, &sys, &new("Admin", Role::Admin)).await.unwrap();
        assert!(
            matches!(create(&p, &sys, &new("admin", Role::Admin)).await, Err(Error::Conflict(k)) if k == "error.duplicate_username")
        );
        let short = NewUser {
            password: Some("kort".into()),
            ..new("x", Role::Issuer)
        };
        assert!(
            matches!(create(&p, &sys, &short).await, Err(Error::Invalid(k)) if k == "error.password_too_short")
        );
        // Hash staat niet leesbaar in User en het wachtwoord klopt/klopt niet.
        assert!(
            verify_local(&p, "admin", "een-lang-wachtwoord")
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            verify_local(&p, "admin", "fout-wachtwoord!!")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            verify_local(&p, "bestaat-niet", "een-lang-wachtwoord")
                .await
                .unwrap()
                .is_none()
        );
        // Laatste admin kan niet degraderen of uitgezet worden.
        assert!(
            matches!(update(&p, &sys, admin, "A", Role::Issuer, true).await, Err(Error::Invalid(k)) if k == "error.last_admin")
        );
        assert!(
            matches!(update(&p, &sys, admin, "A", Role::Admin, false).await, Err(Error::Invalid(k)) if k == "error.last_admin")
        );
        let second = create(&p, &sys, &new("Tweede", Role::Admin)).await.unwrap();
        update(&p, &sys, admin, "A", Role::Readonly, true)
            .await
            .unwrap();
        // Uitgeschakeld = kan niet meer inloggen.
        update(&p, &sys, second, "T", Role::Admin, true)
            .await
            .unwrap();
        let u = get(&p, admin).await.unwrap();
        update(&p, &sys, u.id, "A", Role::Readonly, false)
            .await
            .unwrap();
        assert!(
            verify_local(&p, "admin", "een-lang-wachtwoord")
                .await
                .unwrap()
                .is_none()
        );
        // Wachtwoord wijzigen: oud werkt niet meer.
        set_password(&p, &sys, second, "nieuw-lang-wachtwoord")
            .await
            .unwrap();
        assert!(
            verify_local(&p, "tweede", "een-lang-wachtwoord")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            verify_local(&p, "tweede", "nieuw-lang-wachtwoord")
                .await
                .unwrap()
                .is_some()
        );
        let ldap = NewUser {
            auth: AuthKind::Ldap,
            password: None,
            ..new("jan", Role::Issuer)
        };
        let jan = create(&p, &sys, &ldap).await.unwrap();
        assert!(matches!(
            set_password(&p, &sys, jan, "nieuw-lang-wachtwoord").await,
            Err(Error::Invalid(_))
        ));
        assert!(Role::Admin >= Role::Issuer && Role::Readonly < Role::Issuer);
    }

    #[tokio::test]
    async fn sessions_hash_expire_and_disable() {
        let p = crate::connect_memory().await.unwrap();
        let sys = Actor::system();
        let a = create(&p, &sys, &new("a", Role::Admin)).await.unwrap();
        let b = create(&p, &sys, &new("b", Role::Admin)).await.unwrap();
        let (tok, csrf) = create_session(&p, b, 12).await.unwrap();
        let stored: String = sqlx::query_scalar("SELECT token_hash FROM sessions")
            .fetch_one(&p)
            .await
            .unwrap();
        assert_ne!(stored, tok);
        let (u, c) = get_session(&p, &tok).await.unwrap().unwrap();
        assert_eq!((u.id, c), (b, csrf));
        assert!(get_session(&p, "onbekend").await.unwrap().is_none());
        // Verlopen sessie.
        let (old, _) = create_session(&p, b, 0).await.unwrap();
        assert!(get_session(&p, &old).await.unwrap().is_none());
        assert_eq!(purge_expired_sessions(&p).await.unwrap(), 1);
        // Uitzetten wist sessies.
        update(&p, &sys, b, "b", Role::Admin, false).await.unwrap();
        assert!(get_session(&p, &tok).await.unwrap().is_none());
        let (t2, _) = create_session(&p, a, 12).await.unwrap();
        delete_session(&p, &t2).await.unwrap();
        assert!(get_session(&p, &t2).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn open_mode_fallback_user_and_local_login() {
        let p = crate::connect_memory().await.unwrap();
        assert!(!login_required(&p).await.unwrap());
        let open = ensure_open_mode_user(&p).await.unwrap();
        assert_eq!(
            (open.username.as_str(), open.role),
            (OPEN_MODE_USERNAME, Role::Admin)
        );
        assert!(list(&p).await.unwrap().is_empty());
        assert!(
            verify_local(&p, OPEN_MODE_USERNAME, "wat-dan-ook")
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            update(&p, &Actor::system(), open.id, "Anders", Role::Readonly, false).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            set_password(&p, &Actor::system(), open.id, "een-lang-wachtwoord").await,
            Err(Error::NotFound)
        ));

        let existing = crate::connect_memory().await.unwrap();
        create(&existing, &Actor::system(), &new("admin", Role::Admin))
            .await
            .unwrap();
        assert!(login_required(&existing).await.unwrap());
    }
}
