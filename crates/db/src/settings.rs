//! Instellingen (key/value) en versleutelde secrets. Sleutels en standaardwaarden: SPEC §10.2.
use crate::{Actor, Error, Pool, Result, audit};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use std::{collections::BTreeMap, path::Path};

/// Alle sleutels met standaardwaarde. `get` geeft de standaard als de sleutel niet in de tabel staat.
/// Secrets (`ldap.bind_password`, `entra.client_secret`) staan hier niet: die gaan via get_secret/set_secret.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("ui.default_lang", "en"),
    ("company.name", ""),
    ("company.location", ""),
    ("retention.days", "0"), // 0 = nooit automatisch verwijderen
    ("print.printer", ""),   // leeg = standaardprinter van de server
    ("labels.prefix", "A-"),
    ("labels.mode", "sheet"),
    ("labels.width_mm", "62"),
    ("labels.height_mm", "29"),
    ("labels.printer", ""),  // leeg = standaardprinter van de server
    ("sync.source", "none"), // none | ldap | entra
    ("sync.interval_minutes", "60"),
    ("ldap.url", ""),
    ("ldap.starttls", "false"),
    ("ldap.insecure_skip_verify", "false"),
    ("ldap.bind_dn", ""),
    ("ldap.base_dn", ""),
    (
        "ldap.user_filter",
        "(&(objectCategory=person)(objectClass=user))",
    ),
    ("ldap.login_format", "{username}"),
    ("entra.tenant_id", ""),
    ("entra.client_id", ""),
];
pub const SECRETS: &[&str] = &["ldap.bind_password", "entra.client_secret"];

/// 32-byte sleutel voor ChaCha20-Poly1305, uit `<data_dir>/secret.key`. Geen Debug/Clone-loze kopieën in logs.
pub struct MasterKey(pub(crate) [u8; 32]);

impl MasterKey {
    /// Leest het bestand of maakt het aan (32 random bytes; op Unix mode 0600).
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(b) => {
                let k: [u8; 32] = b
                    .try_into()
                    .map_err(|_| crate::Error::Invalid("error.secret_key_corrupt".into()))?;
                Ok(Self(k))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut k = [0u8; 32];
                getrandom::fill(&mut k).map_err(|e| std::io::Error::other(e.to_string()))?;
                let mut o = std::fs::OpenOptions::new();
                o.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
                std::io::Write::write_all(&mut o.open(path)?, &k)?;
                Ok(Self(k))
            }
            Err(e) => Err(e.into()),
        }
    }
}

pub async fn get(pool: &Pool, key: &str) -> Result<Option<String>> {
    let v: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = ? AND is_secret = 0")
            .bind(key)
            .fetch_optional(pool)
            .await?;
    Ok(v.or_else(|| default(key).map(String::from)))
}
fn default(key: &str) -> Option<&'static str> {
    DEFAULTS.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// Alle niet-geheime instellingen, aangevuld met DEFAULTS.
pub async fn get_all(pool: &Pool) -> Result<BTreeMap<String, String>> {
    let mut m: BTreeMap<String, String> = DEFAULTS
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM settings WHERE is_secret = 0")
            .fetch_all(pool)
            .await?;
    m.extend(rows);
    Ok(m)
}

/// Waarden die de app zou breken (niet-getal als interval, onbekende bron) worden hier geweigerd.
fn validate(key: &str, v: &str) -> Result<()> {
    let ok = match key {
        "retention.days" => v.parse::<i64>().is_ok_and(|n| (0..=36_500).contains(&n)),
        "sync.interval_minutes" => v.parse::<i64>().is_ok_and(|n| (1..=10_080).contains(&n)),
        "sync.source" => matches!(v, "none" | "ldap" | "entra"),
        "ldap.starttls" | "ldap.insecure_skip_verify" => matches!(v, "true" | "false"),
        "ui.default_lang" => !v.trim().is_empty(),
        _ => true,
    };
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid("error.setting_invalid".into()))
    }
}

/// Meerdere sleutels in één transactie. Audit 'settings.update' met alleen de sleutelnamen.
pub async fn set_many(pool: &Pool, actor: &Actor, values: &[(&str, &str)]) -> Result<()> {
    for (k, v) in values {
        if default(k).is_none() {
            return Err(Error::Invalid("error.unknown_setting".into()));
        }
        validate(k, v)?;
    }
    let mut tx = crate::begin(pool).await?;
    let ts = crate::now();
    for (k, v) in values {
        sqlx::query(
            "INSERT INTO settings (key, value, is_secret, updated_at) VALUES (?, ?, 0, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(k)
        .bind(v)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    }
    let keys: Vec<&str> = values.iter().map(|(k, _)| *k).collect();
    audit::write(
        &mut tx,
        actor,
        "settings.update",
        "settings",
        None,
        serde_json::json!({ "keys": keys }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}



fn cipher(key: &MasterKey) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(Key::from_slice(&key.0))
}

pub async fn get_secret(pool: &Pool, key: &MasterKey, name: &str) -> Result<Option<String>> {
    let v: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = ? AND is_secret = 1")
            .bind(name)
            .fetch_optional(pool)
            .await?;
    let Some(v) = v else { return Ok(None) };
    let bad = || Error::Invalid("error.secret_decrypt".into());
    let raw = hex::decode(v).map_err(|_| bad())?;
    if raw.len() < 12 + 16 {
        return Err(bad());
    }
    let (nonce, ct) = raw.split_at(12);
    let plain = cipher(key)
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: name.as_bytes(),
            },
        )
        .map_err(|_| bad())?;
    String::from_utf8(plain).map(Some).map_err(|_| bad())
}

/// Leeg `value` = secret verwijderen. Audit 'settings.secret_update' met alleen de naam.
pub async fn set_secret(
    pool: &Pool,
    actor: &Actor,
    key: &MasterKey,
    name: &str,
    value: &str,
) -> Result<()> {
    if !SECRETS.contains(&name) {
        return Err(Error::Invalid("error.unknown_setting".into()));
    }
    let mut tx = crate::begin(pool).await?;
    if value.is_empty() {
        sqlx::query("DELETE FROM settings WHERE key = ? AND is_secret = 1")
            .bind(name)
            .execute(&mut *tx)
            .await?;
    } else {
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|e| std::io::Error::other(e.to_string()))?;
        let ct = cipher(key)
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: value.as_bytes(),
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| Error::Invalid("error.secret_decrypt".into()))?;
        let stored = hex::encode([nonce.as_slice(), &ct].concat());
        sqlx::query(
            "INSERT INTO settings (key, value, is_secret, updated_at) VALUES (?, ?, 1, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, is_secret = 1, updated_at = excluded.updated_at",
        )
        .bind(name)
        .bind(stored)
        .bind(crate::now())
        .execute(&mut *tx)
        .await?;
    }
    audit::write(
        &mut tx,
        actor,
        "settings.secret_update",
        "settings",
        None,
        serde_json::json!({ "name": name, "cleared": value.is_empty() }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Of er een secret is opgeslagen (voor het formulier: "wachtwoord is ingesteld").
pub async fn has_secret(pool: &Pool, name: &str) -> Result<bool> {
    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM settings WHERE key = ? AND is_secret = 1")
            .bind(name)
            .fetch_one(pool)
            .await?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn defaults_set_and_validate() {
        let p = crate::connect_memory().await.unwrap();
        assert_eq!(
            get(&p, "ui.default_lang").await.unwrap().as_deref(),
            Some("en")
        );
        assert_eq!(get(&p, "nope").await.unwrap(), None);
        set_many(
            &p,
            &Actor::system(),
            &[("retention.days", "365"), ("company.name", "ACME")],
        )
        .await
        .unwrap();
        let all = get_all(&p).await.unwrap();
        assert_eq!(all["retention.days"], "365");
        assert_eq!(all["sync.interval_minutes"], "60");
        assert!(matches!(
            set_many(&p, &Actor::system(), &[("retention.days", "abc")]).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            set_many(&p, &Actor::system(), &[("x.y", "1")]).await,
            Err(Error::Invalid(_))
        ));
    }

    /// Roundtrip, platte tekst niet in de DB, en niet te lezen met een andere sleutel.
    #[tokio::test]
    async fn secret_roundtrip_is_encrypted() {
        let p = crate::connect_memory().await.unwrap();
        let dir = std::env::temp_dir().join(format!("crovus-key-{}", crate::new_reference('K')));
        std::fs::create_dir_all(&dir).unwrap();
        let key = MasterKey::load_or_create(&dir.join("secret.key")).unwrap();
        let again = MasterKey::load_or_create(&dir.join("secret.key")).unwrap();
        let other = MasterKey::load_or_create(&dir.join("other.key")).unwrap();
        let a = Actor::system();
        assert!(!has_secret(&p, "ldap.bind_password").await.unwrap());
        set_secret(&p, &a, &key, "ldap.bind_password", "geheim-wachtwoord")
            .await
            .unwrap();
        assert!(has_secret(&p, "ldap.bind_password").await.unwrap());
        assert_eq!(
            get_secret(&p, &again, "ldap.bind_password")
                .await
                .unwrap()
                .as_deref(),
            Some("geheim-wachtwoord")
        );
        let raw: String =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'ldap.bind_password'")
                .fetch_one(&p)
                .await
                .unwrap();
        assert!(!raw.contains("geheim"));
        assert!(get_secret(&p, &other, "ldap.bind_password").await.is_err());
        // Secrets lekken niet via get/get_all, en niet naar de auditlog.
        assert_eq!(get(&p, "ldap.bind_password").await.unwrap(), None);
        assert!(
            !get_all(&p)
                .await
                .unwrap()
                .contains_key("ldap.bind_password")
        );
        let details: Vec<String> = sqlx::query_scalar("SELECT details FROM audit_log")
            .fetch_all(&p)
            .await
            .unwrap();
        assert!(details.iter().all(|d| !d.contains("geheim")));
        set_secret(&p, &a, &key, "ldap.bind_password", "")
            .await
            .unwrap();
        assert!(!has_secret(&p, "ldap.bind_password").await.unwrap());
        assert!(set_secret(&p, &a, &key, "company.name", "x").await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
